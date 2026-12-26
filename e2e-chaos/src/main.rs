//! 故障与恢复验证(混沌测试)。对 docker compose 起的真实 im-server + pay-service + PostgreSQL/Redis/NATS
//! 注入故障(重启、kill -9、停 NATS/PG/Redis、清空 Redis、SIGTERM),校验数据不丢、资金守恒、事件恰好一次。
//! 用法见 e2e-chaos/README.md,一键运行 e2e-chaos/run.sh。场景编号:
//!   1 重启后数据保留  2 NATS 宕机恢复  3 Redis 丢失  4 PG 短暂不可用  5 创建红包中途 kill -9
//!   6 JWT ES256/RS256 公钥模式  7 优雅关闭(SIGTERM)

use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use im_server::proto::frame::Body;
use im_server::proto::msg_content::Content;
use im_server::proto::pay_event_content::Event as PayEv;
use im_server::proto::red_packet_content::Kind;
use im_server::proto::{
    sync_req::ConvCursor, AuthReq, ChatType, ErrorCode, Frame, MsgContent, MsgType, RedPacketContent,
    SendMsgReq, SyncReq, TextContent,
};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use prost::Message as _;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type R<T> = Result<T, String>;

fn env(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}
fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}
fn now_ns() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
}

// ───────────────────────────── 令牌 ─────────────────────────────

#[derive(Clone)]
enum Signer {
    Hs(String),
    Pem { alg: Algorithm, private_pem: Vec<u8> },
}

#[derive(Clone)]
struct Claims {
    exp: i64,
    aud: String,
    sub: String,
}

fn sign(signer: &Signer, cl: &Claims) -> String {
    let body = json!({"sub": cl.sub, "did": format!("d{}", cl.sub), "exp": cl.exp, "aud": cl.aud, "jti": format!("j{}-{}", cl.sub, now_ns())});
    match signer {
        Signer::Hs(s) => encode(&Header::new(Algorithm::HS256), &body, &EncodingKey::from_secret(s.as_bytes())),
        Signer::Pem { alg, private_pem } => {
            let key = if *alg == Algorithm::RS256 {
                EncodingKey::from_rsa_pem(private_pem)
            } else {
                EncodingKey::from_ec_pem(private_pem)
            }
            .expect("private key pem");
            encode(&Header::new(*alg), &body, &key)
        }
    }
    .unwrap()
}

// ───────────────────────────── 上下文 ─────────────────────────────

struct Row {
    scn: String,
    name: String,
    ok: bool,
    detail: String,
}

#[derive(Clone)]
struct Ctx {
    im_http: String,
    im_ws: String,
    pay: String,
    pay_key: String,
    dc: Vec<String>,
    project: String,
    pg_user: String,
    pg_db: String,
    dir: String,
    secret: String,
    signer: Signer,
    http: reqwest::Client,
    ctr: Arc<AtomicU64>,
    rows: Arc<Mutex<Vec<Row>>>,
    scn: Arc<Mutex<String>>,
}

impl Ctx {
    fn token(&self, uid: u64, aud: &str) -> String {
        sign(&self.signer, &Claims { exp: now_s() as i64 + 600, aud: aud.into(), sub: uid.to_string() })
    }
    fn uid(&self) -> u64 {
        let base = 10_000_000 + (now_ns() / 1000 % 100_000) as u64 * 1000;
        base + self.ctr.fetch_add(1, Ordering::SeqCst)
    }
    fn check(&self, name: &str, ok: bool, detail: impl std::fmt::Debug) {
        let scn = self.scn.lock().unwrap().clone();
        let d = format!("{detail:?}");
        println!("{}  [{scn}] {name}{}", if ok { "PASS" } else { "FAIL" }, if ok { String::new() } else { format!(": {d}") });
        self.rows.lock().unwrap().push(Row { scn, name: name.into(), ok, detail: d });
    }
    fn info(&self, msg: impl AsRef<str>) {
        println!("INFO  [{}] {}", self.scn.lock().unwrap(), msg.as_ref());
    }

    // ── docker ──
    fn run(&self, prog: &str, args: &[&str]) -> (bool, String) {
        let out = Command::new(prog).args(args).output().unwrap_or_else(|e| panic!("run {prog}: {e}"));
        let mut s = String::from_utf8_lossy(&out.stdout).to_string();
        s.push_str(&String::from_utf8_lossy(&out.stderr));
        (out.status.success(), s.trim().to_string())
    }
    /// compose 子命令,extra_files 为额外 -f 覆盖文件,envs 为额外环境变量。
    fn compose(&self, extra_files: &[&str], envs: &[(&str, &str)], args: &[&str]) -> (bool, String) {
        let mut v: Vec<String> = self.dc.clone();
        for f in extra_files {
            v.push("-f".into());
            v.push(format!("{}/{f}", self.dir));
        }
        v.extend(args.iter().map(|s| s.to_string()));
        let mut cmd = Command::new(&v[0]);
        cmd.args(&v[1..]);
        for (k, val) in envs {
            cmd.env(k, val);
        }
        let out = cmd.output().expect("compose");
        let mut s = String::from_utf8_lossy(&out.stdout).to_string();
        s.push_str(&String::from_utf8_lossy(&out.stderr));
        (out.status.success(), s.trim().to_string())
    }
    /// compose start,遇到宿主机端口转发尚未释放("address already in use")时重试。
    fn start(&self, svc: &str) -> (bool, String) {
        let mut last = (false, String::new());
        for _ in 0..8 {
            last = self.compose(&[], &[], &["start", svc]);
            if last.0 {
                return last;
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        last
    }
    fn container(&self, svc: &str) -> String {
        format!("{}-{svc}-1", self.project)
    }
    fn sql(&self, q: &str) -> String {
        let c = self.container("postgres");
        let (_, o) = self.run("docker", &["exec", &c, "psql", "-U", &self.pg_user, "-d", &self.pg_db, "-At", "-c", q]);
        o
    }
    fn sql_i64(&self, q: &str) -> i64 {
        self.sql(q).lines().last().unwrap_or("").trim().parse().unwrap_or(-1)
    }
    fn logs(&self, svc: &str) -> String {
        self.run("docker", &["logs", &self.container(svc)]).1
    }

    // ── 就绪 ──
    async fn ready_once(&self) -> bool {
        let a = self.http.get(format!("{}/health", self.im_http)).send().await;
        let b = self.http.get(format!("{}/actuator/health", self.pay)).send().await;
        matches!((a, b), (Ok(a), Ok(b)) if a.status().is_success() && b.status().is_success())
    }
    async fn wait_ready(&self, within: Duration) -> Option<Duration> {
        let t = Instant::now();
        while t.elapsed() < within {
            if self.ready_once().await {
                return Some(t.elapsed());
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        None
    }
    /// 容器没在运行就 up -d(restart: unless-stopped 对 kill 通常会自动拉起,这里兜底)。
    fn ensure_running(&self, svc: &str) {
        let (_, st) = self.run("docker", &["inspect", "-f", "{{.State.Running}}", &self.container(svc)]);
        if st != "true" {
            self.compose(&[], &[], &["up", "-d", "--no-deps", svc]);
        }
    }

    // ── pay-service ──
    async fn pay_k(&self, method: &str, uid: u64, path: &str, body: Option<Value>, idem: &str) -> R<(u16, Value)> {
        let url = format!("{}/api/pay/v1{path}", self.pay);
        let mut r = if method == "GET" { self.http.get(url) } else { self.http.post(url) };
        r = r.bearer_auth(self.token(uid, "payim-pay")).header("Idempotency-Key", idem);
        if let Some(b) = body {
            r = r.json(&b);
        }
        let resp = r.send().await.map_err(|e| format!("send: {e}"))?;
        let s = resp.status().as_u16();
        Ok((s, resp.json().await.unwrap_or(Value::Null)))
    }
    async fn pay(&self, method: &str, uid: u64, path: &str, body: Option<Value>) -> R<(u16, Value)> {
        self.pay_k(method, uid, path, body, &format!("c-{uid}-{}", now_ns())).await
    }
    async fn bal(&self, uid: u64) -> i64 {
        match self.pay("GET", uid, "/balance", None).await {
            Ok((200, b)) => b["balance"].as_i64().unwrap_or(-1),
            other => panic!("balance {uid}: {other:?}"),
        }
    }
    async fn recharge(&self, uid: u64, amount: i64) {
        let (s, b) = self.pay("POST", uid, "/recharges", Some(json!({"channel": "SIM", "amount": amount}))).await.unwrap();
        assert_eq!(s, 200, "recharge {b}");
    }
    async fn create_rp(&self, uid: u64, conv: &str, kind: &str, total: i64, count: i64, idem: &str) -> R<(u16, Value)> {
        self.pay_k("POST", uid, "/red-packets", Some(json!({"conversationId": conv, "kind": kind, "totalAmount": total, "count": count})), idem).await
    }
    async fn claim(&self, uid: u64, id: i64) -> R<(u16, Value)> {
        self.pay("POST", uid, &format!("/red-packets/{id}/claim"), None).await
    }
    async fn reconcile(&self) -> (bool, Value) {
        let r = self.http.post(format!("{}/internal/reconcile/run", self.pay)).header("X-Internal-Key", &self.pay_key).send().await.unwrap();
        let s = r.status().as_u16();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        (s == 200 && v["status"] == "CLEAN" && v["diffCount"] == 0, v)
    }
    /// 孤儿冻结:RP_ESCROW 账户有余额,但红包不存在/不是 OPEN/剩余金额与托管余额不一致。
    fn orphan_escrows(&self) -> String {
        self.sql("SELECT a.owner_id||':'||a.balance||':'||coalesce(r.status,'NONE')||':'||coalesce(r.remaining_amount::text,'-') \
                  FROM pay.account a LEFT JOIN pay.red_packet r ON r.id = a.owner_id \
                  WHERE a.owner_type='RP_ESCROW' AND a.balance > 0 \
                  AND (r.id IS NULL OR r.status <> 'OPEN' OR r.remaining_amount <> a.balance)")
    }
    fn escrow_balance(&self, id: i64) -> i64 {
        self.sql_i64(&format!("SELECT coalesce((SELECT balance FROM pay.account WHERE owner_type='RP_ESCROW' AND owner_id={id}),0)"))
    }

    // ── im-server HTTP ──
    async fn im_get(&self, uid: u64, path: &str) -> R<(u16, Value)> {
        let r = self.http.get(format!("{}{path}", self.im_http)).bearer_auth(self.token(uid, "payim-im")).send().await.map_err(|e| e.to_string())?;
        let s = r.status().as_u16();
        Ok((s, r.json().await.unwrap_or(Value::Null)))
    }
    async fn im_post(&self, uid: u64, path: &str, body: Value) -> R<(u16, Value)> {
        let r = self.http.post(format!("{}{path}", self.im_http)).bearer_auth(self.token(uid, "payim-im")).json(&body).send().await.map_err(|e| e.to_string())?;
        let s = r.status().as_u16();
        Ok((s, r.json().await.unwrap_or(Value::Null)))
    }
    async fn befriend(&self, a: u64, b: u64) {
        let (s, v) = self.im_post(a, "/v1/friends", json!({"uid": b})).await.unwrap();
        assert_eq!(s, 200, "friend {v}");
    }
    /// 建群,返回 (group_id, conv_id)。
    async fn group(&self, owner: u64, members: &[u64]) -> (u64, String) {
        let (s, v) = self.im_post(owner, "/v1/groups", json!({"name": format!("chaos{}", now_ns() % 100000), "member_uids": members})).await.unwrap();
        assert_eq!(s, 200, "group {v}");
        (v["group_id"].as_u64().unwrap(), v["conv_id"].as_str().unwrap().to_string())
    }
}

fn conv_of(a: u64, b: u64) -> String {
    format!("s:{}:{}", a.min(b), a.max(b))
}

// ───────────────────────────── WebSocket 客户端 ─────────────────────────────

struct Client {
    ws: Ws,
    next: u64,
    pushes: Vec<im_server::proto::Message>,
    /// 收到的关闭帧(Some(code))或连接被直接断开(None)。
    closed: Option<Option<u16>>,
}

impl Client {
    async fn connect_tok(c: &Ctx, token: String, uid: u64) -> R<(Client, i32)> {
        let (ws, _) = tokio_tungstenite::connect_async(&c.im_ws).await.map_err(|e| format!("ws connect: {e}"))?;
        let mut cl = Client { ws, next: 1, pushes: vec![], closed: None };
        cl.send(Body::AuthReq(AuthReq { token, device_id: format!("d{uid}"), platform: "web".into(), app_version: "1".into(), ..Default::default() })).await?;
        let f = cl.recv_reply().await?;
        match f.body {
            Some(Body::AuthResp(r)) => Ok((cl, r.code)),
            Some(Body::Error(e)) => Ok((cl, e.code)),
            other => Err(format!("expected AuthResp, got {other:?}")),
        }
    }
    async fn connect(c: &Ctx, uid: u64) -> R<Client> {
        let (cl, code) = Self::connect_tok(c, c.token(uid, "payim-im"), uid).await?;
        if code != ErrorCode::Ok as i32 {
            return Err(format!("auth code {code}"));
        }
        Ok(cl)
    }
    async fn send(&mut self, body: Body) -> R<u64> {
        let id = self.next;
        self.next += 1;
        let bytes = Frame { req_id: id, body: Some(body) }.encode_to_vec();
        self.ws.send(WsMsg::Binary(bytes)).await.map_err(|e| format!("ws send: {e}"))?;
        Ok(id)
    }
    async fn next_frame(&mut self, within: Duration) -> Option<Frame> {
        loop {
            let m = tokio::time::timeout(within, self.ws.next()).await.ok()?;
            match m {
                Some(Ok(WsMsg::Binary(b))) => return Some(Frame::decode(b.as_slice()).ok()?),
                Some(Ok(WsMsg::Close(cf))) => {
                    self.closed = Some(cf.map(|f| u16::from(f.code)));
                    return None;
                }
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => {
                    if self.closed.is_none() {
                        self.closed = Some(None);
                    }
                    return None;
                }
            }
        }
    }
    async fn recv_reply(&mut self) -> R<Frame> {
        loop {
            let f = self.next_frame(Duration::from_secs(10)).await.ok_or("no reply (timeout/closed)")?;
            match f.body {
                Some(Body::PushMsg(p)) => self.pushes.push(p.msg.unwrap()),
                Some(Body::Pong(_)) | Some(Body::SeqNotify(_)) => {}
                _ => return Ok(f),
            }
        }
    }
    async fn send_msg(&mut self, req: SendMsgReq) -> R<im_server::proto::SendMsgAck> {
        let id = self.send(Body::SendMsgReq(req)).await?;
        let f = self.recv_reply().await?;
        if f.req_id != id {
            return Err(format!("req_id mismatch {f:?}"));
        }
        match f.body {
            Some(Body::SendMsgAck(a)) => Ok(a),
            other => Err(format!("expected SendMsgAck, got {other:?}")),
        }
    }
    /// 拉取会话从 0 开始的全部消息。
    async fn sync_conv(&mut self, conv: &str) -> R<Vec<im_server::proto::Message>> {
        let id = self.send(Body::SyncReq(SyncReq { cursors: vec![ConvCursor { conv_id: conv.into(), local_seq: 0 }], limit_per_conv: 500 })).await?;
        let f = self.recv_reply().await?;
        if f.req_id != id {
            return Err(format!("req_id mismatch {f:?}"));
        }
        match f.body {
            Some(Body::SyncResp(r)) => Ok(r.convs.into_iter().filter(|c| c.conv_id == conv).flat_map(|c| c.msgs).collect()),
            other => Err(format!("expected SyncResp, got {other:?}")),
        }
    }
    /// 在 within 内持续收取,推送存入 pushes。
    async fn drain(&mut self, within: Duration) {
        let end = Instant::now() + within;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.next_frame(left).await {
                Some(f) => {
                    if let Some(Body::PushMsg(p)) = f.body {
                        self.pushes.push(p.msg.unwrap());
                    }
                }
                None => {
                    if self.closed.is_some() {
                        return;
                    }
                    break;
                }
            }
        }
    }
    async fn wait_push(&mut self, within: Duration, pred: impl Fn(&im_server::proto::Message) -> bool) -> Option<im_server::proto::Message> {
        if let Some(i) = self.pushes.iter().position(&pred) {
            return Some(self.pushes.remove(i));
        }
        let end = Instant::now() + within;
        loop {
            let left = end.checked_duration_since(Instant::now())?;
            let f = self.next_frame(left).await?;
            if let Some(Body::PushMsg(p)) = f.body {
                let m = p.msg.unwrap();
                if pred(&m) {
                    return Some(m);
                }
                self.pushes.push(m);
            }
        }
    }
    /// 等待服务端关闭连接,返回关闭码(没有关闭帧而是直接断开返回 Some(None);超时返回 None)。
    async fn wait_close(&mut self, within: Duration) -> Option<Option<u16>> {
        if let Some(c) = self.closed {
            return Some(c);
        }
        let end = Instant::now() + within;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if self.next_frame(left).await.is_none() {
                return self.closed;
            }
        }
        None
    }
}

fn text_msg(cid: &str, to: u64, text: &str) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: ChatType::Single as i32,
        to_uid: to,
        msg_type: MsgType::Text as i32,
        content: Some(MsgContent { content: Some(Content::Text(TextContent { text: text.into(), at_uids: vec![] })) }),
        ..Default::default()
    }
}

fn rp_msg(cid: &str, to: u64, rp: &Value, amount: i64) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: ChatType::Single as i32,
        to_uid: to,
        msg_type: MsgType::RedPacket as i32,
        content: Some(MsgContent {
            content: Some(Content::RedPacket(RedPacketContent {
                red_packet_id: rp["id"].to_string(),
                pay_order_no: rp["payOrderNo"].as_str().unwrap().into(),
                kind: Kind::Fixed as i32,
                greeting: "chaos".into(),
                total_count: 1,
                total_amount_cent: amount,
                currency: "CNY".into(),
                ..Default::default()
            })),
        }),
        ..Default::default()
    }
}

fn is_rp_event(m: &im_server::proto::Message) -> bool {
    m.msg_type == MsgType::RedPacketEvent as i32
}
fn event_of(m: &im_server::proto::Message) -> Option<(String, i32, u64, i64)> {
    match m.content.as_ref()?.content.as_ref()? {
        Content::PayEvent(p) => Some((p.biz_id.clone(), p.event, p.actor_uid, p.amount_cent)),
        _ => None,
    }
}

/// 单聊双方好友 + A 充值。
struct Pair {
    a: u64,
    b: u64,
    conv: String,
}
async fn new_pair(c: &Ctx, funds: i64) -> Pair {
    let (a, b) = (c.uid(), c.uid());
    c.befriend(a, b).await;
    if funds > 0 {
        c.recharge(a, funds).await;
    }
    Pair { a, b, conv: conv_of(a, b) }
}

/// 在 within 内重试(每 300ms)直到成功:200。返回 (结果, 尝试次数)。同一个幂等键重试。
async fn retry_pay(c: &Ctx, within: Duration, mut f: impl FnMut() -> std::pin::Pin<Box<dyn std::future::Future<Output = R<(u16, Value)>> + Send>>) -> (R<(u16, Value)>, u32) {
    let end = Instant::now() + within;
    let mut n = 0;
    loop {
        n += 1;
        let r = f().await;
        if matches!(&r, Ok((200, _))) || Instant::now() > end {
            return (r, n);
        }
        let _ = c;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

// ───────────────────────────── 场景 1:重启后数据保留 ─────────────────────────────

async fn s1(c: &Ctx) {
    let p = new_pair(c, 100_000).await;
    let (a, b) = (p.a, p.b);
    let mut ca = Client::connect(c, a).await.unwrap();
    let mut cb = Client::connect(c, b).await.unwrap();
    let t1 = ca.send_msg(text_msg("s1-t1", b, "before restart")).await.unwrap();
    let (s, rp) = c.create_rp(a, &p.conv, "FIXED", 1000, 1, "s1-rp").await.unwrap();
    assert_eq!(s, 200, "{rp}");
    let rid = rp["id"].as_i64().unwrap();
    let ack = ca.send_msg(rp_msg("s1-rpmsg", b, &rp, 1000)).await.unwrap();
    c.check("准备:文本 seq=1、红包消息 seq=2(bind 成功)", t1.code == 0 && t1.seq == 1 && ack.code == 0 && ack.seq == 2, (&t1, &ack));
    let (s, cl) = c.claim(b, rid).await.unwrap();
    c.check("准备:B 领取 1000", s == 200 && cl["amount"] == 1000, (&s, &cl));
    let ev = ca.wait_push(Duration::from_secs(20), is_rp_event).await;
    let ev_b = ca.wait_push(Duration::from_secs(20), is_rp_event).await;
    c.check("准备:A 收到 CLAIMED + FINISHED 两条事件(经 outbox+NATS)", ev.is_some() && ev_b.is_some(), ());
    let (ba, bb) = (c.bal(a).await, c.bal(b).await);
    let before: Vec<(u64, u64, String)> = cb.sync_conv(&p.conv).await.unwrap().iter().map(|m| (m.msg_id, m.seq, format!("{}", m.msg_type))).collect();
    c.check("准备:会话共 4 条消息(文本、红包、领取事件、领完事件)", before.len() == 4, &before);
    drop((ca, cb));

    // 1) im-server 优雅重启
    let t = Instant::now();
    let (ok, o) = c.compose(&[], &[], &["restart", "-t", "20", "im-server"]);
    c.check("im-server 重启命令成功", ok, &o);
    let rt = c.wait_ready(Duration::from_secs(90)).await;
    c.check("im-server 重启后恢复就绪", rt.is_some(), ());
    c.info(format!("im-server 重启到就绪 {:?}", t.elapsed()));
    let mut cb = Client::connect(c, b).await.unwrap();
    let after: Vec<(u64, u64, String)> = cb.sync_conv(&p.conv).await.unwrap().iter().map(|m| (m.msg_id, m.seq, format!("{}", m.msg_type))).collect();
    c.check("im 重启后消息不丢(msg_id/seq/类型逐条一致)", after == before, (&before, &after));
    let (s, fr) = c.im_get(b, "/v1/friends").await.unwrap();
    c.check("im 重启后好友关系保留", s == 200 && fr["friends"].as_array().map_or(false, |x| x.contains(&json!(a))), &fr);
    let mut ca = Client::connect(c, a).await.unwrap();
    let dup = ca.send_msg(rp_msg("s1-rpmsg", b, &rp, 1000)).await.unwrap();
    c.check("im 重启后重发同一 client_msg_id:命中去重,返回首次 msg_id/seq", dup.code == 0 && dup.duplicated && dup.msg_id == ack.msg_id && dup.seq == 2, &dup);
    let t2 = ca.send_msg(text_msg("s1-t2", b, "after im restart")).await.unwrap();
    c.check("im 重启后新消息 seq 接续(=5)", t2.code == 0 && t2.seq == 5, &t2);

    // 2) im-server kill -9(未经优雅关闭)
    c.run("docker", &["kill", "-s", "KILL", &c.container("im-server")]);
    c.ensure_running("im-server");
    c.check("im-server kill -9 后自动拉起并就绪", c.wait_ready(Duration::from_secs(90)).await.is_some(), ());
    let mut cb = Client::connect(c, b).await.unwrap();
    let msgs = cb.sync_conv(&p.conv).await.unwrap();
    c.check("kill -9 后已 ack 的消息仍在(5 条,seq 连续)", msgs.len() == 5 && msgs.iter().enumerate().all(|(i, m)| m.seq == i as u64 + 1), msgs.iter().map(|m| m.seq).collect::<Vec<_>>());

    // 3) pay-service 优雅重启
    let t = Instant::now();
    let (ok, o) = c.compose(&[], &[], &["restart", "-t", "30", "pay-service"]);
    c.check("pay-service 重启命令成功", ok, &o);
    c.check("pay-service 重启后恢复就绪", c.wait_ready(Duration::from_secs(120)).await.is_some(), ());
    c.info(format!("pay-service 重启到就绪 {:?}", t.elapsed()));
    let (ba2, bb2) = (c.bal(a).await, c.bal(b).await);
    c.check("pay 重启后余额不变(A/B)", ba2 == ba && bb2 == bb, (ba, ba2, bb, bb2));
    let (s, v) = c.pay("GET", b, &format!("/red-packets/{rid}"), None).await.unwrap();
    c.check("pay 重启后红包状态保留(FINISHED,剩余 0)", s == 200 && v["status"] == "FINISHED", &v);
    let (s, cs) = c.pay("GET", a, &format!("/red-packets/{rid}/claims"), None).await.unwrap();
    c.check("pay 重启后领取记录保留(B/1000)", s == 200 && cs["claims"][0]["userId"] == b && cs["claims"][0]["amount"] == 1000, &cs);
    let (s, cl) = c.claim(b, rid).await.unwrap();
    c.check("pay 重启后重复领取:幂等返回首次金额,firstTime=false", s == 200 && cl["amount"] == 1000 && cl["firstTime"] == false, &cl);
    c.check("重复领取不重复入账", c.bal(b).await == bb, ());
    let bind = |msg_id: u64| {
        let c = c.clone();
        let body = json!({"sender_uid": a, "msg_id": msg_id, "conv_id": p.conv, "msg_type": "RED_PACKET", "biz_id": rid.to_string(), "kind": "FIXED", "total_count": 1, "total_amount_cent": 1000, "currency": "CNY", "to_uid": 0, "expire_at_ms": 1900000000000i64});
        let order = rp["payOrderNo"].as_str().unwrap().to_string();
        async move {
            let r = c.http.post(format!("{}/internal/v1/orders/{order}/bind", c.pay)).header("X-Internal-Key", &c.pay_key).json(&body).send().await.unwrap();
            let s = r.status().as_u16();
            (s, r.json::<Value>().await.unwrap_or(Value::Null))
        }
    };
    let (s, v) = bind(ack.msg_id).await;
    c.check("pay 重启后绑定关系保留:同一 msg_id 再绑返回 ALREADY_BOUND", s == 200 && v["status"] == "ALREADY_BOUND", (&s, &v));
    let (s, v) = bind(ack.msg_id + 1).await;
    c.check("pay 重启后绑定仍然唯一:换一个 msg_id 绑定被拒", s != 200, (&s, &v));

    // 4) 两个服务都重启后整条链路仍通
    let (s, rp2) = c.create_rp(a, &p.conv, "FIXED", 500, 1, "s1-rp2").await.unwrap();
    assert_eq!(s, 200, "{rp2}");
    let mut ca = Client::connect(c, a).await.unwrap();
    let ack2 = ca.send_msg(rp_msg("s1-rpmsg2", b, &rp2, 500)).await.unwrap();
    let (s, cl) = c.claim(b, rp2["id"].as_i64().unwrap()).await.unwrap();
    let ev2 = ca.wait_push(Duration::from_secs(20), is_rp_event).await;
    c.check("重启后整链路:新红包 bind/领取/事件回流全部成功", ack2.code == 0 && s == 200 && cl["amount"] == 500 && ev2.is_some(), (&ack2, &cl));
    let (ok, rep) = c.reconcile().await;
    c.check("重启后对账 CLEAN", ok, &rep);
}

// ───────────────────────────── 场景 2:NATS 宕机恢复 ─────────────────────────────

async fn s2(c: &Ctx) {
    let (a, b, cc, d) = (c.uid(), c.uid(), c.uid(), c.uid());
    c.recharge(a, 100_000).await;
    let (_gid, conv) = c.group(a, &[b, cc, d]).await;
    let mut ca = Client::connect(c, a).await.unwrap();
    let mut cd = Client::connect(c, d).await.unwrap();
    let (s, rp) = c.create_rp(a, &conv, "FIXED", 3000, 3, "s2-rp").await.unwrap();
    assert_eq!(s, 200, "{rp}");
    let id = rp["id"].as_i64().unwrap();
    let pending0 = c.sql_i64("SELECT count(*) FROM pay.outbox WHERE status='PENDING'");
    let (ok, o) = c.compose(&[], &[], &["stop", "-t", "5", "nats"]);
    c.check("NATS 容器已停止", ok, &o);
    let t_down = Instant::now();
    let mut got = vec![];
    for u in [b, cc, d] {
        let (s, cl) = c.claim(u, id).await.unwrap();
        got.push((s, cl["amount"].as_i64()));
    }
    c.check("NATS 宕机期间领取照常成功(各 1000)", got.iter().all(|g| g.0 == 200 && g.1 == Some(1000)), &got);
    let bb = c.bal(b).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    ca.drain(Duration::from_secs(2)).await;
    let n_ev = ca.pushes.iter().filter(|m| is_rp_event(m)).count();
    c.check("宕机期间 IM 收不到事件(事件滞留在 outbox)", n_ev == 0, n_ev);
    let pending = c.sql_i64("SELECT count(*) FROM pay.outbox WHERE status='PENDING'");
    c.check("outbox 里有 4 条待发事件(3 次领取 + 领完)", pending - pending0 == 4, (pending0, pending));
    let attempts = c.sql_i64("SELECT coalesce(max(attempts),0) FROM pay.outbox WHERE status='PENDING'");
    c.check("中继器在重试(attempts>0,退避中)", attempts > 0, attempts);
    c.info(format!("NATS 停机 {:?};余额 B={bb}", t_down.elapsed()));

    let (ok, o) = c.start("nats");
    c.check("NATS 容器已启动", ok, &o);
    let t_up = Instant::now();
    // 恢复后等待 4 条事件(3 个 CLAIMED + 1 个 FINISHED)
    let mut evs = vec![];
    let end = Instant::now() + Duration::from_secs(90);
    while evs.len() < 4 && Instant::now() < end {
        if let Some(m) = ca.wait_push(Duration::from_secs(2), is_rp_event).await {
            evs.push(m);
        }
    }
    c.info(format!("NATS 恢复后 {:?} 收齐事件 {} 条", t_up.elapsed(), evs.len()));
    c.check("NATS 恢复后自动投递:A 收齐 4 条事件", evs.len() == 4, evs.len());
    // 再等一段时间看有没有重复
    ca.drain(Duration::from_secs(10)).await;
    let extra = ca.pushes.iter().filter(|m| is_rp_event(m)).count();
    c.check("恰好一次:额外 10 秒内没有重复事件", extra == 0, extra);
    let mut actors: Vec<u64> = evs.iter().filter_map(event_of).filter(|e| e.1 == PayEv::Claimed as i32 && e.0 == id.to_string()).map(|e| e.2).collect();
    actors.sort();
    let mut want = vec![b, cc, d];
    want.sort();
    c.check("3 个 CLAIMED 事件的领取人分别是 B/C/D,金额 1000", actors == want && evs.iter().filter_map(event_of).filter(|e| e.1 == PayEv::Claimed as i32).all(|e| e.3 == 1000), &actors);
    c.check("1 个 FINISHED 事件", evs.iter().filter_map(event_of).filter(|e| e.1 == PayEv::Finished as i32).count() == 1, ());
    // 存储层:会话里恰好 4 条事件消息,seq 连续
    let mut cd2 = Client::connect(c, d).await.unwrap();
    let all = cd2.sync_conv(&conv).await.unwrap();
    let evm: Vec<_> = all.iter().filter(|m| is_rp_event(m)).collect();
    c.check("im 存储里该会话恰好 4 条事件消息(无重复无丢失)", evm.len() == 4 && all.iter().enumerate().all(|(i, m)| m.seq == i as u64 + 1), all.iter().map(|m| (m.seq, m.msg_type)).collect::<Vec<_>>());
    let _ = cd.drain(Duration::from_millis(100)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let pending = c.sql_i64("SELECT count(*) FROM pay.outbox WHERE status='PENDING'");
    let dead = c.sql_i64("SELECT count(*) FROM pay.outbox WHERE status='DEAD'");
    c.check("outbox 全部转为 PUBLISHED(无 PENDING/DEAD)", pending == 0 && dead == 0, (pending, dead));
    c.check("资金:B 余额未受事件影响", c.bal(b).await == bb, ());
    let (ok, rep) = c.reconcile().await;
    c.check("对账 CLEAN", ok, &rep);
}

// ───────────────────────────── 场景 3:Redis 丢失 ─────────────────────────────

async fn flush_redis(c: &Ctx) {
    let (ok, o) = c.run("docker", &["exec", &c.container("redis"), "redis-cli", "FLUSHALL"]);
    assert!(ok && o.contains("OK"), "flushall {o}");
}
fn redis_keys(c: &Ctx) -> String {
    c.run("docker", &["exec", &c.container("redis"), "redis-cli", "--scan", "--pattern", "rp:*"]).1
}

async fn s3(c: &Ctx) {
    let a = c.uid();
    let users: Vec<u64> = (0..6).map(|_| c.uid()).collect();
    c.recharge(a, 100_000).await;
    let (_gid, conv) = c.group(a, &users).await;
    let a0 = c.bal(a).await;

    // 3a:领取前清空 Redis(库存键从未被读到过的最坏情况之一:创建时已加载,随后丢失)
    let (s, rp) = c.create_rp(a, &conv, "RANDOM", 3000, 3, "s3-a").await.unwrap();
    assert_eq!(s, 200, "{rp}");
    let id = rp["id"].as_i64().unwrap();
    c.check("创建后 Redis 里有库存键", redis_keys(c).contains(&format!("rp:{{{id}}}:q")), redis_keys(c));
    flush_redis(c).await;
    c.check("FLUSHALL 后库存键消失", !redis_keys(c).contains(&id.to_string()), redis_keys(c));
    let mut hs = vec![];
    for u in users.clone() {
        let c = c.clone();
        hs.push(tokio::spawn(async move { (u, c.claim(u, id).await) }));
    }
    let mut ok_amt = vec![];
    let mut empty = 0;
    for h in hs {
        let (u, r) = h.await.unwrap();
        match r {
            Ok((200, v)) => ok_amt.push((u, v["amount"].as_i64().unwrap(), v["firstTime"] == true)),
            Ok((409, _)) => empty += 1,
            other => c.info(format!("3a 意外响应 {u}: {other:?}")),
        }
    }
    let sum: i64 = ok_amt.iter().map(|x| x.1).sum();
    c.check("3a 清空 Redis 后 6 人并发抢 3 个:恰好 3 人成功、3 人被告知抢完", ok_amt.len() == 3 && empty == 3, (&ok_amt, empty));
    c.check("3a 不超发:领取总额 = 3000", sum == 3000, sum);
    c.check("3a 托管账户清零", c.escrow_balance(id) == 0, c.escrow_balance(id));
    let mut winners_after = 0i64;
    for (u, amt, _) in &ok_amt {
        let (s, v) = c.claim(*u, id).await.unwrap();
        if s == 200 && v["amount"] == *amt && v["firstTime"] == false {
            winners_after += 1;
        }
    }
    c.check("3a 赢家再次领取:幂等返回原金额、不重复入账", winners_after == 3, winners_after);
    c.check("3a 发送人余额 = 初始 - 3000", c.bal(a).await == a0 - 3000, ());

    // 3b:领取到一半清空 Redis(已领记录丢失,份额队列丢失)
    let (s, rp) = c.create_rp(a, &conv, "FIXED", 4000, 4, "s3-b").await.unwrap();
    assert_eq!(s, 200, "{rp}");
    let id = rp["id"].as_i64().unwrap();
    let (u1, u2) = (users[0], users[1]);
    let r1 = c.claim(u1, id).await.unwrap().1["amount"].as_i64().unwrap();
    let r2 = c.claim(u2, id).await.unwrap().1["amount"].as_i64().unwrap();
    flush_redis(c).await;
    let mut hs = vec![];
    for u in users.clone() {
        let c = c.clone();
        hs.push(tokio::spawn(async move { (u, c.claim(u, id).await) }));
    }
    let (mut new_ok, mut dup_ok, mut empty) = (vec![], 0, 0);
    for h in hs {
        let (u, r) = h.await.unwrap();
        match r {
            Ok((200, v)) if v["firstTime"] == true => new_ok.push((u, v["amount"].as_i64().unwrap())),
            Ok((200, v)) if (u == u1 && v["amount"] == r1) || (u == u2 && v["amount"] == r2) => dup_ok += 1,
            Ok((409, _)) => empty += 1,
            other => c.info(format!("3b 意外响应 {u}: {other:?}")),
        }
    }
    c.check("3b 领一半后清空 Redis:已领的 2 人重复领取返回原金额(firstTime=false)", dup_ok == 2, dup_ok);
    c.check("3b 其余 4 人抢剩下 2 份:恰好 2 人成功、2 人抢完", new_ok.len() == 2 && empty == 2, (&new_ok, empty));
    let total: i64 = r1 + r2 + new_ok.iter().map(|x| x.1).sum::<i64>();
    c.check("3b 不超发:合计 4000", total == 4000, total);
    let (cnt, amt) = (c.sql_i64(&format!("SELECT count(*) FROM pay.red_packet_slot WHERE red_packet_id={id} AND claimer_id IS NOT NULL")), c.sql_i64(&format!("SELECT coalesce(sum(amount),0) FROM pay.red_packet_slot WHERE red_packet_id={id} AND claimer_id IS NOT NULL")));
    c.check("3b 数据库槽位:4 个已领、总额 4000", cnt == 4 && amt == 4000, (cnt, amt));
    c.check("3b 托管账户清零", c.escrow_balance(id) == 0, ());

    // 3c:Redis 容器整体停止期间
    let (s, rp) = c.create_rp(a, &conv, "FIXED", 1000, 1, "s3-c").await.unwrap();
    assert_eq!(s, 200, "{rp}");
    let id = rp["id"].as_i64().unwrap();
    let u = users[2];
    let ub = c.bal(u).await;
    c.compose(&[], &[], &["stop", "-t", "3", "redis"]);
    let r = c.claim(u, id).await;
    c.check("3c Redis 停机时领取失败(不放行、不给钱)", !matches!(&r, Ok((200, _))), &r);
    c.check("3c 失败的领取没有入账", c.bal(u).await == ub, ());
    c.start("redis");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (r, n) = retry_pay(c, Duration::from_secs(30), || { let c = c.clone(); Box::pin(async move { c.claim(u, id).await }) }).await;
    c.check("3c Redis 恢复后领取成功(1000)", matches!(&r, Ok((200, v)) if v["amount"] == 1000), (&r, n));
    c.check("3c 余额 +1000,且无超发", c.bal(u).await == ub + 1000 && c.escrow_balance(id) == 0, ());

    let o = c.orphan_escrows();
    c.check("无孤儿冻结", o.is_empty(), &o);
    let (ok, rep) = c.reconcile().await;
    c.check("对账 CLEAN", ok, &rep);
}

// ───────────────────────────── 场景 4:PG 短暂不可用 ─────────────────────────────

async fn s4(c: &Ctx) {
    let p = new_pair(c, 100_000).await;
    let (a, b) = (p.a, p.b);
    let (a0, b0) = (c.bal(a).await, c.bal(b).await);
    let mut ca = Client::connect(c, a).await.unwrap();
    let total_before = c.sql_i64("SELECT coalesce(sum(balance),0) FROM pay.account WHERE owner_type IN ('USER','RP_ESCROW','TRF_ESCROW','FEE')");

    // 后台:20 笔充值(每笔 100)+ 5 个红包(每个 200),每个请求用固定幂等键,失败就重试同一个键
    let worker = {
        let c = c.clone();
        let conv = p.conv.clone();
        tokio::spawn(async move {
            let mut retries = 0u32;
            let mut max_lat = Duration::ZERO;
            let mut rp_ids = vec![];
            for i in 0..25 {
                let t = Instant::now();
                let (r, n) = if i < 20 {
                    let key = format!("s4-r{i}");
                    retry_pay(&c, Duration::from_secs(120), || { let c = c.clone(); let key = key.clone(); Box::pin(async move { c.pay_k("POST", a, "/recharges", Some(json!({"channel": "SIM", "amount": 100})), &key).await }) }).await
                } else {
                    let key = format!("s4-rp{i}");
                    retry_pay(&c, Duration::from_secs(120), || { let c = c.clone(); let key = key.clone(); let conv = conv.clone(); Box::pin(async move { c.create_rp(a, &conv, "FIXED", 200, 1, &key).await }) }).await
                };
                max_lat = max_lat.max(t.elapsed());
                retries += n - 1;
                match r {
                    Ok((200, v)) => {
                        if i >= 20 {
                            rp_ids.push(v["id"].as_i64().unwrap());
                        }
                    }
                    other => return (retries, max_lat, rp_ids, Some(format!("请求 {i} 最终失败: {other:?}"))),
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            (retries, max_lat, rp_ids, None)
        })
    };
    tokio::time::sleep(Duration::from_millis(1800)).await;
    let (ok, o) = c.compose(&[], &[], &["stop", "-t", "2", "postgres"]);
    c.check("PostgreSQL 容器已停止", ok, &o);
    let t_down = Instant::now();
    // 宕机期间探测
    tokio::time::sleep(Duration::from_secs(2)).await;
    let t = Instant::now();
    let r = c.pay("GET", a, "/balance", None).await;
    c.check("PG 宕机期间 pay 查询快速失败(<15s)而不是返回假数据或挂死", !matches!(&r, Ok((200, _))) && t.elapsed() < Duration::from_secs(15), (&r, t.elapsed()));
    let r = c.pay_k("POST", a, "/recharges", Some(json!({"channel": "SIM", "amount": 777})), "s4-during").await;
    c.check("PG 宕机期间写请求失败(没有假成功)", !matches!(&r, Ok((200, _))), &r);
    let ack = ca.send_msg(text_msg("s4-im", b, "during outage")).await;
    c.check("PG 宕机期间 IM 发消息不会返回成功 ack", !matches!(&ack, Ok(a) if a.code == 0), &ack);
    tokio::time::sleep(Duration::from_secs(3)).await;
    c.info(format!("PG 已停机 {:?}", t_down.elapsed()));
    let (ok, o) = c.start("postgres");
    c.check("PostgreSQL 容器已启动", ok, &o);
    let t_up = Instant::now();
    let rec = c.wait_ready(Duration::from_secs(120)).await;
    c.check("PG 恢复后两个服务健康检查自动恢复(无需重启服务)", rec.is_some(), ());
    c.info(format!("PG 启动后 {:?} 两个服务恢复就绪", t_up.elapsed()));
    let (retries, max_lat, rp_ids, err) = worker.await.unwrap();
    c.info(format!("后台 25 个幂等请求共重试 {retries} 次,最长 {max_lat:?}"));
    c.check("宕机跨越期间的所有幂等请求在恢复后最终成功", err.is_none(), &err);
    c.check("红包 5 个(同一幂等键重试没有多建)", rp_ids.len() == 5 && { let mut x = rp_ids.clone(); x.sort(); x.dedup(); x.len() == 5 }, &rp_ids);
    let n_rp = c.sql_i64(&format!("SELECT count(*) FROM pay.red_packet WHERE sender_id={a}"));
    c.check("数据库里该用户红包数 = 5", n_rp == 5, n_rp);
    let a1 = c.bal(a).await;
    // 宕机期间那笔 777:客户端拿到失败,结果未知。下面用同一个幂等键重试,最终必须恰好生效一次。
    let (s, _) = c.pay_k("POST", a, "/recharges", Some(json!({"channel": "SIM", "amount": 777})), "s4-during").await.unwrap();
    let a1b = c.bal(a).await;
    c.check("宕机期间失败的 777 充值:用同一幂等键重试,最终恰好生效一次", s == 200 && (a1b == a1 || a1b == a1 + 777), (a1, a1b));
    let (s, _) = c.pay_k("POST", a, "/recharges", Some(json!({"channel": "SIM", "amount": 777})), "s4-during").await.unwrap();
    let applied = c.sql_i64(&format!("SELECT count(*) FROM pay.channel_order WHERE idem_key LIKE 'u{a}:%s4-during'"));
    c.check("再重试一次:余额不变,channel_order 只有 1 条", s == 200 && c.bal(a).await == a1b && applied == 1, (a1b, applied, c.sql(&format!("SELECT id||'|'||idem_key||'|'||amount||'|'||status FROM pay.channel_order WHERE idem_key LIKE 'u{a}:%s4-during'"))));
    let a1 = a1b;
    c.check("不重复扣款/入账:A 余额 = 初始 + 20×100 - 5×200 + 777(恰好一次)", a1 == a0 + 2000 - 1000 + 777, (a0, a1));
    let esc: i64 = rp_ids.iter().map(|i| c.escrow_balance(*i)).sum();
    c.check("5 个红包托管余额合计 1000", esc == 1000, esc);
    let (s, v) = c.pay_k("POST", a, "/recharges", Some(json!({"channel": "SIM", "amount": 100})), "s4-r0").await.unwrap();
    c.check("事后用同一幂等键重放:返回原结果、余额不变", s == 200 && c.bal(a).await == a1, (&s, &v));
    let (s, _) = c.pay_k("POST", a, "/recharges", Some(json!({"channel": "SIM", "amount": 999})), "s4-r0").await.unwrap();
    c.check("同幂等键不同金额被拒(409),不被当作新请求", s == 409, s);
    let total_after = c.sql_i64("SELECT coalesce(sum(balance),0) FROM pay.account WHERE owner_type IN ('USER','RP_ESCROW','TRF_ESCROW','FEE')");
    c.check("资金守恒:全库(用户+托管+手续费)总额只增加了 20 笔充值 + 777 = 2777", total_after - total_before == 2777, (total_before, total_after));
    // IM 恢复
    let mut ca = Client::connect(c, a).await.unwrap();
    let ack = ca.send_msg(text_msg("s4-im", b, "during outage")).await.unwrap();
    c.check("PG 恢复后 IM 重发同一 client_msg_id 成功", ack.code == 0, &ack);
    let msgs = ca.sync_conv(&p.conv).await.unwrap();
    c.check("IM 里该消息恰好一条", msgs.iter().filter(|m| m.client_msg_id == "s4-im").count() == 1, msgs.len());
    let o = c.orphan_escrows();
    c.check("无孤儿冻结", o.is_empty(), &o);
    let (ok, rep) = c.reconcile().await;
    c.check("对账 CLEAN", ok, &rep);
    let _ = (b0,);
}

// ───────────────────────────── 场景 5:创建红包中途 kill -9 ─────────────────────────────

async fn s5(c: &Ctx) {
    let p = new_pair(c, 5_000_000).await;
    let (a, b) = (p.a, p.b);
    let (a0, b0) = (c.bal(a).await, c.bal(b).await);
    let rounds = 3;
    let per = 50;
    let mut all_keys: Vec<String> = vec![];
    let mut interrupted_total = 0;
    for round in 0..rounds {
        let keys: Vec<String> = (0..per).map(|i| format!("s5-{round}-{i}")).collect();
        let mut hs = vec![];
        for k in keys.clone() {
            let c = c.clone();
            let conv = p.conv.clone();
            hs.push(tokio::spawn(async move { c.create_rp(a, &conv, "FIXED", 100, 1, &k).await }));
        }
        tokio::time::sleep(Duration::from_millis(40 + 50 * round)).await;
        c.run("docker", &["kill", "-s", "KILL", &c.container("pay-service")]);
        let mut done = 0;
        for h in hs {
            if matches!(h.await.unwrap(), Ok((200, _))) {
                done += 1;
            }
        }
        interrupted_total += per - done;
        c.info(format!("第 {} 轮:kill -9 前已响应 {done}/{per},被打断 {}", round + 1, per - done));
        c.ensure_running("pay-service");
        let rdy = c.wait_ready(Duration::from_secs(120)).await;
        c.check(&format!("第 {} 轮:kill -9 后 pay-service 自动拉起并就绪", round + 1), rdy.is_some(), ());
        all_keys.extend(keys);
    }
    c.check("至少有请求被 kill 打断(注入确实发生在处理过程中)", interrupted_total > 0, interrupted_total);

    // 用同一批幂等键全部重放
    let mut ids = vec![];
    let mut bad = vec![];
    for k in &all_keys {
        let (r, _) = retry_pay(c, Duration::from_secs(30), || { let c = c.clone(); let k = k.clone(); let conv = p.conv.clone(); Box::pin(async move { c.create_rp(a, &conv, "FIXED", 100, 1, &k).await }) }).await;
        match r {
            Ok((200, v)) => ids.push(v["id"].as_i64().unwrap()),
            other => bad.push((k.clone(), format!("{other:?}"))),
        }
    }
    let mut u = ids.clone();
    u.sort();
    u.dedup();
    let n = all_keys.len() as i64;
    c.check("同一批幂等键重放全部成功,且每个键对应唯一红包", bad.is_empty() && u.len() as i64 == n, (&bad, u.len()));
    let db_n = c.sql_i64(&format!("SELECT count(*) FROM pay.red_packet WHERE sender_id={a}"));
    c.check("数据库红包数 = 键数(没有多建、没有漏建)", db_n == n, (db_n, n));
    let stuck = c.sql_i64(&format!("SELECT count(*) FROM pay.red_packet WHERE sender_id={a} AND status <> 'OPEN'"));
    c.check("没有停在 CREATED 等中间态的红包", stuck == 0, stuck);
    let slots = c.sql_i64(&format!("SELECT count(*) FROM pay.red_packet_slot s JOIN pay.red_packet r ON r.id=s.red_packet_id WHERE r.sender_id={a}"));
    c.check("槽位数 = 红包数(没有半截红包)", slots == n, slots);
    let a1 = c.bal(a).await;
    c.check("资金守恒:A 余额 = 初始 - 红包数×100(每个键恰好扣一次)", a0 - a1 == n * 100, (a0, a1, n));
    let esc: i64 = c.sql_i64(&format!("SELECT coalesce(sum(a.balance),0) FROM pay.account a JOIN pay.red_packet r ON r.id=a.owner_id WHERE a.owner_type='RP_ESCROW' AND r.sender_id={a}"));
    c.check("托管余额合计 = 红包数×100", esc == n * 100, esc);
    let o = c.orphan_escrows();
    c.check("没有孤儿冻结(托管余额 ≠ 红包剩余 / 红包不存在)", o.is_empty(), &o);
    let orphan_journal = c.sql_i64("SELECT count(*) FROM pay.journal j WHERE j.biz_type='RP_CREATE' AND NOT EXISTS (SELECT 1 FROM pay.red_packet r WHERE r.id=j.biz_id)");
    c.check("没有无红包对应的 RP_CREATE 凭证", orphan_journal == 0, orphan_journal);
    // 领取:其中因 kill 丢失 Redis 库存加载的红包应能从数据库重建
    let t = Instant::now();
    let mut ok = 0;
    for id in &u {
        if let Ok((200, v)) = c.claim(b, *id).await {
            if v["amount"] == 100 && v["firstTime"] == true {
                ok += 1;
            }
        }
    }
    c.info(format!("{} 个红包逐个领取耗时 {:?}", u.len(), t.elapsed()));
    c.check("全部红包都能被领取(含创建中途被打断、Redis 库存未加载的)", ok == n, (ok, n));
    c.check("B 余额 = 初始 + 红包数×100", c.bal(b).await == b0 + n * 100, ());
    let o = c.orphan_escrows();
    c.check("全部领完后托管清零、无孤儿", o.is_empty() && c.escrow_balance(*u.first().unwrap()) == 0, &o);
    let (okr, rep) = c.reconcile().await;
    c.check("对账 CLEAN", okr, &rep);
    // 事件最终都回流
    let mut ca = Client::connect(c, a).await.unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    let mut cnt = 0;
    while Instant::now() < end {
        let all = ca.sync_conv(&p.conv).await.unwrap();
        cnt = all.iter().filter(|m| is_rp_event(m)).count();
        if cnt >= 2 * n as usize {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    c.check("事件最终全部送达 IM:每个红包 CLAIMED + FINISHED 各 1 条(共 2n,恰好一次)", cnt == 2 * n as usize, (cnt, 2 * n));
    let pending = c.sql_i64("SELECT count(*) FROM pay.outbox WHERE status<>'PUBLISHED'");
    c.check("outbox 全部 PUBLISHED", pending == 0, pending);
}

// ───────────────────────────── 场景 7:优雅关闭 ─────────────────────────────

async fn s7_round(c: &Ctx, label: &str, extra: &[&str], expect_nats: bool) {
    let (a, b) = (c.uid(), c.uid());
    c.befriend(a, b).await;
    let mut cl = vec![];
    for u in [a, b, c.uid(), c.uid(), c.uid()] {
        cl.push(Client::connect(c, u).await.unwrap());
    }
    let nats_line = c.logs("im-server").contains("nats");
    c.info(format!("{label}:5 个 WS 在线;日志里有 nats 相关行={nats_line}"));
    let t = Instant::now();
    let c2 = c.clone();
    let name = c.container("im-server");
    let stopper = tokio::task::spawn_blocking(move || {
        let t = Instant::now();
        let r = c2.run("docker", &["stop", "-t", "30", &name]);
        (r, t.elapsed())
    });
    let mut codes = vec![];
    for x in cl.iter_mut() {
        codes.push(x.wait_close(Duration::from_secs(25)).await);
    }
    let (_, took) = stopper.await.unwrap();
    c.info(format!("{label}:docker stop 耗时 {took:?};关闭帧 {codes:?}(总 {:?})", t.elapsed()));
    c.check(&format!("{label}:5 个 WS 客户端都收到关闭码 1001"), codes.iter().all(|x| *x == Some(Some(1001))), &codes);
    let (_, st) = c.run("docker", &["inspect", "-f", "{{.State.ExitCode}} {{.State.OOMKilled}} {{.State.Running}}", &c.container("im-server")]);
    c.check(&format!("{label}:进程正常退出(退出码 0,未被 SIGKILL,未 OOM)"), st == "0 false false", &st);
    c.check(&format!("{label}:耗时 < 30s(没有拖到强杀)"), took < Duration::from_secs(29), took);
    let logs = c.logs("im-server");
    c.check(&format!("{label}:日志记录收到关闭信号"), logs.contains("shutdown signal received"), logs.lines().last().unwrap_or(""));
    c.check(&format!("{label}:日志里没有 panic"), !logs.contains("panicked"), ());
    if expect_nats {
        let _ = &logs;
    }
    let _ = extra;
}

async fn s7(c: &Ctx) {
    // A) 默认配置:IM_NATS_URL 已开启,关闭期间 NATS 里还有未消费的事件
    let p = new_pair(c, 100_000).await;
    let (a, b) = (p.a, p.b);
    let (s, rp) = c.create_rp(a, &p.conv, "FIXED", 1000, 1, "s7-rp").await.unwrap();
    assert_eq!(s, 200, "{rp}");
    let id = rp["id"].as_i64().unwrap();
    let logs = c.logs("im-server");
    c.check("A 组前提:im-server 已开启 NATS 消费(IM_NATS_URL)", c.run("docker", &["exec", &c.container("im-server"), "printenv", "IM_NATS_URL"]).1.starts_with("nats://"), logs.lines().filter(|l| l.contains("nats")).last().unwrap_or("").to_string());
    // 先领取,紧接着优雅关闭:事件正在 outbox -> NATS -> im-server 的路上,关闭既不能丢也不能重
    let (s, cl) = c.claim(b, id).await.unwrap();
    c.check("A 组:领取成功", s == 200 && cl["amount"] == 1000, &cl);
    s7_round(c, "A(NATS 开启)", &[], true).await;
    // im-server 停机期间,pay-service 无法校验会话成员,领取应拒绝(fail closed),不能放行
    let (s2, rp2) = c.create_rp(a, &p.conv, "FIXED", 100, 1, "s7-rp-down").await.unwrap();
    c.check("A 组:im-server 停机期间创建红包被拒绝(成员校验 fail-closed,503)", s2 == 503, (&s2, &rp2));
    c.start("im-server");
    c.check("A 组:im-server 重新启动并就绪", c.wait_ready(Duration::from_secs(90)).await.is_some(), ());
    let mut cla = Client::connect(c, a).await.unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    let mut n_claimed = 0;
    while Instant::now() < end {
        let all = cla.sync_conv(&p.conv).await.unwrap();
        n_claimed = all.iter().filter_map(event_of).filter(|e| e.1 == PayEv::Claimed as i32).count();
        if n_claimed >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    let all = cla.sync_conv(&p.conv).await.unwrap();
    let n_claimed2 = all.iter().filter_map(event_of).filter(|e| e.1 == PayEv::Claimed as i32).count();
    let n_fin = all.iter().filter_map(event_of).filter(|e| e.1 == PayEv::Finished as i32).count();
    c.check("A 组:关闭/重启后 CLAIMED、FINISHED 事件各恰好 1 条(不丢不重)", n_claimed >= 1 && n_claimed2 == 1 && n_fin == 1, (n_claimed, n_claimed2, n_fin));

    // B) 对照组:不启用 NATS
    let (ok, o) = c.compose(&["docker-compose.nonats.yml"], &[], &["up", "-d", "--no-deps", "im-server"]);
    c.check("B 组:以 IM_NATS_URL 关闭的配置重建 im-server", ok, &o);
    c.check("B 组:就绪", c.wait_ready(Duration::from_secs(90)).await.is_some(), ());
    let envv = c.run("docker", &["exec", &c.container("im-server"), "printenv", "IM_NATS_URL"]).1;
    c.check("B 组前提:容器内 IM_NATS_URL 为空", envv.trim().is_empty(), &envv);
    s7_round(c, "B(NATS 关闭)", &["docker-compose.nonats.yml"], false).await;
    // 恢复默认配置
    let (ok, o) = c.compose(&[], &[], &["up", "-d", "--no-deps", "im-server"]);
    assert!(ok, "{o}");
    c.check("恢复默认配置后就绪", c.wait_ready(Duration::from_secs(90)).await.is_some(), ());

    // C) NATS 不可用时收到 SIGTERM:优雅关闭不能被 NATS 拖住
    c.compose(&[], &[], &["stop", "-t", "5", "nats"]);
    tokio::time::sleep(Duration::from_secs(3)).await;
    s7_round(c, "C(NATS 宕机时关闭)", &[], true).await;
    let (ok, o) = c.start("nats");
    c.check("C 组:NATS 重新启动", ok, &o);
    c.start("im-server");
    c.check("C 组:恢复后 im-server 就绪", c.wait_ready(Duration::from_secs(90)).await.is_some(), ());
}

// ───────────────────────────── 场景 6:JWT 公钥模式 ─────────────────────────────

fn tamper_payload(tok: &str, new_sub: u64) -> String {
    let parts: Vec<&str> = tok.split('.').collect();
    let mut p: Value = serde_json::from_slice(&B64.decode(parts[1]).unwrap()).unwrap();
    p["sub"] = json!(new_sub.to_string());
    format!("{}.{}.{}", parts[0], B64.encode(serde_json::to_vec(&p).unwrap()), parts[2])
}
fn alg_none(tok: &str, alg: &str) -> String {
    let parts: Vec<&str> = tok.split('.').collect();
    format!("{}.{}.", B64.encode(format!(r#"{{"alg":"{alg}","typ":"JWT"}}"#)), parts[1])
}

/// 对 im-server(HTTP + WS)和 pay-service 逐一验证一个令牌是否被接受。返回 (im_http, im_ws, pay)。
async fn probe(c: &Ctx, uid: u64, tok_im: &str, tok_pay: &str) -> (u16, bool, u16) {
    let im = c.http.get(format!("{}/v1/friends", c.im_http)).bearer_auth(tok_im).send().await.map(|r| r.status().as_u16()).unwrap_or(0);
    let ws = matches!(Client::connect_tok(c, tok_im.to_string(), uid).await, Ok((_, code)) if code == 0);
    let pay = c.http.get(format!("{}/api/pay/v1/balance", c.pay)).bearer_auth(tok_pay).header("Idempotency-Key", "p").send().await.map(|r| r.status().as_u16()).unwrap_or(0);
    (im, ws, pay)
}

async fn s6_alg(c: &Ctx, alg: Algorithm) {
    let (name, lc) = if alg == Algorithm::ES256 { ("ES256", "es256") } else { ("RS256", "rs256") };
    let dir = &c.dir;
    let (ok, o) = c.compose(&["docker-compose.jwt.yml"], &[("CHAOS_JWT_ALG", name), ("CHAOS_JWT_ALG_LC", lc)], &["up", "-d", "--no-deps", "--force-recreate", "im-server", "pay-service"]);
    c.check(&format!("{name}:以公钥模式重建两个服务"), ok, &o);
    let rdy = c.wait_ready(Duration::from_secs(180)).await.is_some();
    c.check(&format!("{name}:两个服务以公钥启动并就绪"), rdy, c.logs("pay-service").lines().last().unwrap_or("").to_string());
    if !rdy {
        return;
    }
    let envs = c.run("docker", &["exec", &c.container("im-server"), "printenv", "IM_JWT_DEV_HS256_SECRET"]).1;
    let envp = c.run("docker", &["exec", &c.container("pay-service"), "printenv", "PAY_JWT_DEV_HS256_SECRET"]).1;
    c.check(&format!("{name}:前提:两个服务都没有 HS256 开发密钥"), envs.trim().is_empty() && envp.trim().is_empty(), (&envs, &envp));
    let priv_pem = std::fs::read(format!("{dir}/.keys/{lc}.key.pem")).unwrap();
    let pub_pem = std::fs::read(format!("{dir}/.keys/{lc}.pub.pem")).unwrap();
    let good = Signer::Pem { alg, private_pem: priv_pem };
    let mut c = c.clone();
    c.signer = good.clone();
    let c = &c;
    let uid = c.uid();
    let now = now_s() as i64;
    let mk = |s: &Signer, aud: &str, exp: i64| sign(s, &Claims { exp, aud: aud.into(), sub: uid.to_string() });

    // 1) 正常
    let (im, ws, pay) = probe(c, uid, &mk(&good, "payim-im", now + 600), &mk(&good, "payim-pay", now + 600)).await;
    c.check(&format!("{name}:合法令牌被两个服务接受(IM HTTP 200、IM WS 认证、pay 200)"), im == 200 && ws && pay == 200, (im, ws, pay));
    // 2) 拒绝类
    let rej = |label: String, r: (u16, bool, u16)| {
        c.check(&format!("{name}:{label}被拒(IM HTTP 401、WS 认证失败、pay 401)"), r.0 == 401 && !r.1 && r.2 == 401, r);
    };
    rej("已过期令牌".into(), probe(c, uid, &mk(&good, "payim-im", now - 3600), &mk(&good, "payim-pay", now - 3600)).await);
    let (ti, tp) = (mk(&good, "payim-im", now + 600), mk(&good, "payim-pay", now + 600));
    rej("篡改 payload(sub 改为别人,签名不变)".into(), probe(c, uid, &tamper_payload(&ti, uid + 1), &tamper_payload(&tp, uid + 1)).await);
    for v in ["none", "None", "NONE"] {
        rej(format!("alg={v} 无签名令牌"), probe(c, uid, &alg_none(&ti, v), &alg_none(&tp, v)).await);
    }
    let confuse = Signer::Hs(String::from_utf8(pub_pem.clone()).unwrap());
    rej("算法混淆(用公钥 PEM 当 HS256 密钥签名)".into(), probe(c, uid, &mk(&confuse, "payim-im", now + 600), &mk(&confuse, "payim-pay", now + 600)).await);
    let dev = Signer::Hs(c.secret.clone());
    rej("HS256 开发密钥签的令牌(公钥模式下不再信任)".into(), probe(c, uid, &mk(&dev, "payim-im", now + 600), &mk(&dev, "payim-pay", now + 600)).await);
    let other = if alg == Algorithm::ES256 {
        Signer::Pem { alg: Algorithm::ES256, private_pem: std::fs::read(format!("{dir}/.keys/other-es256.key.pem")).unwrap() }
    } else {
        Signer::Pem { alg: Algorithm::ES256, private_pem: std::fs::read(format!("{dir}/.keys/other-es256.key.pem")).unwrap() }
    };
    rej(if alg == Algorithm::ES256 { "他人私钥(另一把 ES256)签名".into() } else { "错误算法(ES256 签名,服务端期望 RS256)".into() }, probe(c, uid, &mk(&other, "payim-im", now + 600), &mk(&other, "payim-pay", now + 600)).await);
    rej("aud 互换(im 的令牌给 pay、pay 的给 im)".into(), probe(c, uid, &mk(&good, "payim-pay", now + 600), &mk(&good, "payim-im", now + 600)).await);
    // 3) 正常链路
    let a = uid;
    let b = c.uid();
    c.befriend(a, b).await;
    c.recharge(a, 50_000).await;
    let conv = conv_of(a, b);
    let mut ca = Client::connect(c, a).await.unwrap();
    let mut cb = Client::connect(c, b).await.unwrap();
    let t = ca.send_msg(text_msg(&format!("s6-{name}"), b, "hello")).await.unwrap();
    let got = cb.wait_push(Duration::from_secs(5), |m| m.msg_type == MsgType::Text as i32).await;
    c.check(&format!("{name}:公钥模式下单聊消息收发"), t.code == 0 && got.is_some(), &t);
    let (s, rp) = c.create_rp(a, &conv, "FIXED", 1000, 1, &format!("s6-{name}")).await.unwrap();
    let ack = if s == 200 { ca.send_msg(rp_msg(&format!("s6rp-{name}"), b, &rp, 1000)).await.ok() } else { None };
    let (s2, cl) = if s == 200 { c.claim(b, rp["id"].as_i64().unwrap()).await.unwrap() } else { (0, Value::Null) };
    let ev = ca.wait_push(Duration::from_secs(30), is_rp_event).await;
    c.check(&format!("{name}:公钥模式下 创建红包 → bind → 领取 → 事件回流 整条链路"), s == 200 && ack.map_or(false, |x| x.code == 0) && s2 == 200 && cl["amount"] == 1000 && ev.is_some(), (&s, &s2, &cl));
    let (okr, rep) = c.reconcile().await;
    c.check(&format!("{name}:对账 CLEAN"), okr, &rep);
}

async fn s6_empty_secret(c: &Ctx) {
    let (ok, o) = c.compose(&["docker-compose.jwt.yml", "docker-compose.jwt-empty.yml"], &[("CHAOS_JWT_ALG", "ES256"), ("CHAOS_JWT_ALG_LC", "es256")], &["up", "-d", "--no-deps", "--force-recreate", "im-server"]);
    c.check("空 HS256 开发密钥:以 IM_JWT_DEV_HS256_SECRET=\"\" + ES256 公钥重建 im-server", ok, &o);
    let rdy = c.wait_ready(Duration::from_secs(90)).await.is_some();
    c.check("空 HS256 开发密钥:im-server 仍能启动(公钥有效)", rdy, c.logs("im-server").lines().last().unwrap_or("").to_string());
    let uid = c.uid();
    let forged = sign(&Signer::Hs(String::new()), &Claims { exp: now_s() as i64 + 600, aud: "payim-im".into(), sub: uid.to_string() });
    let st = c.http.get(format!("{}/v1/friends", c.im_http)).bearer_auth(&forged).send().await.map(|r| r.status().as_u16()).unwrap_or(0);
    let ws = matches!(Client::connect_tok(c, forged, uid).await, Ok((_, code)) if code == 0);
    c.check("空 HS256 开发密钥:用空密钥签发的令牌被拒(HTTP 401、WS 认证失败)", st == 401 && !ws, (st, ws));
}

async fn s6(c: &Ctx) {
    s6_alg(c, Algorithm::ES256).await;
    s6_empty_secret(c).await;
    s6_alg(c, Algorithm::RS256).await;
    // 恢复默认配置
    let (ok, o) = c.compose(&[], &[], &["up", "-d", "--no-deps", "--force-recreate", "im-server", "pay-service"]);
    assert!(ok, "{o}");
    c.wait_ready(Duration::from_secs(180)).await;
}

// ───────────────────────────── main ─────────────────────────────

#[tokio::main]
async fn main() {
    let dir = env("CHAOS_DIR", ".");
    let c = Ctx {
        im_http: env("CHAOS_IM_HTTP", "http://127.0.0.1:38080"),
        im_ws: env("CHAOS_IM_WS", "ws://127.0.0.1:38080/ws"),
        pay: env("CHAOS_PAY", "http://127.0.0.1:38081"),
        pay_key: env("CHAOS_PAY_INTERNAL_KEY", "dev-pay-internal-key-0001"),
        dc: env("CHAOS_DC", "docker-compose").split_whitespace().map(String::from).collect(),
        project: env("CHAOS_PROJECT", "payim-chaos"),
        pg_user: env("CHAOS_PG_USER", "payim"),
        pg_db: env("CHAOS_PG_DB", "payim"),
        dir,
        secret: env("CHAOS_JWT_SECRET", "dev-only-jwt-secret-change-me-0123456789abcdef"),
        signer: Signer::Hs(env("CHAOS_JWT_SECRET", "dev-only-jwt-secret-change-me-0123456789abcdef")),
        http: reqwest::Client::builder().timeout(Duration::from_secs(20)).build().unwrap(),
        ctr: Arc::new(AtomicU64::new(0)),
        rows: Arc::new(Mutex::new(vec![])),
        scn: Arc::new(Mutex::new(String::new())),
    };
    let want: Vec<String> = std::env::args().skip(1).collect();
    let order = ["1", "2", "3", "4", "5", "7", "6"];
    let t0 = Instant::now();
    assert!(c.wait_ready(Duration::from_secs(120)).await.is_some(), "服务未就绪");
    for s in order {
        if !want.is_empty() && !want.iter().any(|w| w == s) {
            continue;
        }
        *c.scn.lock().unwrap() = format!("场景{s}");
        println!("\n===== 场景 {s} =====");
        let t = Instant::now();
        let h = {
            let c = c.clone();
            tokio::spawn(async move {
                match s {
                    "1" => s1(&c).await,
                    "2" => s2(&c).await,
                    "3" => s3(&c).await,
                    "4" => s4(&c).await,
                    "5" => s5(&c).await,
                    "6" => s6(&c).await,
                    "7" => s7(&c).await,
                    _ => {}
                }
            })
        };
        if let Err(e) = h.await {
            c.check("场景执行未中断(无 panic)", false, e.to_string());
        }
        c.info(format!("场景 {s} 耗时 {:?}", t.elapsed()));
    }
    let rows = c.rows.lock().unwrap();
    let (ok, bad) = (rows.iter().filter(|r| r.ok).count(), rows.iter().filter(|r| !r.ok).count());
    println!("\n总耗时 {:?};{ok} 通过,{bad} 失败", t0.elapsed());
    if let Ok(p) = std::env::var("CHAOS_RESULT_FILE") {
        let v: Vec<Value> = rows.iter().map(|r| json!({"scenario": r.scn, "check": r.name, "ok": r.ok, "detail": if r.ok { String::new() } else { r.detail.clone() }})).collect();
        let _ = std::fs::write(p, serde_json::to_string_pretty(&json!({"pass": ok, "fail": bad, "checks": v})).unwrap());
    }
    std::process::exit(if bad == 0 { 0 } else { 1 });
}
