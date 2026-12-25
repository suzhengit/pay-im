//! 网关端到端测试:真实 TCP + WebSocket 客户端。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{encode, EncodingKey, Header};
use prost::Message as _;
use serde_json::json;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message as WsMsg;

use super::*;
use crate::proto::frame::Body;
use crate::proto::{AuthReq, ErrorCode, Frame, Ping, SendMsgReq};

const SECRET: &[u8] = b"test-secret";

fn now_s() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn token_with(uid: u64, did: &str, exp: i64) -> String {
    encode(
        &Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"sub": uid.to_string(), "did": did, "exp": exp, "aud": "payim-im", "jti": "t"}),
        &EncodingKey::from_secret(SECRET),
    )
    .unwrap()
}

fn token(uid: u64, did: &str) -> String {
    token_with(uid, did, now_s() + 600)
}

fn fast_cfg() -> GatewayConfig {
    GatewayConfig {
        auth_timeout: Duration::from_millis(300),
        shutdown_spread: Duration::from_millis(100),
        drain_timeout: Duration::from_secs(3),
        ..GatewayConfig::default()
    }
}

#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<String>>,
}

#[async_trait]
impl Dispatcher for Recorder {
    async fn on_connect(&self, c: &ConnInfo, a: &AuthReq) {
        self.events
            .lock()
            .unwrap()
            .push(format!("connect:{}:{}", c.uid, a.device_id));
    }
    async fn on_frame(&self, c: &ConnInfo, f: Frame) {
        let kind = match f.body {
            Some(Body::SendMsgReq(r)) => format!("send:{}", r.client_msg_id),
            _ => "other".into(),
        };
        self.events
            .lock()
            .unwrap()
            .push(format!("frame:{}:{kind}", c.uid));
    }
    async fn on_disconnect(&self, c: &ConnInfo) {
        self.events
            .lock()
            .unwrap()
            .push(format!("disconnect:{}", c.uid));
    }
}

struct Harness {
    gw: Arc<Gateway>,
    addr: SocketAddr,
}

async fn start_with(cfg: GatewayConfig, rec: Option<Arc<Recorder>>) -> Harness {
    let mut v = JwtVerifier::new();
    v.add_dev_hs256(SECRET);
    let mut gw = Gateway::new(cfg, v);
    if let Some(r) = rec {
        gw = gw.with_dispatcher(r);
    }
    let gw = Arc::new(gw);
    let app = crate::app().merge(gw.router());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    Harness { gw, addr }
}

async fn start() -> Harness {
    start_with(fast_cfg(), None).await
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(h: &Harness) -> Client {
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", h.addr))
        .await
        .unwrap();
    ws
}

fn enc(body: Body, req_id: u64) -> WsMsg {
    WsMsg::Binary(
        Frame {
            req_id,
            body: Some(body),
        }
        .encode_to_vec(),
    )
}

fn auth_msg(tok: String, did: &str, platform: &str) -> WsMsg {
    enc(
        Body::AuthReq(AuthReq {
            token: tok,
            device_id: did.into(),
            platform: platform.into(),
            ..Default::default()
        }),
        1,
    )
}

async fn next_frame(ws: &mut Client) -> Result<Frame, Option<u16>> {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("timeout")
        {
            Some(Ok(WsMsg::Binary(b))) => return Ok(Frame::decode(b.as_slice()).unwrap()),
            Some(Ok(WsMsg::Close(c))) => return Err(c.map(|f| u16::from(f.code))),
            Some(Ok(_)) => continue,
            Some(Err(_)) | None => return Err(None),
        }
    }
}

/// 读到关闭为止,返回 close code(中途的数据帧丢弃)。
async fn expect_close(ws: &mut Client) -> Option<u16> {
    loop {
        match next_frame(ws).await {
            Ok(_) => continue,
            Err(c) => return c,
        }
    }
}

async fn login(h: &Harness, uid: u64, did: &str, platform: &str) -> Client {
    let mut ws = connect(h).await;
    ws.send(auth_msg(token(uid, did), did, platform))
        .await
        .unwrap();
    let f = next_frame(&mut ws).await.unwrap();
    match f.body {
        Some(Body::AuthResp(r)) => {
            assert_eq!(r.code, ErrorCode::Ok as i32, "{r:?}");
            assert_eq!(r.uid, uid);
            assert_eq!(r.heartbeat_interval_s, 25);
            assert!(r.token_expire_at_ms > 0);
        }
        other => panic!("expected AuthResp, got {other:?}"),
    }
    ws
}

async fn wait_until(mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("condition not reached");
}

#[tokio::test]
async fn auth_success_registers_and_unregisters_and_exposes_metrics() {
    let h = start().await;
    let mut ws = login(&h, 42, "d1", "ios").await;
    wait_until(|| h.gw.registry().is_online(42)).await;
    let m = h.gw.metrics().render();
    assert!(m.contains("im_online_connections 1"), "{m}");
    assert!(m.contains("im_online_users 1"), "{m}");

    ws.close(None).await.unwrap();
    wait_until(|| !h.gw.registry().is_online(42)).await;
    wait_until(|| h.gw.metrics().online_connections.get() == 0).await;
}

#[tokio::test]
async fn metrics_endpoint_serves_prometheus_text() {
    let h = start().await;
    let _ws = login(&h, 1, "d", "web").await;
    // 用原始 TCP 发一个 HTTP GET,避免引入 HTTP 客户端依赖。
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(h.addr).await.unwrap();
    s.write_all(b"GET /metrics HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(out.contains("im_online_connections 1"), "{out}");
    assert!(out.contains("im_frames_total{direction=\"in\"}"), "{out}");
}

#[tokio::test]
async fn auth_timeout_closes_4001() {
    let h = start().await;
    let mut ws = connect(&h).await;
    assert_eq!(expect_close(&mut ws).await, Some(4001));
    assert_eq!(
        h.gw.metrics()
            .disconnects_total
            .with_label_values(&["auth_timeout"])
            .get(),
        1
    );
}

#[tokio::test]
async fn bad_token_gets_auth_failed_then_4002() {
    let h = start().await;
    let mut ws = connect(&h).await;
    ws.send(auth_msg("garbage".into(), "d", "ios"))
        .await
        .unwrap();
    match next_frame(&mut ws).await.unwrap().body {
        Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::AuthFailed as i32),
        o => panic!("{o:?}"),
    }
    assert_eq!(expect_close(&mut ws).await, Some(4002));
    assert_eq!(h.gw.registry().connection_count(), 0);
}

#[tokio::test]
async fn expired_token_and_device_mismatch_rejected() {
    let h = start().await;
    let mut ws = connect(&h).await;
    ws.send(auth_msg(token_with(1, "d", now_s() - 60), "d", "ios"))
        .await
        .unwrap();
    match next_frame(&mut ws).await.unwrap().body {
        Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::TokenExpired as i32),
        o => panic!("{o:?}"),
    }
    assert_eq!(expect_close(&mut ws).await, Some(4004));

    let mut ws = connect(&h).await;
    ws.send(auth_msg(token(1, "real"), "spoofed", "ios"))
        .await
        .unwrap();
    match next_frame(&mut ws).await.unwrap().body {
        Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::AuthFailed as i32),
        o => panic!("{o:?}"),
    }
    assert_eq!(expect_close(&mut ws).await, Some(4002));
}

#[tokio::test]
async fn business_frame_before_auth_is_dropped_and_disconnected() {
    let h = start().await;
    let mut ws = connect(&h).await;
    ws.send(enc(Body::SendMsgReq(SendMsgReq::default()), 1))
        .await
        .unwrap();
    assert_eq!(expect_close(&mut ws).await, Some(4002));
}

#[tokio::test]
async fn ping_before_and_after_auth_gets_pong() {
    let h = start().await;
    let mut ws = connect(&h).await;
    ws.send(enc(Body::Ping(Ping { client_time_ms: 7 }), 5))
        .await
        .unwrap();
    let f = next_frame(&mut ws).await.unwrap();
    assert_eq!(f.req_id, 5);
    match f.body {
        Some(Body::Pong(p)) => {
            assert_eq!(p.client_time_ms, 7);
            assert!(p.server_time_ms > 0);
        }
        o => panic!("{o:?}"),
    }
    ws.send(auth_msg(token(3, "d"), "d", "pc")).await.unwrap();
    assert!(matches!(
        next_frame(&mut ws).await.unwrap().body,
        Some(Body::AuthResp(_))
    ));
    ws.send(enc(Body::Ping(Ping { client_time_ms: 9 }), 6))
        .await
        .unwrap();
    assert!(matches!(
        next_frame(&mut ws).await.unwrap().body,
        Some(Body::Pong(_))
    ));
}

#[tokio::test]
async fn idle_connection_is_dropped() {
    let cfg = GatewayConfig {
        idle_timeout: Duration::from_millis(400),
        ..fast_cfg()
    };
    let h = start_with(cfg, None).await;
    let mut ws = login(&h, 8, "d", "ios").await;
    assert_eq!(expect_close(&mut ws).await, Some(4000));
    wait_until(|| !h.gw.registry().is_online(8)).await;
    assert_eq!(
        h.gw.metrics()
            .disconnects_total
            .with_label_values(&["idle_timeout"])
            .get(),
        1
    );
}

#[tokio::test]
async fn heartbeats_keep_connection_alive() {
    let cfg = GatewayConfig {
        idle_timeout: Duration::from_millis(500),
        ..fast_cfg()
    };
    let h = start_with(cfg, None).await;
    let mut ws = login(&h, 8, "d", "ios").await;
    for i in 0..6 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        ws.send(enc(Body::Ping(Ping { client_time_ms: i }), i as u64 + 10))
            .await
            .unwrap();
        assert!(matches!(
            next_frame(&mut ws).await.unwrap().body,
            Some(Body::Pong(_))
        ));
    }
    assert!(h.gw.registry().is_online(8));
}

#[tokio::test]
async fn multi_device_coexist_and_same_platform_kicks_old() {
    let h = start().await;
    let mut mobile = login(&h, 5, "m1", "ios").await;
    let mut pc = login(&h, 5, "p1", "pc").await;
    wait_until(|| h.gw.registry().connection_count() == 2).await;
    assert_eq!(h.gw.registry().user_count(), 1);

    // 同平台(android 也算 mobile)新连接顶掉旧连接
    let mut mobile2 = login(&h, 5, "m2", "android").await;
    match next_frame(&mut mobile).await.unwrap().body {
        Some(Body::Kick(k)) => assert_eq!(k.code, ErrorCode::Kicked as i32),
        o => panic!("{o:?}"),
    }
    assert_eq!(expect_close(&mut mobile).await, Some(4003));
    wait_until(|| h.gw.registry().connection_count() == 2).await;
    assert!(h.gw.registry().is_online(5));

    // 另外两端仍然在线并能收到推送
    let sink = h.gw.sink();
    let out = sink.push_user(
        5,
        encode_frame(&Frame {
            req_id: 99,
            body: None,
        }),
    );
    assert_eq!(out.delivered, 2);
    assert_eq!(next_frame(&mut pc).await.unwrap().req_id, 99);
    assert_eq!(next_frame(&mut mobile2).await.unwrap().req_id, 99);
    assert_eq!(h.gw.metrics().kicks_total.get(), 1);
}

#[tokio::test]
async fn sink_push_delivers_and_reports_offline() {
    let h = start().await;
    let mut ws = login(&h, 11, "d", "web").await;
    let sink = h.gw.sink();
    assert!(sink.is_online(11));
    let out = sink.push_platform(
        11,
        Platform::Web,
        Bytes::from(
            Frame {
                req_id: 7,
                body: None,
            }
            .encode_to_vec(),
        ),
    );
    assert_eq!(out.delivered, 1);
    assert_eq!(next_frame(&mut ws).await.unwrap().req_id, 7);
    assert!(sink.push_platform(11, Platform::Pc, Bytes::new()).offline);
    assert!(sink.push_user(12, Bytes::new()).offline);

    assert_eq!(sink.kick_user(11, "banned"), 1);
    assert!(matches!(
        next_frame(&mut ws).await.unwrap().body,
        Some(Body::Kick(_))
    ));
    assert_eq!(expect_close(&mut ws).await, Some(4003));
}

#[tokio::test]
async fn dispatcher_sees_lifecycle_and_frames() {
    let rec = Arc::new(Recorder::default());
    let h = start_with(fast_cfg(), Some(rec.clone())).await;
    let mut ws = login(&h, 21, "dev", "ios").await;
    ws.send(enc(
        Body::SendMsgReq(SendMsgReq {
            client_msg_id: "c1".into(),
            ..Default::default()
        }),
        2,
    ))
    .await
    .unwrap();
    wait_until(|| rec.events.lock().unwrap().len() >= 2).await;
    ws.close(None).await.unwrap();
    wait_until(|| rec.events.lock().unwrap().len() >= 3).await;
    assert_eq!(
        *rec.events.lock().unwrap(),
        vec!["connect:21:dev", "frame:21:send:c1", "disconnect:21"]
    );
}

#[tokio::test]
async fn rate_limit_returns_error_and_eventually_disconnects() {
    let cfg = GatewayConfig {
        rate_per_sec: 2,
        rate_violation_limit: 5,
        ..fast_cfg()
    };
    let h = start_with(cfg, None).await;
    let mut ws = login(&h, 30, "d", "ios").await;
    // 桶容量 2 + 超限 6 次(> limit 5)= 恰好 8 帧,服务端关闭时没有未读数据,避免 RST 吞掉客户端缓冲。
    for i in 0..8u64 {
        ws.send(enc(Body::SendMsgReq(SendMsgReq::default()), 100 + i))
            .await
            .unwrap();
    }
    let mut limited = 0;
    let close = loop {
        match next_frame(&mut ws).await {
            Ok(f) => {
                if let Some(Body::Error(e)) = f.body {
                    assert_eq!(e.code, ErrorCode::RateLimited as i32);
                    limited += 1;
                }
            }
            Err(c) => break c,
        }
    };
    assert!(limited >= 5, "limited={limited}");
    assert_eq!(close, Some(4008));
}

#[tokio::test]
async fn token_expiry_closes_4004_and_reauth_extends() {
    let h = start().await;
    let mut ws = connect(&h).await;
    ws.send(auth_msg(token_with(60, "d", now_s() + 2), "d", "ios"))
        .await
        .unwrap();
    assert!(matches!(
        next_frame(&mut ws).await.unwrap().body,
        Some(Body::AuthResp(_))
    ));
    // 在到期前用新 token 续期
    tokio::time::sleep(Duration::from_millis(500)).await;
    ws.send(auth_msg(token_with(60, "d", now_s() + 600), "d", "ios"))
        .await
        .unwrap();
    match next_frame(&mut ws).await.unwrap().body {
        Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::Ok as i32),
        o => panic!("{o:?}"),
    }
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert!(
        h.gw.registry().is_online(60),
        "re-auth must extend the session"
    );
    assert_eq!(h.gw.registry().connection_count(), 1);

    // 不续期则到期被关
    let mut ws2 = connect(&h).await;
    ws2.send(auth_msg(token_with(61, "d", now_s() + 1), "d", "ios"))
        .await
        .unwrap();
    assert!(matches!(
        next_frame(&mut ws2).await.unwrap().body,
        Some(Body::AuthResp(_))
    ));
    match next_frame(&mut ws2).await.unwrap().body {
        Some(Body::Error(e)) => assert_eq!(e.code, ErrorCode::TokenExpired as i32),
        o => panic!("{o:?}"),
    }
    assert_eq!(expect_close(&mut ws2).await, Some(4004));
}

#[tokio::test]
async fn reauth_with_other_uid_is_rejected() {
    let h = start().await;
    let mut ws = login(&h, 70, "d", "ios").await;
    ws.send(auth_msg(token(71, "d"), "d", "ios")).await.unwrap();
    match next_frame(&mut ws).await.unwrap().body {
        Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::AuthFailed as i32),
        o => panic!("{o:?}"),
    }
    assert_eq!(expect_close(&mut ws).await, Some(4002));
}

#[tokio::test]
async fn unknown_platform_rejected() {
    let h = start().await;
    let mut ws = connect(&h).await;
    ws.send(auth_msg(token(1, "d"), "d", "toaster"))
        .await
        .unwrap();
    match next_frame(&mut ws).await.unwrap().body {
        Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::InvalidArgument as i32),
        o => panic!("{o:?}"),
    }
    assert_eq!(expect_close(&mut ws).await, Some(4002));
}

#[tokio::test]
async fn oversized_frame_closes_connection() {
    let h = start().await;
    let mut ws = login(&h, 80, "d", "ios").await;
    ws.send(WsMsg::Binary(vec![0u8; 70 * 1024])).await.unwrap();
    // tungstenite 对超限返回 1009 或直接断开,二者都意味着连接被关闭。
    let c = expect_close(&mut ws).await;
    assert!(
        c.is_none() || c == Some(u16::from(CloseCode::Size)),
        "{c:?}"
    );
    wait_until(|| !h.gw.registry().is_online(80)).await;
}

#[tokio::test]
async fn connection_limit_returns_503() {
    let cfg = GatewayConfig {
        max_connections: 1,
        ..fast_cfg()
    };
    let h = start_with(cfg, None).await;
    let _first = connect(&h).await;
    let second = tokio_tungstenite::connect_async(format!("ws://{}/ws", h.addr)).await;
    assert!(second.is_err(), "second connection must be refused");
}

#[tokio::test]
async fn graceful_shutdown_closes_all_with_1001_and_refuses_new() {
    let h = start().await;
    let mut a = login(&h, 90, "d", "ios").await;
    let mut b = login(&h, 91, "d", "pc").await;
    let left = h.gw.shutdown().await;
    assert_eq!(left, 0);
    assert_eq!(expect_close(&mut a).await, Some(1001));
    assert_eq!(expect_close(&mut b).await, Some(1001));
    assert_eq!(h.gw.registry().connection_count(), 0);
    assert!(
        tokio_tungstenite::connect_async(format!("ws://{}/ws", h.addr))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn many_concurrent_connections() {
    let h = start().await;
    let mut set = tokio::task::JoinSet::new();
    // 限制同时握手数:macOS 默认 somaxconn=128,测试不应依赖内核 backlog。
    let gate = Arc::new(tokio::sync::Semaphore::new(32));
    for uid in 1000..1200u64 {
        let url = format!("ws://{}/ws", h.addr);
        let gate = gate.clone();
        set.spawn(async move {
            let permit = gate.acquire_owned().await.unwrap();
            let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
            ws.send(auth_msg(token(uid, "d"), "d", "ios"))
                .await
                .unwrap();
            assert!(matches!(
                next_frame(&mut ws).await.unwrap().body,
                Some(Body::AuthResp(_))
            ));
            drop(permit);
            ws
        });
    }
    let mut keep = Vec::new();
    while let Some(r) = set.join_next().await {
        keep.push(r.unwrap());
    }
    assert_eq!(h.gw.registry().connection_count(), 200);
    assert_eq!(h.gw.metrics().online_connections.get(), 200);
    drop(keep);
    wait_until(|| h.gw.registry().connection_count() == 0).await;
}

// ---------------------------------------------------------------- 安全回归(任务 3.3)

#[tokio::test]
async fn ping_flood_is_rate_limited_and_disconnected() {
    let cfg = GatewayConfig {
        rate_per_sec: 2,
        rate_violation_limit: 5,
        ..fast_cfg()
    };
    let h = start_with(cfg, None).await;
    let mut ws = login(&h, 70, "d", "ios").await;
    for i in 0..12u64 {
        let _ = ws
            .send(enc(Body::Ping(Ping { client_time_ms: 1 }), 500 + i))
            .await;
    }
    assert_eq!(expect_close(&mut ws).await, Some(4008));
    assert!(h.gw.metrics().rate_limited_total.get() >= 6);
}

async fn http_get(addr: SocketAddr, path: &str, auth: Option<&str>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let a = auth
        .map(|t| format!("Authorization: {t}\r\n"))
        .unwrap_or_default();
    s.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: x\r\n{a}Connection: close\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn metrics_token_protects_metrics_endpoint() {
    let mut v = JwtVerifier::new();
    v.add_dev_hs256(SECRET);
    let gw = Arc::new(Gateway::new(fast_cfg(), v).with_metrics_token(Some("s3cret-token".into())));
    let app = crate::app().merge(gw.router());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    assert!(http_get(addr, "/metrics", None)
        .await
        .starts_with("HTTP/1.1 401"));
    assert!(http_get(addr, "/metrics", Some("Bearer wrong"))
        .await
        .starts_with("HTTP/1.1 401"));
    assert!(http_get(addr, "/metrics", Some("Basic s3cret-token"))
        .await
        .starts_with("HTTP/1.1 401"));
    assert!(http_get(addr, "/metrics", Some("Bearer s3cret-token"))
        .await
        .starts_with("HTTP/1.1 200"));
    // /health 不受影响。
    assert!(http_get(addr, "/health", None)
        .await
        .starts_with("HTTP/1.1 200"));
}

#[tokio::test]
async fn overlong_lifetime_token_is_rejected_at_gateway() {
    let h = start().await;
    let mut ws = connect(&h).await;
    let forever = token_with(80, "d", now_s() + 10 * 365 * 86_400);
    ws.send(auth_msg(forever, "d", "ios")).await.unwrap();
    match next_frame(&mut ws).await.unwrap().body {
        Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::AuthFailed as i32),
        other => panic!("expected AuthResp, got {other:?}"),
    }
    assert_eq!(expect_close(&mut ws).await, Some(4002));
}

#[tokio::test]
async fn token_for_other_audience_or_stolen_device_is_rejected() {
    let h = start().await;
    // token 的 did 绑定设备:拿别的设备的 token 登录会 DeviceMismatch。
    let mut ws = connect(&h).await;
    ws.send(auth_msg(
        token(81, "victim-device"),
        "attacker-device",
        "ios",
    ))
    .await
    .unwrap();
    match next_frame(&mut ws).await.unwrap().body {
        Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::AuthFailed as i32),
        other => panic!("expected AuthResp, got {other:?}"),
    }
    assert!(!h.gw.registry().is_online(81));
}
