//! 端到端联调(任务 3.1):对 docker compose 起的真实 im-server + pay-service(+ PostgreSQL/Redis/NATS)
//! 走完整业务链路。用法见 e2e/README.md,一键运行 e2e/run.sh。
//!
//! 链路:签发测试 JWT(后端无注册/登录接口)-> 加好友 -> 单聊文本 -> 充值 -> 创建红包
//! -> bind + IM 发红包消息 -> 对端抢红包 -> 余额变化 -> 红包事件经 outbox/NATS 回到 IM -> 日终对账无差错。

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use im_server::proto::frame::Body;
use im_server::proto::msg_content::Content;
use im_server::proto::red_packet_content::Kind;
use im_server::proto::{
    AuthReq, ChatType, ErrorCode, Frame, MsgContent, MsgType, RedPacketContent, SendMsgReq,
    TextContent,
};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use prost::Message as _;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

fn env(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

struct Cfg {
    im_http: String,
    im_ws: String,
    pay: String,
    secret: String,
    pay_key: String,
}

fn token(secret: &str, uid: u64, aud: &str) -> String {
    let exp = now_s() + 600;
    encode(
        &Header::new(Algorithm::HS256),
        &json!({"sub": uid.to_string(), "did": format!("d{uid}"), "exp": exp, "aud": aud, "jti": format!("j{uid}-{}", now_ns())}),
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap()
}

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}
fn now_ns() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
}

struct Client {
    ws: Ws,
    next: u64,
    /// 收到的推送消息
    pushes: Vec<im_server::proto::Message>,
    /// 收到的其他服务端主动帧(SeqNotify / ReadPush / RecallPush / Kick)
    events: Vec<Body>,
}

impl Client {
    async fn connect(c: &Cfg, uid: u64) -> Client {
        Client::connect_as(c, uid, "web", Default::default()).await
    }

    /// 以指定平台连接;`last_seq` 非空时带给服务端,用于重连后的 SeqNotify 提示。
    async fn connect_as(
        c: &Cfg,
        uid: u64,
        platform: &str,
        last_seq: std::collections::HashMap<String, u64>,
    ) -> Client {
        let (ws, _) = tokio_tungstenite::connect_async(&c.im_ws).await.expect("ws connect");
        let mut cl = Client { ws, next: 1, pushes: vec![], events: vec![] };
        cl.send(Body::AuthReq(AuthReq {
            token: token(&c.secret, uid, "payim-im"),
            device_id: format!("d{uid}"),
            platform: platform.into(),
            app_version: "1".into(),
            last_seq,
        }))
        .await;
        match cl.recv_reply().await.body {
            Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::Ok as i32, "auth {r:?}"),
            other => panic!("expected AuthResp, got {other:?}"),
        }
        cl
    }

    async fn send(&mut self, body: Body) -> u64 {
        let id = self.next;
        self.next += 1;
        let bytes = Frame { req_id: id, body: Some(body) }.encode_to_vec();
        self.ws.send(WsMsg::Binary(bytes)).await.unwrap();
        id
    }

    /// 服务端主动帧存入缓存,返回 None;应答帧原样返回。
    fn absorb(&mut self, f: Frame) -> Option<Frame> {
        match f.body {
            Some(Body::PushMsg(p)) => {
                self.pushes.push(p.msg.unwrap());
                None
            }
            Some(Body::Pong(_)) => None,
            Some(b @ (Body::ReadPush(_) | Body::RecallPush(_) | Body::SeqNotify(_) | Body::Kick(_))) => {
                self.events.push(b);
                None
            }
            _ => Some(f),
        }
    }

    /// 读下一个应答帧;主动帧被缓存。
    async fn recv_reply(&mut self) -> Frame {
        loop {
            let f = self.next_frame(Duration::from_secs(10)).await.expect("timed out waiting for reply");
            if let Some(f) = self.absorb(f) {
                return f;
            }
        }
    }

    async fn next_frame(&mut self, within: Duration) -> Option<Frame> {
        loop {
            let m = tokio::time::timeout(within, self.ws.next()).await.ok()??.ok()?;
            if let WsMsg::Binary(b) = m {
                return Some(Frame::decode(b.as_slice()).unwrap());
            }
        }
    }

    /// 发请求并等对应 req_id 的应答。
    async fn request(&mut self, body: Body) -> Body {
        let id = self.send(body).await;
        let f = self.recv_reply().await;
        assert_eq!(f.req_id, id, "reply for another request: {f:?}");
        f.body.expect("empty reply")
    }

    async fn send_msg(&mut self, req: SendMsgReq) -> im_server::proto::SendMsgAck {
        match self.request(Body::SendMsgReq(req)).await {
            Body::SendMsgAck(a) => a,
            other => panic!("expected SendMsgAck, got {other:?}"),
        }
    }

    /// 等待满足条件的推送(先看已缓存的),超时返回 None。
    async fn wait_push(
        &mut self,
        within: Duration,
        pred: impl Fn(&im_server::proto::Message) -> bool,
    ) -> Option<im_server::proto::Message> {
        let end = Instant::now() + within;
        loop {
            if let Some(i) = self.pushes.iter().position(&pred) {
                return Some(self.pushes.remove(i));
            }
            let left = end.checked_duration_since(Instant::now())?;
            let f = self.next_frame(left).await?;
            self.absorb(f);
        }
    }

    /// 等待满足条件的主动帧(ReadPush/RecallPush/SeqNotify/Kick)。
    async fn wait_event(&mut self, within: Duration, pred: impl Fn(&Body) -> bool) -> Option<Body> {
        let end = Instant::now() + within;
        loop {
            if let Some(i) = self.events.iter().position(&pred) {
                return Some(self.events.remove(i));
            }
            let left = end.checked_duration_since(Instant::now())?;
            let f = self.next_frame(left).await?;
            self.absorb(f);
        }
    }

    /// 在 `quiet` 时间内收集所有到达的推送(用于断言"没有重复/没有多余推送")。
    async fn drain(&mut self, quiet: Duration) {
        while let Some(f) = self.next_frame(quiet).await {
            self.absorb(f);
        }
    }
}

mod scenarios;

struct Report {
    ok: u32,
    bad: u32,
    rows: Vec<(String, bool, u128)>,
    t: Instant,
}

impl Report {
    fn check(&mut self, name: &str, cond: bool, detail: impl std::fmt::Debug) {
        let ms = self.t.elapsed().as_millis();
        self.t = Instant::now();
        if cond {
            self.ok += 1;
            println!("PASS  [{ms:>5} ms] {name}");
        } else {
            self.bad += 1;
            println!("FAIL  [{ms:>5} ms] {name}: {detail:?}");
        }
        self.rows.push((name.to_string(), cond, ms));
    }
}

struct Http {
    c: reqwest::Client,
    cfg: Cfg,
}

impl Http {
    async fn pay(&self, method: &str, uid: u64, path: &str, body: Option<Value>) -> (u16, Value) {
        let url = format!("{}/api/pay/v1{path}", self.cfg.pay);
        let mut r = if method == "GET" { self.c.get(url) } else { self.c.post(url) };
        r = r
            .bearer_auth(token(&self.cfg.secret, uid, "payim-pay"))
            .header("Idempotency-Key", format!("e2e-{uid}-{}", now_ns()));
        if let Some(b) = body {
            r = r.json(&b);
        }
        let resp = r.send().await.unwrap();
        let s = resp.status().as_u16();
        (s, resp.json().await.unwrap_or(Value::Null))
    }

    async fn balance(&self, uid: u64) -> i64 {
        let (s, b) = self.pay("GET", uid, "/balance", None).await;
        assert_eq!(s, 200, "balance {b}");
        b["balance"].as_i64().unwrap()
    }
}

fn text_msg(cid: &str, to: u64, text: &str) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: ChatType::Single as i32,
        to_uid: to,
        msg_type: MsgType::Text as i32,
        content: Some(MsgContent {
            content: Some(Content::Text(TextContent { text: text.into(), at_uids: vec![] })),
        }),
        ..Default::default()
    }
}

fn red_packet_msg(cid: &str, to: u64, rp: &Value, amount: i64) -> SendMsgReq {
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
                greeting: "e2e".into(),
                total_count: 1,
                total_amount_cent: amount,
                currency: "CNY".into(),
                ..Default::default()
            })),
        }),
        ..Default::default()
    }
}

#[tokio::main]
async fn main() {
    let cfg = Cfg {
        im_http: env("E2E_IM_HTTP", "http://127.0.0.1:28080"),
        im_ws: env("E2E_IM_WS", "ws://127.0.0.1:28080/ws"),
        pay: env("E2E_PAY", "http://127.0.0.1:28081"),
        secret: env("E2E_JWT_SECRET", "dev-only-jwt-secret-change-me-0123456789abcdef"),
        pay_key: env("E2E_PAY_INTERNAL_KEY", "dev-pay-internal-key-0001"),
    };
    let suffix = (now_ns() / 1000 % 1_000_000) as u64;
    let (ua, ub, uc) = (8_000_000 + suffix * 3, 8_000_001 + suffix * 3, 8_000_002 + suffix * 3);
    let (lo, hi) = (ua.min(ub), ua.max(ub));
    let conv = format!("s:{lo}:{hi}");
    let h = Http { c: reqwest::Client::new(), cfg };
    let mut r = Report { ok: 0, bad: 0, rows: vec![], t: Instant::now() };
    let total = Instant::now();
    println!("用户 A={ua} B={ub} C(非成员)={uc} 会话={conv}");

    // 0) 健康
    let hi_ = h.c.get(format!("{}/health", h.cfg.im_http)).send().await.unwrap().status();
    let hp = h.c.get(format!("{}/actuator/health", h.cfg.pay)).send().await.unwrap().status();
    r.check("服务健康(im-server /health, pay-service /actuator/health)", hi_.is_success() && hp.is_success(), (hi_, hp));

    // 1) 注册/登录:后端没有账号服务,用共享开发密钥签发 JWT(与生产的 ES256/JWKS 签发方一致的 claims)
    let ta = token(&h.cfg.secret, ua, "payim-im");
    let (s, _) = {
        let resp = h.c.get(format!("{}/v1/friends", h.cfg.im_http)).bearer_auth(&ta).send().await.unwrap();
        (resp.status().as_u16(), ())
    };
    r.check("签发 JWT 并通过 im-server 鉴权(GET /v1/friends 200)", s == 200, s);
    let bad = h.c.get(format!("{}/v1/friends", h.cfg.im_http)).bearer_auth("bad.token.x").send().await.unwrap();
    r.check("伪造 JWT 被拒绝 401", bad.status().as_u16() == 401, bad.status());

    // 2) 加好友(A 加 B,双向)
    let resp = h.c.post(format!("{}/v1/friends", h.cfg.im_http)).bearer_auth(&ta).json(&json!({"uid": ub})).send().await.unwrap();
    let s = resp.status().as_u16();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    r.check("A 加 B 为好友 200 created", s == 200 && body["created"] == true, (&s, &body));
    let tb = token(&h.cfg.secret, ub, "payim-im");
    let fb: Value = h.c.get(format!("{}/v1/friends", h.cfg.im_http)).bearer_auth(&tb).send().await.unwrap().json().await.unwrap();
    r.check("B 的好友列表含 A(双向)", fb["friends"].as_array().map_or(false, |a| a.contains(&json!(ua))), &fb);

    // 3) 单聊文本
    let mut ca = Client::connect(&h.cfg, ua).await;
    let mut cb = Client::connect(&h.cfg, ub).await;
    let ack = ca.send_msg(text_msg("e2e-t1", ub, "hello from A")).await;
    r.check("A 发文本被接受(seq=1,会话 id 正确)", ack.code == ErrorCode::Ok as i32 && ack.seq == 1 && ack.conv_id == conv, &ack);
    let p = cb.wait_push(Duration::from_secs(5), |m| m.msg_type == MsgType::Text as i32).await;
    let got = p.as_ref().and_then(|m| match m.content.as_ref()?.content.as_ref()? {
        Content::Text(t) => Some(t.text.clone()),
        _ => None,
    });
    r.check("B 收到文本推送", got.as_deref() == Some("hello from A"), &got);

    // 4) 充值
    let b0 = h.balance(ua).await;
    let (s, rc) = h.pay("POST", ua, "/recharges", Some(json!({"channel": "SIM", "amount": 100000}))).await;
    r.check("A 充值 1000.00 元返回 200", s == 200, (&s, &rc));
    let b1 = h.balance(ua).await;
    r.check("A 余额 +100000 分", b1 - b0 == 100_000, (b0, b1));
    let bb0 = h.balance(ub).await;

    // 5) 发红包:pay-service 创建 -> IM 发消息(IM 内部调 bind)
    let amount = 1000i64;
    let (s, rp) = h.pay("POST", ua, "/red-packets", Some(json!({"conversationId": conv, "kind": "FIXED", "totalAmount": amount, "count": 1}))).await;
    r.check("A 创建红包 200 且带 payOrderNo", s == 200 && rp["payOrderNo"] == format!("RP{}", rp["id"]), (&s, &rp));
    let b2 = h.balance(ua).await;
    r.check("创建后 A 余额 -1000 分(资金冻结到中间户)", b1 - b2 == amount, (b1, b2));
    let ack = ca.send_msg(red_packet_msg("e2e-rp1", ub, &rp, amount)).await;
    r.check("IM 发红包消息被接受(bind 成功)", ack.code == ErrorCode::Ok as i32 && ack.seq == 2, &ack);
    let p = cb.wait_push(Duration::from_secs(5), |m| m.msg_type == MsgType::RedPacket as i32).await;
    r.check("B 收到红包消息推送", p.as_ref().map(|m| m.msg_id) == Some(ack.msg_id), &p.map(|m| m.msg_id));

    // 6) 抢红包:非成员 C 被拒,B 成功
    let (s, body) = h.pay("POST", uc, &format!("/red-packets/{}/claim", rp["id"]), None).await;
    r.check("非会话成员 C 抢红包被拒绝(4xx)", (400..500).contains(&s), (&s, &body));
    let (s, cl) = h.pay("POST", ub, &format!("/red-packets/{}/claim", rp["id"]), None).await;
    r.check("B 抢红包 200 且金额 = 1000", s == 200 && cl["amount"] == amount && cl["firstTime"] == true, (&s, &cl));
    let (s, cl2) = h.pay("POST", ub, &format!("/red-packets/{}/claim", rp["id"]), None).await;
    r.check("B 重复抢:幂等返回同金额且 firstTime=false(或 4xx 已领完)", (s == 200 && cl2["amount"] == amount && cl2["firstTime"] == false) || (400..500).contains(&s), (&s, &cl2));

    // 7) 余额
    let bb1 = h.balance(ub).await;
    let b3 = h.balance(ua).await;
    r.check("B 余额 +1000 分", bb1 - bb0 == amount, (bb0, bb1));
    r.check("A 余额保持创建后的值(无多扣/多退)", b3 == b2, (b2, b3));

    // 8) 红包事件:pay-service outbox -> NATS JetStream -> im-server -> 会话里的 RED_PACKET_EVENT
    let is_ev = |m: &im_server::proto::Message| m.msg_type == MsgType::RedPacketEvent as i32;
    let ev = ca.wait_push(Duration::from_secs(15), is_ev).await;
    r.check("A 收到红包被领取事件(RED_PACKET_EVENT,经 outbox+NATS)", ev.is_some(), &ev.as_ref().map(|m| m.msg_id));
    if let Some(m) = ev {
        if let Some(Content::PayEvent(pe)) = m.content.and_then(|c| c.content) {
            r.check("事件内容:领取人=B、金额=1000", pe.actor_uid == ub && pe.amount_cent == amount, &pe);
        } else {
            r.check("事件内容为 PayEvent", false, "no pay_event");
        }
    }

    // 9) 日终对账(内部接口)
    let url = format!("{}/internal/reconcile/run", h.cfg.pay);
    let no_key = h.c.post(&url).send().await.unwrap();
    r.check("对账接口无内部密钥 403", no_key.status().as_u16() == 403, no_key.status());
    let resp = h.c.post(&url).header("X-Internal-Key", &h.cfg.pay_key).send().await.unwrap();
    let s = resp.status().as_u16();
    let rep: Value = resp.json().await.unwrap_or(Value::Null);
    r.check("日终对账 200 且 status=CLEAN、diffCount=0", s == 200 && rep["status"] == "CLEAN" && rep["diffCount"] == 0, (&s, &rep));

    scenarios::run(&h, &mut r).await;

    println!("\n总耗时 {} ms;{} 通过, {} 失败", total.elapsed().as_millis(), r.ok, r.bad);
    if let Ok(p) = std::env::var("E2E_RESULT_FILE") {
        let rows: Vec<Value> = r.rows.iter().map(|(n, ok, ms)| json!({"step": n, "ok": ok, "ms": ms})).collect();
        let _ = std::fs::write(p, serde_json::to_string_pretty(&json!({"total_ms": total.elapsed().as_millis() as u64, "pass": r.ok, "fail": r.bad, "steps": rows})).unwrap());
    }
    std::process::exit(if r.bad == 0 { 0 } else { 1 });
}
