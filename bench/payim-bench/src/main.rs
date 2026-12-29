//! PayIM 压测客户端(任务 3.2)。子命令:
//!   msg       单聊:N 对用户,按给定总速率发文本,测 ack 与端到端(发送→对端收到推送)延迟
//!   group     群聊:G 个群、每群 M 人,每群一个发送者,测每个接收者的扇出延迟
//!   transfer  pay-service 转账:并发 C、分散/热点账户,测 TPS 与延迟
//!   redpacket pay-service 红包:单红包突发抢占 / 多红包并发抢占
//! 连接数压测用 scripts/loadtest-conn。所有数字都是本进程实测;延迟时间戳来自同一进程的单调时钟。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use im_server::proto::frame::Body;
use im_server::proto::msg_content::Content;
use im_server::proto::{
    AuthReq, ChatType, ErrorCode, Frame, MsgContent, MsgType, SendMsgReq, TextContent,
};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use prost::Message as _;
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tokio_tungstenite::tungstenite::Message as WsMsg;

// ------------------------------------------------------------ 参数

struct Args(HashMap<String, String>);
impl Args {
    fn parse(it: impl Iterator<Item = String>) -> Args {
        let mut m = HashMap::new();
        let v: Vec<String> = it.collect();
        let mut i = 0;
        while i < v.len() {
            let k = v[i].trim_start_matches("--").to_string();
            if i + 1 < v.len() && !v[i + 1].starts_with("--") {
                m.insert(k, v[i + 1].clone());
                i += 2;
            } else {
                m.insert(k, "true".into());
                i += 1;
            }
        }
        Args(m)
    }
    fn s(&self, k: &str, d: &str) -> String {
        self.0.get(k).cloned().unwrap_or_else(|| d.to_string())
    }
    fn n(&self, k: &str, d: u64) -> u64 {
        self.0.get(k).map_or(d, |v| v.parse().unwrap_or_else(|_| panic!("--{k} 需要整数")))
    }
    fn f(&self, k: &str, d: f64) -> f64 {
        self.0.get(k).map_or(d, |v| v.parse().unwrap_or_else(|_| panic!("--{k} 需要数字")))
    }
}

struct Cfg {
    im_http: String,
    im_ws: String,
    pay: String,
    secret: String,
}
impl Cfg {
    fn from(a: &Args) -> Cfg {
        Cfg {
            im_http: a.s("im-http", "http://im-server:8080"),
            im_ws: a.s("im-ws", "ws://im-server:8080/ws"),
            pay: a.s("pay", "http://pay-service:8081"),
            secret: a.s("secret", "dev-only-jwt-secret-change-me-0123456789abcdef"),
        }
    }
}

// ------------------------------------------------------------ 工具

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}
fn now_ns() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
}

fn token(secret: &str, uid: u64, aud: &str) -> String {
    encode(
        &Header::new(Algorithm::HS256),
        &json!({"sub": uid.to_string(), "did": format!("d{uid}"), "exp": now_s() + 7200, "aud": aud,
                "jti": format!("j{uid}-{}", now_ns())}),
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap()
}

/// xorshift 随机数,避免引入 rand。
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Default, Clone)]
struct Lat(Vec<u32>); // 微秒
impl Lat {
    fn push(&mut self, d: Duration) {
        self.0.push(d.as_micros().min(u32::MAX as u128) as u32);
    }
    fn merge(&mut self, o: Lat) {
        self.0.extend(o.0);
    }
    fn summary(&mut self) -> Value {
        self.0.sort_unstable();
        let n = self.0.len();
        let p = |q: f64| -> f64 {
            if n == 0 {
                0.0
            } else {
                self.0[(((n - 1) as f64) * q) as usize] as f64 / 1000.0
            }
        };
        let mean = if n == 0 { 0.0 } else { self.0.iter().map(|&x| x as f64).sum::<f64>() / n as f64 / 1000.0 };
        json!({"n": n, "mean_ms": r2(mean), "p50_ms": r2(p(0.5)), "p95_ms": r2(p(0.95)),
               "p99_ms": r2(p(0.99)), "max_ms": r2(p(1.0))})
    }
}
fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .pool_max_idle_per_host(512)
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
}

async fn pay_call(
    c: &reqwest::Client,
    cfg: &Cfg,
    method: &str,
    uid: u64,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let url = format!("{}/api/pay/v1{path}", cfg.pay);
    let mut r = if method == "GET" { c.get(url) } else { c.post(url) };
    r = r
        .bearer_auth(token(&cfg.secret, uid, "payim-pay"))
        .header("Idempotency-Key", format!("b-{uid}-{}", now_ns()));
    if let Some(b) = body {
        r = r.json(&b);
    }
    match r.send().await {
        Ok(resp) => {
            let s = resp.status().as_u16();
            (s, resp.json().await.unwrap_or(Value::Null))
        }
        Err(_) => (0, Value::Null),
    }
}

async fn im_call(c: &reqwest::Client, cfg: &Cfg, method: &str, uid: u64, path: &str, body: Value) -> (u16, Value) {
    let url = format!("{}{path}", cfg.im_http);
    let r = if method == "GET" { c.get(url) } else { c.post(url).json(&body) };
    match r.bearer_auth(token(&cfg.secret, uid, "payim-im")).send().await {
        Ok(resp) => {
            let s = resp.status().as_u16();
            (s, resp.json().await.unwrap_or(Value::Null))
        }
        Err(_) => (0, Value::Null),
    }
}

/// 并发执行一组异步任务(最多 `par` 个同时在途)。
async fn par_for<F, Fut>(n: u64, par: usize, f: F)
where
    F: Fn(u64) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let f = Arc::new(f);
    let sem = Arc::new(Semaphore::new(par));
    let mut hs = Vec::new();
    for i in 0..n {
        let p = sem.clone().acquire_owned().await.unwrap();
        let f = f.clone();
        hs.push(tokio::spawn(async move {
            f(i).await;
            drop(p);
        }));
    }
    for h in hs {
        let _ = h.await;
    }
}

// ------------------------------------------------------------ 消息压测(单聊 / 群聊)

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws_connect(cfg: &Cfg, uid: u64) -> Result<Ws, String> {
    let (mut ws, _) = tokio_tungstenite::connect_async(&cfg.im_ws).await.map_err(|e| e.to_string())?;
    let auth = Frame {
        req_id: 1,
        body: Some(Body::AuthReq(AuthReq {
            token: token(&cfg.secret, uid, "payim-im"),
            device_id: format!("d{uid}"),
            platform: "web".into(),
            app_version: "bench".into(),
            ..Default::default()
        })),
    };
    ws.send(WsMsg::Binary(auth.encode_to_vec())).await.map_err(|e| e.to_string())?;
    loop {
        match tokio::time::timeout(Duration::from_secs(20), ws.next()).await {
            Ok(Some(Ok(WsMsg::Binary(b)))) => {
                if let Some(Body::AuthResp(r)) = Frame::decode(b.as_slice()).ok().and_then(|f| f.body) {
                    return if r.code == ErrorCode::Ok as i32 { Ok(ws) } else { Err(format!("auth code {}", r.code)) };
                }
            }
            Ok(Some(Ok(_))) => {}
            _ => return Err("auth timeout/closed".into()),
        }
    }
}

struct MsgShared {
    epoch: Instant,
    run_id: u64,
    /// 测量窗口起点(相对 epoch 的微秒)。窗口前发出的消息不计入统计(预热)。
    measure_from_us: AtomicU64,
    stop_send: AtomicBool,
    done: AtomicBool,
    sent: AtomicU64,
    acked: AtomicU64,
    ack_err: AtomicU64,
    recv: AtomicU64,
    dropped_conn: AtomicU64,
}

#[derive(Default)]
struct MsgOut {
    ack: Lat,
    e2e: Lat,
}

fn text_req(cid: String, chat: ChatType, to: u64, group: u64, text: String) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid,
        chat_type: chat as i32,
        to_uid: to,
        group_id: group,
        msg_type: MsgType::Text as i32,
        content: Some(MsgContent { content: Some(Content::Text(TextContent { text, at_uids: vec![] })) }),
        ..Default::default()
    }
}

/// 一个连接:可选地作为发送者(period 为发送间隔),始终接收推送。
#[allow(clippy::too_many_arguments)]
async fn msg_conn(
    mut ws: Ws,
    uid: u64,
    send_to: Option<(ChatType, u64, u64)>,
    period: Duration,
    phase: Duration,
    payload_pad: usize,
    sh: Arc<MsgShared>,
) -> MsgOut {
    let mut out = MsgOut::default();
    let mut inflight: HashMap<u64, (Instant, bool)> = HashMap::new();
    let mut next_id = 10u64;
    let pad = "x".repeat(payload_pad);
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + phase, period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut seq_local = 0u64;
    // 每次运行唯一:否则复用同一批 uid 重跑时命中服务端去重,测到的是去重路径而不是落库路径。
    let run_id = sh.run_id;
    let mut stop_poll = tokio::time::interval(Duration::from_millis(200));
    loop {
        tokio::select! {
            _ = stop_poll.tick() => {
                if sh.done.load(Ordering::Relaxed) { break; }
            }
            _ = tick.tick(), if send_to.is_some() && !sh.stop_send.load(Ordering::Relaxed) => {
                let (chat, to, gid) = send_to.unwrap();
                seq_local += 1;
                let ts = sh.epoch.elapsed().as_micros() as u64;
                let text = format!("{ts}|{pad}");
                let id = next_id; next_id += 1;
                let f = Frame { req_id: id, body: Some(Body::SendMsgReq(text_req(format!("c{uid}-{run_id}-{seq_local}"), chat, to, gid, text))) };
                if ws.send(WsMsg::Binary(f.encode_to_vec())).await.is_err() { sh.dropped_conn.fetch_add(1, Ordering::Relaxed); break; }
                sh.sent.fetch_add(1, Ordering::Relaxed);
                inflight.insert(id, (Instant::now(), ts >= sh.measure_from_us.load(Ordering::Relaxed)));
            }
            m = ws.next() => match m {
                Some(Ok(WsMsg::Binary(b))) => match Frame::decode(b.as_slice()).ok() {
                    Some(Frame { req_id, body: Some(Body::SendMsgAck(a)) }) => {
                        if let Some((t0, measured)) = inflight.remove(&req_id) {
                            if a.code == ErrorCode::Ok as i32 {
                                sh.acked.fetch_add(1, Ordering::Relaxed);
                                if measured { out.ack.push(t0.elapsed()); }
                            } else { sh.ack_err.fetch_add(1, Ordering::Relaxed); }
                        }
                    }
                    Some(Frame { body: Some(Body::PushMsg(p)), .. }) => {
                        let now = sh.epoch.elapsed().as_micros() as u64;
                        sh.recv.fetch_add(1, Ordering::Relaxed);
                        if let Some(Content::Text(t)) = p.msg.and_then(|m| m.content).and_then(|c| c.content) {
                            if let Some(ts) = t.text.split('|').next().and_then(|s| s.parse::<u64>().ok()) {
                                if ts >= sh.measure_from_us.load(Ordering::Relaxed) {
                                    out.e2e.push(Duration::from_micros(now.saturating_sub(ts)));
                                }
                            }
                        }
                    }
                    Some(Frame { body: Some(Body::Kick(_)), .. }) => { sh.dropped_conn.fetch_add(1, Ordering::Relaxed); break; }
                    _ => {}
                },
                Some(Ok(_)) => {}
                _ => { sh.dropped_conn.fetch_add(1, Ordering::Relaxed); break; }
            }
        }
    }
    out
}

/// 建立 n 个已鉴权连接(限速 + 并发上限)。返回 (uid, ws)。
async fn connect_many(cfg: &Arc<Cfg>, uids: Vec<u64>, per_sec: u64) -> Vec<(u64, Ws)> {
    let out = Arc::new(tokio::sync::Mutex::new(Vec::with_capacity(uids.len())));
    let sem = Arc::new(Semaphore::new(256));
    let fails = Arc::new(AtomicU64::new(0));
    let mut hs = Vec::new();
    let interval = Duration::from_secs_f64(1.0 / per_sec as f64);
    let mut next = tokio::time::Instant::now();
    for uid in uids {
        next += interval;
        tokio::time::sleep_until(next).await;
        let p = sem.clone().acquire_owned().await.unwrap();
        let (cfg, out, fails) = (cfg.clone(), out.clone(), fails.clone());
        hs.push(tokio::spawn(async move {
            match ws_connect(&cfg, uid).await {
                Ok(ws) => out.lock().await.push((uid, ws)),
                Err(e) => {
                    if fails.fetch_add(1, Ordering::Relaxed) < 3 {
                        eprintln!("connect uid={uid} failed: {e}");
                    }
                }
            }
            drop(p);
        }));
    }
    for h in hs {
        let _ = h.await;
    }
    let f = fails.load(Ordering::Relaxed);
    if f > 0 {
        eprintln!("WARN: {f} 个连接建立失败");
    }
    Arc::try_unwrap(out).ok().unwrap().into_inner()
}

async fn cmd_msg(a: Args, group: bool) {
    let cfg = Arc::new(Cfg::from(&a));
    let uid_base = a.n("uid-base", 5_000_000);
    let duration = a.n("duration", 30);
    let warmup = a.n("warmup", 5);
    let rate = a.f("rate", 1000.0); // 总发送速率 msg/s
    let pad = a.n("payload-bytes", 32) as usize;
    let c = http_client();

    // 拓扑
    // 单聊:pairs 对 (a=base+2i, b=base+2i+1),a 向 b 发。
    // 群聊:groups 个群,每群 members 人,成员 0 为发送者。
    let (senders, all_uids): (Vec<(u64, (ChatType, u64, u64))>, Vec<u64>);
    if !group {
        let pairs = a.n("pairs", 1000);
        let setup_t = Instant::now();
        let cfg2 = cfg.clone();
        let c2 = c.clone();
        par_for(pairs, 64, move |i| {
            let (cfg, c) = (cfg2.clone(), c2.clone());
            async move {
                let (ua, ub) = (uid_base + 2 * i, uid_base + 2 * i + 1);
                let (s, _) = im_call(&c, &cfg, "POST", ua, "/v1/friends", json!({"uid": ub})).await;
                if s != 200 {
                    eprintln!("add friend failed {s}");
                }
            }
        })
        .await;
        eprintln!("好友关系建立 {pairs} 对,耗时 {:.1}s", setup_t.elapsed().as_secs_f64());
        senders = (0..pairs).map(|i| (uid_base + 2 * i, (ChatType::Single, uid_base + 2 * i + 1, 0))).collect();
        all_uids = (0..pairs * 2).map(|i| uid_base + i).collect();
    } else {
        let groups = a.n("groups", 1);
        let members = a.n("members", 200);
        let mut ss = vec![];
        let mut all = vec![];
        for g in 0..groups {
            let first = uid_base + g * members;
            let uids: Vec<u64> = (0..members).map(|i| first + i).collect();
            let (s, b) = im_call(&c, &cfg, "POST", first, "/v1/groups",
                json!({"name": format!("bench-{g}"), "member_uids": &uids[1..]})).await;
            assert_eq!(s, 200, "create group: {b}");
            let gid = b["group_id"].as_u64().unwrap();
            ss.push((first, (ChatType::Group, 0, gid)));
            all.extend(uids);
        }
        senders = ss;
        all_uids = all;
    }

    let t_conn = Instant::now();
    let conns = connect_many(&cfg, all_uids.clone(), a.n("connect-rate", 1500)).await;
    eprintln!("已连接 {}/{} 个连接,耗时 {:.1}s", conns.len(), all_uids.len(), t_conn.elapsed().as_secs_f64());
    tokio::time::sleep(Duration::from_secs(2)).await;

    let epoch = Instant::now();
    let sh = Arc::new(MsgShared {
        epoch,
        run_id: (now_ns() % 1_000_000_000_000) as u64,
        measure_from_us: AtomicU64::new((warmup * 1_000_000) as u64),
        stop_send: AtomicBool::new(false),
        done: AtomicBool::new(false),
        sent: AtomicU64::new(0),
        acked: AtomicU64::new(0),
        ack_err: AtomicU64::new(0),
        recv: AtomicU64::new(0),
        dropped_conn: AtomicU64::new(0),
    });
    let sender_map: HashMap<u64, (ChatType, u64, u64)> = senders.iter().cloned().collect();
    let n_senders = sender_map.len() as f64;
    let period = Duration::from_secs_f64(n_senders / rate);
    let mut hs = Vec::new();
    for (i, (uid, ws)) in conns.into_iter().enumerate() {
        let st = sender_map.get(&uid).cloned();
        let phase = Duration::from_micros((i as u64 * 7919) % (period.as_micros() as u64).max(1));
        hs.push(tokio::spawn(msg_conn(ws, uid, st, period, phase, pad, sh.clone())));
    }
    let total = warmup + duration;
    let mut last = (0u64, 0u64);
    for t in 1..=total {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if t % 5 == 0 {
            let (s, r) = (sh.sent.load(Ordering::Relaxed), sh.recv.load(Ordering::Relaxed));
            eprintln!("[{t:>3}s] sent={s} (+{}) recv={r} (+{}) acked={} err={} dropped={}",
                s - last.0, r - last.1, sh.acked.load(Ordering::Relaxed), sh.ack_err.load(Ordering::Relaxed), sh.dropped_conn.load(Ordering::Relaxed));
            last = (s, r);
        }
    }
    sh.stop_send.store(true, Ordering::Relaxed);
    let sent_end = sh.sent.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(3)).await; // 收尾
    let recv_end = sh.recv.load(Ordering::Relaxed);
    sh.done.store(true, Ordering::Relaxed);
    // 通知各连接退出:关闭发送后 inflight 空即退出;接收端靠超时终止
    let mut ack = Lat::default();
    let mut e2e = Lat::default();
    for h in hs {
        if let Ok(Ok(o)) = tokio::time::timeout(Duration::from_secs(10), h).await {
            ack.merge(o.ack);
            e2e.merge(o.e2e);
        }
    }
    let members = if group { a.n("members", 200) } else { 2 };
    let expect_per_msg = if group { members - 1 } else { 1 };
    println!(
        "{}",
        serde_json::to_string(&json!({
            "kind": if group {"group"} else {"msg"},
            "target_rate": rate, "duration_s": duration, "warmup_s": warmup,
            "senders": sender_map.len(), "connections": all_uids.len(), "members_per_group": members,
            "payload_bytes": pad,
            "sent_total": sent_end, "acked": sh.acked.load(Ordering::Relaxed), "ack_err": sh.ack_err.load(Ordering::Relaxed),
            "recv_total": recv_end, "expected_recv_per_msg": expect_per_msg,
            "send_rate_msg_s": r2(sent_end as f64 / total as f64),
            "deliver_rate_msg_s": r2(recv_end as f64 / total as f64),
            "dropped_conn": sh.dropped_conn.load(Ordering::Relaxed),
            "ack_latency": ack.summary(), "e2e_latency": e2e.summary(),
        }))
        .unwrap()
    );
}

// ------------------------------------------------------------ pay 压测

async fn fund(c: &reqwest::Client, cfg: &Arc<Cfg>, uids: Vec<u64>, amount: u64) {
    let cfg = cfg.clone();
    let c = c.clone();
    let uids = Arc::new(uids);
    let n = uids.len() as u64;
    par_for(n, 32, move |i| {
        let (c, cfg, uids) = (c.clone(), cfg.clone(), uids.clone());
        async move {
            let (s, b) = pay_call(&c, &cfg, "POST", uids[i as usize], "/recharges", Some(json!({"channel": "SIM", "amount": amount}))).await;
            if s != 200 {
                eprintln!("recharge failed {s} {b}");
            }
        }
    })
    .await;
}

struct PayOut {
    lat: Lat,
    codes: HashMap<u16, u64>,
}

async fn run_closed_loop<F, Fut>(conc: u64, warmup: u64, duration: u64, f: F) -> (PayOut, f64)
where
    F: Fn(u64, u64) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = u16> + Send + 'static,
{
    let f = Arc::new(f);
    let start = Instant::now();
    let measure_from = start + Duration::from_secs(warmup);
    let end = measure_from + Duration::from_secs(duration);
    let mut hs = Vec::new();
    for w in 0..conc {
        let f = f.clone();
        hs.push(tokio::spawn(async move {
            let mut lat = Lat::default();
            let mut codes: HashMap<u16, u64> = HashMap::new();
            let mut i = 0u64;
            loop {
                let t0 = Instant::now();
                if t0 >= end {
                    break;
                }
                let code = f(w, i).await;
                i += 1;
                if t0 >= measure_from {
                    lat.push(t0.elapsed());
                    *codes.entry(code).or_default() += 1;
                }
            }
            PayOut { lat, codes }
        }));
    }
    let mut all = PayOut { lat: Lat::default(), codes: HashMap::new() };
    for h in hs {
        let o = h.await.unwrap();
        all.lat.merge(o.lat);
        for (k, v) in o.codes {
            *all.codes.entry(k).or_default() += v;
        }
    }
    (all, duration as f64)
}

fn pay_report(kind: &str, extra: Value, mut o: PayOut, secs: f64) {
    let total: u64 = o.codes.values().sum();
    let ok = o.codes.get(&200).copied().unwrap_or(0);
    let codes: HashMap<String, u64> = o.codes.iter().map(|(k, v)| (k.to_string(), *v)).collect();
    println!(
        "{}",
        serde_json::to_string(&json!({
            "kind": kind, "params": extra, "requests": total, "ok_200": ok,
            "rps_all": r2(total as f64 / secs), "tps_ok": r2(ok as f64 / secs),
            "error_rate": r2(if total == 0 {0.0} else { (total - ok) as f64 / total as f64 }),
            "status_codes": codes, "latency": o.lat.summary(),
        }))
        .unwrap()
    );
}

async fn cmd_transfer(a: Args) {
    let cfg = Arc::new(Cfg::from(&a));
    let c = http_client();
    let mode = a.s("mode", "spread"); // spread | hot-sender | hot-receiver
    let users = a.n("users", 2000);
    let conc = a.n("concurrency", 32);
    let duration = a.n("duration", 30);
    let warmup = a.n("warmup", 10);
    let base = a.n("uid-base", 7_000_000);
    let confirm = a.0.contains_key("confirm");
    let balance = a.n("balance", 100_000_000);
    let uids: Vec<u64> = (0..users).map(|i| base + i).collect();
    if !a.0.contains_key("no-fund") {
        let t = Instant::now();
        fund(&c, &cfg, uids.clone(), balance).await;
        eprintln!("充值 {users} 个账户,耗时 {:.1}s", t.elapsed().as_secs_f64());
    }
    let (c2, cfg2) = (c.clone(), cfg.clone());
    let mode2 = mode.clone();
    let (out, secs) = run_closed_loop(conc, warmup, duration, move |w, i| {
        let (c, cfg, mode) = (c2.clone(), cfg2.clone(), mode2.clone());
        async move {
            let mut rng = Rng::new(w * 1_000_003 + i + now_ns() as u64);
            let (from, to) = match mode.as_str() {
                "hot-sender" => (base, base + 1 + rng.below(users - 1)),
                "hot-receiver" => (base + 1 + rng.below(users - 1), base),
                _ => {
                    let f = rng.below(users);
                    let mut t = rng.below(users);
                    if t == f {
                        t = (t + 1) % users;
                    }
                    (base + f, base + t)
                }
            };
            let (s, b) = pay_call(&c, &cfg, "POST", from, "/transfers", Some(json!({"toUserId": to, "amount": 1}))).await;
            if confirm && s == 200 {
                let id = b["id"].as_u64().unwrap();
                let (s2, _) = pay_call(&c, &cfg, "POST", to, &format!("/transfers/{id}/confirm"), None).await;
                return if s2 == 200 { 200 } else { s2 };
            }
            s
        }
    })
    .await;
    pay_report("transfer", json!({"mode": mode, "users": users, "concurrency": conc, "confirm": confirm, "duration_s": duration, "warmup_s": warmup}), out, secs);
}

async fn cmd_redpacket(a: Args) {
    let cfg = Arc::new(Cfg::from(&a));
    let c = http_client();
    let scenario = a.s("scenario", "burst"); // burst | multi | exhausted
    let members = a.n("members", 500);
    let conc = a.n("concurrency", 128);
    let base = a.n("uid-base", 9_000_000);
    let count = a.n("count", 100); // 每个红包份数(<=200)
    let uids: Vec<u64> = (0..members).map(|i| base + i).collect();
    // 建群
    // 单次请求最多 200 个 uid:先建群带前 150 个,其余分批邀请
    let first = (members as usize).min(151);
    let (s, b) = im_call(&c, &cfg, "POST", base, "/v1/groups", json!({"name": "bench-rp", "member_uids": &uids[1..first]})).await;
    assert_eq!(s, 200, "create group: {b}");
    let conv = b["conv_id"].as_str().unwrap().to_string();
    let gid = b["group_id"].as_u64().unwrap();
    for chunk in uids[first..].chunks(150) {
        let (s, b) = im_call(&c, &cfg, "POST", base, &format!("/v1/groups/{gid}/members"), json!({"uids": chunk})).await;
        assert_eq!(s, 200, "invite: {b}");
    }
    fund(&c, &cfg, vec![base], 100_000_000).await;
    let create = |amount: u64| {
        let (c, cfg, conv) = (c.clone(), cfg.clone(), conv.clone());
        async move {
            let (s, rp) = pay_call(&c, &cfg, "POST", base, "/red-packets",
                Some(json!({"conversationId": conv, "kind": "RANDOM", "totalAmount": amount, "count": count}))).await;
            assert_eq!(s, 200, "create packet {rp}");
            rp["id"].as_u64().unwrap()
        }
    };
    match scenario.as_str() {
        // 单红包:rounds 轮,每轮新建 1 个红包,members 个不同成员以并发 conc 同时抢;统计抢占请求速率与有效领取
        "burst" | "exhausted" => {
            let rounds = a.n("rounds", 20);
            let hammer = scenario == "exhausted"; // exhausted:每轮抢空后再持续打 hammer-secs 秒空红包(拒绝路径)
            let hammer_secs = a.n("hammer-secs", 10);
            let mut lat = Lat::default();
            let mut codes: HashMap<u16, u64> = HashMap::new();
            let mut wins = 0u64;
            let mut total_secs = 0f64;
            let mut oversell = 0u64;
            for _ in 0..rounds {
                let id = create(count * 100).await;
                let t = Instant::now();
                let res = Arc::new(tokio::sync::Mutex::new((Lat::default(), HashMap::<u16, u64>::new(), 0u64)));
                let (c2, cfg2, uids2, res2) = (c.clone(), cfg.clone(), Arc::new(uids.clone()), res.clone());
                par_for(members, conc as usize, move |i| {
                    let (c, cfg, uids, res) = (c2.clone(), cfg2.clone(), uids2.clone(), res2.clone());
                    async move {
                        let t0 = Instant::now();
                        let (s, _) = pay_call(&c, &cfg, "POST", uids[i as usize], &format!("/red-packets/{id}/claim"), None).await;
                        let mut g = res.lock().await;
                        g.0.push(t0.elapsed());
                        *g.1.entry(s).or_default() += 1;
                        if s == 200 { g.2 += 1; }
                    }
                })
                .await;
                total_secs += t.elapsed().as_secs_f64();
                let g = res.lock().await;
                lat.merge(g.0.clone());
                for (k, v) in &g.1 { *codes.entry(*k).or_default() += v; }
                wins += g.2;
                if g.2 > count { oversell += g.2 - count; }
            }
            let mut out = PayOut { lat, codes };
            let total: u64 = out.codes.values().sum();
            let extra = json!({"scenario": scenario, "members": members, "count": count, "rounds": rounds, "concurrency": conc,
                               "valid_claims": wins, "expected_valid": count * rounds, "oversell": oversell});
            pay_report("redpacket-burst", extra, PayOut { lat: std::mem::take(&mut out.lat), codes: std::mem::take(&mut out.codes) }, total_secs.max(0.001));
            let _ = total;
            if hammer {
                // 红包已抢空,持续请求(同一红包,随机成员),测拒绝路径吞吐
                let id = create(count * 100).await;
                par_for(members, 128, {
                    let (c, cfg, uids) = (c.clone(), cfg.clone(), Arc::new(uids.clone()));
                    move |i| {
                        let (c, cfg, uids) = (c.clone(), cfg.clone(), uids.clone());
                        async move { pay_call(&c, &cfg, "POST", uids[i as usize], &format!("/red-packets/{id}/claim"), None).await; }
                    }
                })
                .await;
                let (c2, cfg2, uids2) = (c.clone(), cfg.clone(), Arc::new(uids.clone()));
                let (o, secs) = run_closed_loop(conc, 3, hammer_secs, move |w, i| {
                    let (c, cfg, uids) = (c2.clone(), cfg2.clone(), uids2.clone());
                    async move {
                        let u = uids[((w * 7 + i * 13) % uids.len() as u64) as usize];
                        pay_call(&c, &cfg, "POST", u, &format!("/red-packets/{id}/claim"), None).await.0
                    }
                })
                .await;
                pay_report("redpacket-exhausted", json!({"members": members, "concurrency": conc, "note": "红包已抢空/已领过,请求走拒绝或幂等路径"}), o, secs);
            }
        }
        // 多红包并发:packets 个红包(每个 count 份),conc 个 worker 各自抢随机红包,统计有效领取吞吐
        "multi" => {
            let packets = a.n("packets", 500);
            let t = Instant::now();
            let ids: Arc<Vec<u64>> = Arc::new({
                let mut v = vec![];
                for _ in 0..packets { v.push(create(count * 100).await); }
                v
            });
            eprintln!("创建 {packets} 个红包,耗时 {:.1}s", t.elapsed().as_secs_f64());
            // 每个 (红包, 成员) 只领一次:任务 = packets*members 中取不重复的 (p, m) 对,按全局计数器分配
            let ctr = Arc::new(AtomicU64::new(0));
            let uids = Arc::new(uids);
            let duration = a.n("duration", 20);
            let (c2, cfg2) = (c.clone(), cfg.clone());
            let (out, secs) = run_closed_loop(conc, 0, duration, move |_w, _i| {
                let (c, cfg, ids, uids, ctr) = (c2.clone(), cfg2.clone(), ids.clone(), uids.clone(), ctr.clone());
                async move {
                    let k = ctr.fetch_add(1, Ordering::Relaxed);
                    let n = ids.len() as u64 * uids.len() as u64;
                    let k = k % n;
                    let (p, m) = (k % ids.len() as u64, k / ids.len() as u64);
                    pay_call(&c, &cfg, "POST", uids[m as usize], &format!("/red-packets/{}/claim", ids[p as usize]), None).await.0
                }
            })
            .await;
            pay_report("redpacket-multi", json!({"packets": packets, "count_each": count, "members": members, "concurrency": conc, "duration_s": duration}), out, secs);
        }
        other => panic!("unknown scenario {other}"),
    }
}

#[tokio::main]
async fn main() {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().unwrap_or_default();
    let a = Args::parse(it);
    match cmd.as_str() {
        "msg" => cmd_msg(a, false).await,
        "group" => cmd_msg(a, true).await,
        "transfer" => cmd_transfer(a).await,
        "redpacket" => cmd_redpacket(a).await,
        _ => {
            eprintln!("usage: payim-bench <msg|group|transfer|redpacket> [--k v ...]  (见 bench/README.md)");
            std::process::exit(2)
        }
    }
}
