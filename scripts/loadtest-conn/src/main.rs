//! WebSocket 连接压测:开 N 个连接,鉴权后按心跳间隔发 Ping,统计成功率/握手延迟/掉线。
//!
//! 用法示例(服务端用 `IM_JWT_DEV_HS256_SECRET=loadtest` 启动):
//!   cargo run --release -- --url ws://127.0.0.1:8080/ws --connections 10000 \
//!       --ramp-per-sec 2000 --hold-secs 30 --secret loadtest
//!
//! 单个源 IP 到同一目标 ip:port 受临时端口范围限制(macOS 约 1.6 万,Linux 约 2.8 万),
//! 压 10 万连接需要多个源 IP:`--bind-ips 127.0.0.1,127.0.0.2,...`(Linux 的整个 127/8 均可用;
//! macOS 需先 `sudo ifconfig lo0 alias 127.0.0.N`),或多台压测机。

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use im_server::proto::frame::Body;
use im_server::proto::{AuthReq, Frame, Ping};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use prost::Message as _;
use tokio::net::TcpSocket;
use tokio::sync::Semaphore;
use tokio_tungstenite::tungstenite::Message as WsMsg;

struct Args {
    url: String,
    connections: u64,
    ramp_per_sec: u64,
    hold: Duration,
    secret: String,
    uid_base: u64,
    ping_every: Duration,
    bind_ips: Vec<IpAddr>,
    platform: String,
}

fn usage() -> ! {
    eprintln!(
        "usage: loadtest-conn [--url ws://host:port/ws] [--connections N] [--ramp-per-sec R]\n\
         \x20      [--hold-secs S] [--secret HS256_SECRET] [--uid-base U] [--ping-secs S]\n\
         \x20      [--bind-ips ip1,ip2,..] [--platform ios|pc|web]"
    );
    std::process::exit(2)
}

fn parse_args() -> Args {
    let mut a = Args {
        url: "ws://127.0.0.1:8080/ws".into(),
        connections: 1000,
        ramp_per_sec: 1000,
        hold: Duration::from_secs(10),
        secret: "loadtest".into(),
        uid_base: 1_000_000,
        ping_every: Duration::from_secs(25),
        bind_ips: vec![],
        platform: "ios".into(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut val = || it.next().unwrap_or_else(|| usage());
        let num = |s: String| s.parse::<u64>().unwrap_or_else(|_| usage());
        match k.as_str() {
            "--url" => a.url = val(),
            "--connections" => a.connections = num(val()),
            "--ramp-per-sec" => a.ramp_per_sec = num(val()).max(1),
            "--hold-secs" => a.hold = Duration::from_secs(num(val())),
            "--secret" => a.secret = val(),
            "--uid-base" => a.uid_base = num(val()),
            "--ping-secs" => a.ping_every = Duration::from_secs(num(val()).max(1)),
            "--platform" => a.platform = val(),
            "--bind-ips" => {
                a.bind_ips = val()
                    .split(',')
                    .map(|s| s.trim().parse().unwrap_or_else(|_| usage()))
                    .collect()
            }
            _ => usage(),
        }
    }
    a
}

#[derive(Default)]
struct Stats {
    connected: AtomicU64,
    auth_ok: AtomicU64,
    connect_failed: AtomicU64,
    auth_failed: AtomicU64,
    dropped: AtomicU64,
    pongs: AtomicU64,
    pushes: AtomicU64,
    lat_us: std::sync::Mutex<Vec<u64>>,
}

fn host_port(url: &str) -> (String, bool) {
    let rest = url.strip_prefix("ws://").unwrap_or_else(|| {
        eprintln!("only ws:// is supported (run behind a plaintext listener)");
        std::process::exit(2)
    });
    let host = rest.split('/').next().unwrap_or(rest);
    (host.to_string(), true)
}

fn make_token(secret: &str, uid: u64, did: &str) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    encode(
        &Header::new(Algorithm::HS256),
        &serde_json::json!({"sub": uid.to_string(), "did": did, "exp": exp, "aud": "payim-im"}),
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .expect("sign token")
}

async fn one_conn(
    idx: u64,
    args: Arc<Args>,
    target: SocketAddr,
    stats: Arc<Stats>,
    stop: tokio::sync::watch::Receiver<bool>,
    permit: tokio::sync::OwnedSemaphorePermit,
) {
    let t0 = Instant::now();
    let sock = match if target.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() } {
        Ok(s) => s,
        Err(_) => return void(&stats.connect_failed),
    };
    if !args.bind_ips.is_empty() {
        let ip = args.bind_ips[(idx as usize) % args.bind_ips.len()];
        if sock.bind(SocketAddr::new(ip, 0)).is_err() {
            return void(&stats.connect_failed);
        }
    }
    let Ok(Ok(tcp)) = tokio::time::timeout(Duration::from_secs(10), sock.connect(target)).await
    else {
        return void(&stats.connect_failed);
    };
    let _ = tcp.set_nodelay(true);
    let Ok((mut ws, _)) = tokio_tungstenite::client_async(args.url.as_str(), tcp).await else {
        return void(&stats.connect_failed);
    };
    stats.connected.fetch_add(1, Ordering::Relaxed);

    let uid = args.uid_base + idx;
    let did = format!("lt-{idx}");
    let auth = Frame {
        req_id: 1,
        body: Some(Body::AuthReq(AuthReq {
            token: make_token(&args.secret, uid, &did),
            device_id: did,
            platform: args.platform.clone(),
            app_version: "loadtest".into(),
            ..Default::default()
        })),
    };
    if ws.send(WsMsg::Binary(auth.encode_to_vec())).await.is_err() {
        return void(&stats.auth_failed);
    }
    let ok = loop {
        match tokio::time::timeout(Duration::from_secs(10), ws.next()).await {
            Ok(Some(Ok(WsMsg::Binary(b)))) => match Frame::decode(b.as_slice()).ok().and_then(|f| f.body) {
                Some(Body::AuthResp(r)) => break r.code == 0,
                _ => continue,
            },
            Ok(Some(Ok(_))) => continue,
            _ => break false,
        }
    };
    if !ok {
        return void(&stats.auth_failed);
    }
    // 握手完成,释放并发握手名额。
    drop(permit);
    stats.auth_ok.fetch_add(1, Ordering::Relaxed);
    stats.lat_us.lock().unwrap().push(t0.elapsed().as_micros() as u64);

    // 错开各连接的首次心跳,避免同一时刻全部发送。
    let phase = Duration::from_millis((idx * 7919) % args.ping_every.as_millis().max(1) as u64);
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + phase, args.ping_every);
    let mut stop = stop;
    loop {
        tokio::select! {
            _ = stop.changed() => { let _ = ws.close(None).await; return; }
            _ = tick.tick() => {
                let ping = Frame { req_id: 2, body: Some(Body::Ping(Ping { client_time_ms: 0 })) };
                if ws.send(WsMsg::Binary(ping.encode_to_vec())).await.is_err() {
                    stats.dropped.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            }
            m = ws.next() => match m {
                Some(Ok(WsMsg::Binary(b))) => match Frame::decode(b.as_slice()).ok().and_then(|f| f.body) {
                    Some(Body::Pong(_)) => { stats.pongs.fetch_add(1, Ordering::Relaxed); }
                    Some(Body::PushMsg(_)) => { stats.pushes.fetch_add(1, Ordering::Relaxed); }
                    _ => {}
                },
                Some(Ok(_)) => {}
                _ => { stats.dropped.fetch_add(1, Ordering::Relaxed); return; }
            }
        }
    }
}

fn void(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

fn pct(sorted: &[u64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() as f64 - 1.0) * p) as usize] as f64 / 1000.0
}

#[tokio::main]
async fn main() {
    let args = Arc::new(parse_args());
    let (hp, _) = host_port(&args.url);
    let target: SocketAddr = tokio::net::lookup_host(&hp)
        .await
        .ok()
        .and_then(|mut it| it.next())
        .unwrap_or_else(|| {
            eprintln!("cannot resolve {hp}");
            std::process::exit(2)
        });
    println!(
        "target={target} connections={} ramp={}/s hold={}s bind_ips={}",
        args.connections,
        args.ramp_per_sec,
        args.hold.as_secs(),
        args.bind_ips.len()
    );

    let stats = Arc::new(Stats::default());
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    // 并发握手上限,避免打满服务端 accept backlog(macOS 默认仅 128)。
    let gate = Arc::new(Semaphore::new(256));
    let start = Instant::now();
    let mut handles = Vec::with_capacity(args.connections as usize);
    let interval = Duration::from_secs_f64(1.0 / args.ramp_per_sec as f64);
    let mut next = tokio::time::Instant::now();
    for i in 0..args.connections {
        next += interval;
        tokio::time::sleep_until(next).await;
        let permit = gate.clone().acquire_owned().await.expect("semaphore");
        let (a, s, r) = (args.clone(), stats.clone(), stop_rx.clone());
        handles.push(tokio::spawn(one_conn(i, a, target, s, r, permit)));
        if i % 5000 == 4999 {
            report(&stats, start);
        }
    }
    println!("ramp done in {:.1}s", start.elapsed().as_secs_f64());
    report(&stats, start);

    let hold_end = tokio::time::Instant::now() + args.hold;
    while tokio::time::Instant::now() < hold_end {
        tokio::time::sleep(Duration::from_secs(5).min(args.hold)).await;
        report(&stats, start);
    }
    let _ = stop_tx.send(true);
    for h in handles {
        let _ = h.await;
    }

    let mut lat = stats.lat_us.lock().unwrap().clone();
    lat.sort_unstable();
    println!("---- summary ----");
    println!(
        "requested={} connected={} auth_ok={} connect_failed={} auth_failed={} dropped_while_held={}",
        args.connections,
        stats.connected.load(Ordering::Relaxed),
        stats.auth_ok.load(Ordering::Relaxed),
        stats.connect_failed.load(Ordering::Relaxed),
        stats.auth_failed.load(Ordering::Relaxed),
        stats.dropped.load(Ordering::Relaxed),
    );
    println!(
        "connect+auth latency ms: p50={:.1} p90={:.1} p99={:.1} max={:.1}",
        pct(&lat, 0.5),
        pct(&lat, 0.9),
        pct(&lat, 0.99),
        pct(&lat, 1.0)
    );
    println!(
        "pongs={} pushes={}",
        stats.pongs.load(Ordering::Relaxed),
        stats.pushes.load(Ordering::Relaxed)
    );
    let bad = stats.connect_failed.load(Ordering::Relaxed)
        + stats.auth_failed.load(Ordering::Relaxed)
        + stats.dropped.load(Ordering::Relaxed);
    std::process::exit(if bad == 0 { 0 } else { 1 });
}

fn report(s: &Stats, start: Instant) {
    println!(
        "[{:>6.1}s] auth_ok={} connect_failed={} auth_failed={} dropped={} pongs={}",
        start.elapsed().as_secs_f64(),
        s.auth_ok.load(Ordering::Relaxed),
        s.connect_failed.load(Ordering::Relaxed),
        s.auth_failed.load(Ordering::Relaxed),
        s.dropped.load(Ordering::Relaxed),
        s.pongs.load(Ordering::Relaxed),
    );
}
