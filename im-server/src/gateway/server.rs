//! WebSocket 接入、鉴权状态机、心跳/超时、限流、优雅关闭。
//!
//! 每条连接**一个 tokio task**:在同一个 `select!` 里处理 取消信号 / 上行帧 / 下发队列 /
//! 空闲超时 / token 过期 / 关闭抖动,避免 reader+writer 两个 task 的双倍调度与内存开销。
//! 代价是对慢客户端的写需要超时保护(`write_timeout`),否则一次 `send().await`
//! 会让这个 task 的心跳检测失灵。

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use prost::Message as _;
use tokio::time::{sleep_until, timeout, Instant};

use super::auth::{AuthError, Identity, JwtVerifier, NoRevocation, RevocationChecker};
use super::registry::{CloseSpec, ConnSender, Platform, PushOutcome, Registry};
use super::traits::{encode_frame, ConnInfo, Dispatcher, MessageSink, NoopDispatcher};
use crate::metrics::Metrics;
use crate::proto::frame::Body;
use crate::proto::{AuthReq, AuthResp, ErrorCode, ErrorResp, Frame, Kick, Pong};

/// 网关参数。默认值来自协议文档第 1/2 节。
#[derive(Clone, Debug)]
pub struct GatewayConfig {
    /// 建立连接后必须在此时间内发出 AuthReq(超时 close 4001)。
    pub auth_timeout: Duration,
    /// 推荐客户端心跳间隔(秒),随 AuthResp 下发。
    pub heartbeat_interval_s: u32,
    /// 服务端空闲超时(协议:3 × 心跳间隔 = 75s):这么久没收到任何上行帧就断开。
    pub idle_timeout: Duration,
    /// 单次写超时,超时视为客户端不可用。
    pub write_timeout: Duration,
    /// 每连接下发队列容量。
    pub queue_capacity: usize,
    /// 单机连接上限(含未鉴权),超过则 503。
    pub max_connections: usize,
    /// 单帧上限(协议:64 KB)。
    pub max_frame_bytes: usize,
    /// 单连接每秒上行业务帧上限(协议:20)。
    pub rate_per_sec: u32,
    /// 累计被限流次数超过该值则以 4008 断开。
    pub rate_violation_limit: u32,
    /// 优雅关闭时把各连接的关闭时间在此窗口内打散,避免 10 万连接同时重连。
    pub shutdown_spread: Duration,
    /// 优雅关闭最多等待连接排空的时间。
    pub drain_timeout: Duration,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            auth_timeout: Duration::from_secs(5),
            heartbeat_interval_s: 25,
            idle_timeout: Duration::from_secs(75),
            write_timeout: Duration::from_secs(10),
            queue_capacity: 256,
            max_connections: 120_000,
            max_frame_bytes: 64 * 1024,
            rate_per_sec: 20,
            rate_violation_limit: 100,
            shutdown_spread: Duration::from_secs(5),
            drain_timeout: Duration::from_secs(20),
        }
    }
}

pub struct Gateway {
    cfg: GatewayConfig,
    registry: Arc<Registry>,
    metrics: Arc<Metrics>,
    dispatcher: Arc<dyn Dispatcher>,
    verifier: JwtVerifier,
    revocation: Arc<dyn RevocationChecker>,
    shutdown: tokio_util::sync::CancellationToken,
    next_conn_id: AtomicU64,
    open: AtomicUsize,
    /// 非空时 `/metrics` 需要 `Authorization: Bearer <token>`。
    metrics_token: Option<String>,
}

impl Gateway {
    pub fn new(cfg: GatewayConfig, verifier: JwtVerifier) -> Self {
        let metrics = Arc::new(Metrics::new());
        Self {
            cfg,
            registry: Arc::new(Registry::new(metrics.clone())),
            metrics,
            dispatcher: Arc::new(NoopDispatcher),
            verifier,
            revocation: Arc::new(NoRevocation),
            shutdown: tokio_util::sync::CancellationToken::new(),
            next_conn_id: AtomicU64::new(1),
            open: AtomicUsize::new(0),
            metrics_token: None,
        }
    }

    /// 给 `/metrics` 加 Bearer 令牌保护(在线人数、帧量等运营数据不应对公网匿名可读)。
    pub fn with_metrics_token(mut self, token: Option<String>) -> Self {
        self.metrics_token = token.filter(|t| !t.is_empty());
        self
    }

    pub fn with_dispatcher(mut self, d: Arc<dyn Dispatcher>) -> Self {
        self.dispatcher = d;
        self
    }

    pub fn with_revocation(mut self, r: Arc<dyn RevocationChecker>) -> Self {
        self.revocation = r;
        self
    }

    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.metrics
    }

    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// core 用来向在线用户下发消息的出口。
    pub fn sink(&self) -> Arc<dyn MessageSink> {
        self.registry.clone()
    }

    /// `/ws` 与 `/metrics` 路由。与 `crate::app()`(`/health`)用 `Router::merge` 合并。
    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/ws", get(ws_handler))
            .route("/metrics", get(metrics_handler))
            .with_state(self.clone())
    }

    /// 优雅关闭:拒绝新连接,通知所有连接在 `shutdown_spread` 内打散关闭(1001),
    /// 最多等待 `drain_timeout` 排空。返回关闭结束时仍未退出的连接数。
    pub async fn shutdown(&self) -> usize {
        tracing::info!(open = self.open.load(Ordering::Relaxed), "gateway draining");
        self.shutdown.cancel();
        let deadline = Instant::now() + self.cfg.drain_timeout;
        while self.open.load(Ordering::Relaxed) > 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let left = self.open.load(Ordering::Relaxed);
        tracing::info!(left, "gateway drained");
        left
    }
}

fn kick_frame(reason: &str) -> Bytes {
    encode_frame(&Frame {
        req_id: 0,
        body: Some(Body::Kick(Kick {
            code: ErrorCode::Kicked as i32,
            reason: reason.into(),
        })),
    })
}

impl MessageSink for Registry {
    fn push_user(&self, uid: u64, frame: Bytes) -> PushOutcome {
        Registry::push_user(self, uid, frame)
    }
    fn push_platform(&self, uid: u64, platform: Platform, frame: Bytes) -> PushOutcome {
        Registry::push_platform(self, uid, platform, frame)
    }
    fn kick_user(&self, uid: u64, reason: &str) -> usize {
        Registry::kick_user(self, uid, kick_frame(reason))
    }
    fn is_online(&self, uid: u64) -> bool {
        Registry::is_online(self, uid)
    }
}

/// 常量时间比较,避免通过响应时间逐字节猜令牌。
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn metrics_handler(State(gw): State<Arc<Gateway>>, headers: header::HeaderMap) -> Response {
    if let Some(expect) = &gw.metrics_token {
        let ok = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|t| ct_eq(t.as_bytes(), expect.as_bytes()));
        if !ok {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        gw.metrics.render(),
    )
        .into_response()
}

struct OpenGuard(Arc<Gateway>);

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::Relaxed);
        self.0.metrics.open_sockets.dec();
    }
}

async fn ws_handler(
    State(gw): State<Arc<Gateway>>,
    peer: Option<ConnectInfo<SocketAddr>>,
    ws: WebSocketUpgrade,
) -> Response {
    if gw.shutdown.is_cancelled() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if gw.open.fetch_add(1, Ordering::Relaxed) >= gw.cfg.max_connections {
        gw.open.fetch_sub(1, Ordering::Relaxed);
        gw.metrics
            .disconnects_total
            .with_label_values(&["rejected_full"])
            .inc();
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    gw.metrics.open_sockets.inc();
    gw.metrics.connections_total.inc();
    let guard = OpenGuard(gw.clone());
    let peer = peer.map(|c| c.0);
    ws.max_message_size(gw.cfg.max_frame_bytes)
        .max_frame_size(gw.cfg.max_frame_bytes)
        // tungstenite 默认写缓冲 128 KiB(写满才 flush),10 万连接会多占 ~12 GiB;
        // 置 0 即写即 flush。读缓冲在 tungstenite 0.24 里是固定 4 KiB 的块,无需配置。
        .write_buffer_size(0)
        .on_upgrade(move |socket| async move {
            run_conn(gw, socket, peer).await;
            drop(guard);
        })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn spec(code: u16, label: &'static str) -> CloseSpec {
    CloseSpec {
        code,
        label,
        frame: None,
    }
}

/// 对端已断开/IO 错误:不再发送 Close 帧。
fn gone(label: &'static str) -> CloseSpec {
    spec(0, label)
}

async fn send_bytes(gw: &Gateway, socket: &mut WebSocket, bytes: &Bytes) -> bool {
    let len = bytes.len() as u64;
    let r = timeout(
        gw.cfg.write_timeout,
        socket.send(Message::Binary(bytes.to_vec())),
    )
    .await;
    if matches!(r, Ok(Ok(()))) {
        gw.metrics.frames_total.with_label_values(&["out"]).inc();
        gw.metrics
            .bytes_total
            .with_label_values(&["out"])
            .inc_by(len);
        true
    } else {
        false
    }
}

async fn send_frame(gw: &Gateway, socket: &mut WebSocket, f: &Frame) -> bool {
    send_bytes(gw, socket, &encode_frame(f)).await
}

fn error_frame(req_id: u64, code: ErrorCode, msg: &str) -> Frame {
    Frame {
        req_id,
        body: Some(Body::Error(ErrorResp {
            code: code as i32,
            message: msg.into(),
        })),
    }
}

fn auth_resp(req_id: u64, code: ErrorCode, msg: &str, uid: u64, sid: &str, exp: i64) -> Frame {
    Frame {
        req_id,
        body: Some(Body::AuthResp(AuthResp {
            code: code as i32,
            message: msg.into(),
            uid,
            server_time_ms: now_ms(),
            heartbeat_interval_s: 0,
            session_id: sid.into(),
            token_expire_at_ms: exp,
        })),
    }
}

struct Authed {
    req: AuthReq,
    req_id: u64,
    identity: Identity,
    platform: Platform,
}

/// 鉴权 token + 吊销检查,统一产出错误种类。
async fn check_token(gw: &Gateway, req: &AuthReq) -> Result<Identity, AuthError> {
    let id = gw.verifier.verify(&req.token, &req.device_id, now_ms())?;
    if gw.revocation.is_revoked(id.uid, id.jti.as_deref()).await {
        return Err(AuthError::Revoked);
    }
    Ok(id)
}

fn auth_failure_spec(e: AuthError) -> (ErrorCode, CloseSpec) {
    match e {
        AuthError::Expired => (ErrorCode::TokenExpired, spec(4004, "token_expired")),
        _ => (ErrorCode::AuthFailed, spec(4002, "auth_failed")),
    }
}

/// 鉴权阶段:5 秒内必须收到合法 AuthReq。
async fn authenticate(gw: &Gateway, socket: &mut WebSocket) -> Result<Authed, CloseSpec> {
    let deadline = Instant::now() + gw.cfg.auth_timeout;
    loop {
        let msg = tokio::select! {
            _ = gw.shutdown.cancelled() => return Err(spec(1001, "shutdown")),
            _ = sleep_until(deadline) => return Err(spec(4001, "auth_timeout")),
            m = socket.recv() => m,
        };
        let bin = match msg {
            None | Some(Err(_)) => return Err(gone("io_error")),
            Some(Ok(Message::Close(_))) => return Err(gone("client_close")),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Text(_))) => return Err(spec(4002, "pre_auth_frame")),
            Some(Ok(Message::Binary(b))) => b,
        };
        gw.metrics.frames_total.with_label_values(&["in"]).inc();
        gw.metrics
            .bytes_total
            .with_label_values(&["in"])
            .inc_by(bin.len() as u64);
        let Ok(frame) = Frame::decode(bin.as_slice()) else {
            return Err(spec(4002, "pre_auth_frame"));
        };
        match frame.body {
            Some(Body::Ping(p)) => {
                // 协议允许鉴权前发 Ping;不延长鉴权期限。
                let pong = Frame {
                    req_id: frame.req_id,
                    body: Some(Body::Pong(Pong {
                        client_time_ms: p.client_time_ms,
                        server_time_ms: now_ms(),
                    })),
                };
                if !send_frame(gw, socket, &pong).await {
                    return Err(gone("io_error"));
                }
            }
            Some(Body::AuthReq(req)) => {
                let Some(platform) = Platform::parse(&req.platform) else {
                    gw.metrics
                        .auth_failures_total
                        .with_label_values(&["bad_platform"])
                        .inc();
                    let f = auth_resp(
                        frame.req_id,
                        ErrorCode::InvalidArgument,
                        "unknown platform",
                        0,
                        "",
                        0,
                    );
                    let _ = send_frame(gw, socket, &f).await;
                    return Err(spec(4002, "auth_failed"));
                };
                return match check_token(gw, &req).await {
                    Ok(identity) => Ok(Authed {
                        req,
                        req_id: frame.req_id,
                        identity,
                        platform,
                    }),
                    Err(e) => {
                        gw.metrics
                            .auth_failures_total
                            .with_label_values(&[e.label()])
                            .inc();
                        tracing::info!(reason = e.label(), "auth failed");
                        let (code, close) = auth_failure_spec(e);
                        let f = auth_resp(frame.req_id, code, e.label(), 0, "", 0);
                        let _ = send_frame(gw, socket, &f).await;
                        Err(close)
                    }
                };
            }
            _ => return Err(spec(4002, "pre_auth_frame")),
        }
    }
}

/// 简单令牌桶,按连接计。
struct Bucket {
    tokens: f64,
    cap: f64,
    rate: f64,
    last: Instant,
    violations: u32,
}

impl Bucket {
    fn new(rate: u32) -> Self {
        let cap = f64::from(rate.max(1));
        Self {
            tokens: cap,
            cap,
            rate: cap,
            last: Instant::now(),
            violations: 0,
        }
    }
    fn allow(&mut self) -> bool {
        let now = Instant::now();
        self.tokens =
            (self.tokens + now.duration_since(self.last).as_secs_f64() * self.rate).min(self.cap);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            self.violations += 1;
            false
        }
    }
}

async fn run_conn(gw: Arc<Gateway>, mut socket: WebSocket, peer: Option<SocketAddr>) {
    let conn_id = gw.next_conn_id.fetch_add(1, Ordering::Relaxed);
    let (sender, mut rx, ctl) = ConnSender::new(conn_id, gw.cfg.queue_capacity, gw.metrics.clone());

    let mut registered: Option<ConnInfo> = None;
    let close = match authenticate(&gw, &mut socket).await {
        Err(c) => c,
        Ok(a) => {
            serve_authed(
                &gw,
                &mut socket,
                &mut rx,
                &ctl,
                sender,
                peer,
                a,
                &mut registered,
            )
            .await
        }
    };

    // 先注销再通知 core,保证 on_disconnect 时注册表已干净。
    if let Some(info) = &registered {
        gw.registry
            .unregister(info.uid, info.platform, info.conn_id);
    }
    if let Some(f) = &close.frame {
        let _ = send_bytes(&gw, &mut socket, f).await;
    }
    if close.code != 0 {
        let _ = timeout(
            Duration::from_secs(2),
            socket.send(Message::Close(Some(CloseFrame {
                code: close.code,
                reason: "".into(),
            }))),
        )
        .await;
    }
    gw.metrics
        .disconnects_total
        .with_label_values(&[close.label])
        .inc();
    if let Some(info) = &registered {
        tracing::info!(
            conn_id,
            uid = info.uid,
            platform = info.platform.as_str(),
            reason = close.label,
            "disconnected"
        );
        gw.dispatcher.on_disconnect(info).await;
    } else {
        tracing::debug!(conn_id, reason = close.label, "closed before auth");
    }
}

fn instant_after_ms(delta_ms: i64) -> Instant {
    Instant::now() + Duration::from_millis(delta_ms.max(0) as u64)
}

#[allow(clippy::too_many_arguments)]
async fn serve_authed(
    gw: &Arc<Gateway>,
    socket: &mut WebSocket,
    rx: &mut tokio::sync::mpsc::Receiver<Bytes>,
    ctl: &Arc<super::registry::ConnCtl>,
    sender: ConnSender,
    peer: Option<SocketAddr>,
    a: Authed,
    registered: &mut Option<ConnInfo>,
) -> CloseSpec {
    let Authed {
        req,
        req_id,
        identity,
        platform,
    } = a;
    let uid = identity.uid;
    let conn_id = sender.conn_id;
    let session_id = format!("{uid:x}-{conn_id:x}-{:x}", now_ms());

    // 先回 AuthResp,再注册:注册后 core 才可能向本连接下发,保证 AuthResp 总是第一帧。
    let mut ok = auth_resp(
        req_id,
        ErrorCode::Ok,
        "",
        uid,
        &session_id,
        identity.expire_at_ms,
    );
    if let Some(Body::AuthResp(r)) = ok.body.as_mut() {
        r.heartbeat_interval_s = gw.cfg.heartbeat_interval_s;
    }
    if !send_frame(gw, socket, &ok).await {
        return gone("io_error");
    }
    let replaced = gw.registry.register(
        uid,
        platform,
        sender.clone(),
        kick_frame("logged in on another device"),
    );
    let info = ConnInfo {
        conn_id,
        uid,
        platform,
        device_id: req.device_id.clone(),
        session_id,
        peer,
        sender,
    };
    tracing::info!(conn_id, uid, platform = platform.as_str(), replaced = ?replaced, "authenticated");
    *registered = Some(info.clone());
    gw.dispatcher.on_connect(&info, &req).await;

    let idle = gw.cfg.idle_timeout;
    let mut last_rx = Instant::now();
    let mut token_deadline = instant_after_ms(identity.expire_at_ms - now_ms());
    let mut bucket = Bucket::new(gw.cfg.rate_per_sec);
    let mut close_at: Option<Instant> = None;
    // 用连接 id 派生确定性抖动,不引入 rand 依赖。
    let jitter_ms = {
        let spread = gw.cfg.shutdown_spread.as_millis() as u64;
        if spread == 0 {
            0
        } else {
            conn_id.wrapping_mul(0x9E37_79B9_7F4A_7C15) % spread
        }
    };
    let far = Instant::now() + Duration::from_secs(86_400 * 365);

    loop {
        tokio::select! {
            biased;
            _ = ctl.cancel.cancelled() => {
                return ctl.take_spec().unwrap_or_else(|| spec(1001, "closed"));
            }
            _ = gw.shutdown.cancelled(), if close_at.is_none() => {
                close_at = Some(Instant::now() + Duration::from_millis(jitter_ms));
            }
            _ = sleep_until(close_at.unwrap_or(far)), if close_at.is_some() => {
                return spec(1001, "shutdown");
            }
            _ = sleep_until(last_rx + idle) => {
                return spec(4000, "idle_timeout");
            }
            _ = sleep_until(token_deadline) => {
                let f = error_frame(0, ErrorCode::TokenExpired, "token expired");
                let _ = send_frame(gw, socket, &f).await;
                return spec(4004, "token_expired");
            }
            m = socket.recv() => {
                let bin = match m {
                    None | Some(Err(_)) => return gone("io_error"),
                    Some(Ok(Message::Close(_))) => return gone("client_close"),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => { last_rx = Instant::now(); continue; }
                    Some(Ok(Message::Text(_))) => { last_rx = Instant::now(); continue; }
                    Some(Ok(Message::Binary(b))) => b,
                };
                last_rx = Instant::now();
                gw.metrics.frames_total.with_label_values(&["in"]).inc();
                gw.metrics.bytes_total.with_label_values(&["in"]).inc_by(bin.len() as u64);
                let frame = match Frame::decode(bin.as_slice()) {
                    Ok(f) => f,
                    Err(_) => {
                        let f = error_frame(0, ErrorCode::InvalidArgument, "bad frame");
                        if !send_frame(gw, socket, &f).await { return gone("io_error"); }
                        continue;
                    }
                };
                match frame.body {
                    // 未知 oneof 分支:协议要求忽略并记日志。
                    None => tracing::debug!(conn_id, uid, "frame with unknown body ignored"),
                    Some(Body::Ping(p)) => {
                        // Ping 同样计入限流桶:否则单连接可无限制地让服务端回 Pong 与写 socket。
                        if !bucket.allow() {
                            gw.metrics.rate_limited_total.inc();
                            if bucket.violations > gw.cfg.rate_violation_limit {
                                return spec(4008, "rate_limited");
                            }
                            continue;
                        }
                        let pong = Frame { req_id: frame.req_id, body: Some(Body::Pong(Pong {
                            client_time_ms: p.client_time_ms, server_time_ms: now_ms() })) };
                        if !send_frame(gw, socket, &pong).await { return gone("io_error"); }
                    }
                    Some(Body::AuthReq(re)) => {
                        // 同连接续期:uid 与 device_id 必须不变,不重置会话。
                        let res = if re.device_id != info.device_id { Err(AuthError::DeviceMismatch) }
                            else { check_token(gw, &re).await };
                        match res {
                            Ok(id) if id.uid == uid => {
                                token_deadline = instant_after_ms(id.expire_at_ms - now_ms());
                                let mut f = auth_resp(frame.req_id, ErrorCode::Ok, "", uid, &info.session_id, id.expire_at_ms);
                                if let Some(Body::AuthResp(r)) = f.body.as_mut() {
                                    r.heartbeat_interval_s = gw.cfg.heartbeat_interval_s;
                                }
                                if !send_frame(gw, socket, &f).await { return gone("io_error"); }
                            }
                            other => {
                                let e = other.err().unwrap_or(AuthError::Invalid);
                                gw.metrics.auth_failures_total.with_label_values(&[e.label()]).inc();
                                let (code, close) = auth_failure_spec(e);
                                let f = auth_resp(frame.req_id, code, e.label(), 0, "", 0);
                                let _ = send_frame(gw, socket, &f).await;
                                return close;
                            }
                        }
                    }
                    Some(body) => {
                        if !bucket.allow() {
                            gw.metrics.rate_limited_total.inc();
                            if bucket.violations > gw.cfg.rate_violation_limit {
                                let f = error_frame(frame.req_id, ErrorCode::RateLimited, "rate limited");
                                let _ = send_frame(gw, socket, &f).await;
                                return spec(4008, "rate_limited");
                            }
                            let f = error_frame(frame.req_id, ErrorCode::RateLimited, "rate limited");
                            if !send_frame(gw, socket, &f).await { return gone("io_error"); }
                            continue;
                        }
                        gw.dispatcher.on_frame(&info, Frame { req_id: frame.req_id, body: Some(body) }).await;
                    }
                }
            }
            out = rx.recv() => {
                match out {
                    Some(bytes) => if !send_bytes(gw, socket, &bytes).await { return gone("write_error"); },
                    None => return spec(1001, "closed"),
                }
            }
        }
    }
}
