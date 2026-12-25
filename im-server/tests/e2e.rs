//! 端到端集成测试:进程内起真实服务(`assembly::assemble` 与 `main` 同一份装配),
//! 真实 TCP + WebSocket 客户端 + 内存存储;支付层用进程内的 axum 假 pay-service(真实 HTTP)。
//!
//! 覆盖:单聊、群聊、离线后上线同步、已读、`client_msg_id` 去重、红包绑定支付单(含拒绝/故障/重试)、
//! HTTP 好友/群/会话列表、内部成员接口。

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use im_server::assembly::{assemble, Assembled, AssemblyConfig, Stores};
use im_server::core::{HttpPayVerifier, PayOrderVerifier};
use im_server::gateway::{GatewayConfig, JwtVerifier};
use im_server::proto::frame::Body;
use im_server::proto::msg_content::Content;
use im_server::proto::red_packet_content::Kind;
use im_server::proto::sync_req::ConvCursor;
use im_server::proto::{
    AuthReq, AuthResp, ChatType, ErrorCode, Frame, Message, MsgContent, MsgType, PushMsg,
    ReadReceiptReq, RedPacketContent, SendMsgAck, SendMsgReq, SyncReq, SyncResp, TextContent,
    TransferContent,
};
use jsonwebtoken::{encode, EncodingKey, Header};
use prost::Message as _;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message as WsMsg;

const SECRET: &[u8] = b"e2e-test-secret-at-least-32-bytes!!";
const INTERNAL_KEY: &str = "im-internal-key-0123456789";
const PAY_KEY: &str = "pay-internal-key-0123456789";
const WAIT: Duration = Duration::from_secs(3);

// ------------------------------------------------------------ 测试台

fn now_s() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn token(uid: u64, did: &str) -> String {
    encode(
        &Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"sub": uid.to_string(), "did": did, "exp": now_s() + 600, "aud": "payim-im", "jti": "t"}),
        &EncodingKey::from_secret(SECRET),
    )
    .unwrap()
}

struct Server {
    addr: SocketAddr,
    app: Assembled,
    http: reqwest::Client,
}

fn jwt() -> JwtVerifier {
    let mut v = JwtVerifier::new();
    v.add_dev_hs256(SECRET);
    v
}

async fn serve(
    pay: Option<Arc<dyn PayOrderVerifier>>,
    internal_key: Option<&str>,
    stores: Stores,
) -> Server {
    let mut cfg = AssemblyConfig::new(jwt(), stores);
    cfg.gateway = GatewayConfig {
        shutdown_spread: Duration::from_millis(50),
        drain_timeout: Duration::from_secs(2),
        ..GatewayConfig::default()
    };
    cfg.pay_verifier = pay;
    cfg.internal_key = internal_key.map(str::to_string);
    let app = assemble(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.router.clone();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    Server {
        addr,
        app,
        http: reqwest::Client::new(),
    }
}

async fn start() -> Server {
    serve(None, Some(INTERNAL_KEY), Stores::memory()).await
}

struct Client {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    uid: u64,
    next_req: u64,
}

impl Client {
    /// 连接并鉴权,返回客户端与 AuthResp。`last_seq` 为重连时携带的本地游标。
    async fn connect_with(
        s: &Server,
        uid: u64,
        platform: &str,
        last_seq: &[(&str, u64)],
    ) -> (Client, AuthResp) {
        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/ws", s.addr))
            .await
            .unwrap();
        let mut c = Client {
            ws,
            uid,
            next_req: 1,
        };
        let did = format!("dev-{uid}-{platform}");
        c.send(Body::AuthReq(AuthReq {
            token: token(uid, &did),
            device_id: did,
            platform: platform.into(),
            app_version: "1".into(),
            last_seq: last_seq.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        }))
        .await;
        let resp = match c.recv().await.body {
            Some(Body::AuthResp(r)) => r,
            other => panic!("expected AuthResp, got {other:?}"),
        };
        assert_eq!(resp.code, ErrorCode::Ok as i32, "auth failed: {resp:?}");
        (c, resp)
    }

    async fn connect(s: &Server, uid: u64) -> Client {
        Self::connect_with(s, uid, "web", &[]).await.0
    }

    async fn send(&mut self, body: Body) -> u64 {
        let req_id = self.next_req;
        self.next_req += 1;
        let bytes = Frame {
            req_id,
            body: Some(body),
        }
        .encode_to_vec();
        self.ws.send(WsMsg::Binary(bytes)).await.unwrap();
        req_id
    }

    /// 收下一个业务帧(跳过 Pong)。超时即失败。
    async fn recv(&mut self) -> Frame {
        loop {
            let m = tokio::time::timeout(WAIT, self.ws.next())
                .await
                .unwrap_or_else(|_| panic!("uid {}: timed out waiting for a frame", self.uid))
                .expect("stream ended")
                .expect("ws error");
            if let WsMsg::Binary(b) = m {
                let f = Frame::decode(b.as_slice()).unwrap();
                if matches!(f.body, Some(Body::Pong(_))) {
                    continue;
                }
                return f;
            }
        }
    }

    /// 断言一段时间内没有任何业务帧。
    async fn expect_silence(&mut self, ms: u64) {
        let r = tokio::time::timeout(Duration::from_millis(ms), async {
            loop {
                match self.ws.next().await {
                    Some(Ok(WsMsg::Binary(b))) => {
                        let f = Frame::decode(b.as_slice()).unwrap();
                        if !matches!(f.body, Some(Body::Pong(_))) {
                            return f;
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => std::future::pending::<()>().await,
                }
            }
        })
        .await;
        if let Ok(f) = r {
            panic!("uid {}: unexpected frame {f:?}", self.uid);
        }
    }

    async fn send_msg(&mut self, req: SendMsgReq) -> SendMsgAck {
        let id = self.send(Body::SendMsgReq(req)).await;
        let f = self.recv().await;
        assert_eq!(f.req_id, id, "ack must echo req_id");
        match f.body {
            Some(Body::SendMsgAck(a)) => a,
            other => panic!("expected SendMsgAck, got {other:?}"),
        }
    }

    async fn recv_push(&mut self) -> Message {
        match self.recv().await.body {
            Some(Body::PushMsg(PushMsg { msg: Some(m) })) => m,
            other => panic!("expected PushMsg, got {other:?}"),
        }
    }

    async fn sync(&mut self, cursors: &[(&str, u64)]) -> SyncResp {
        let id = self
            .send(Body::SyncReq(SyncReq {
                cursors: cursors
                    .iter()
                    .map(|(c, s)| ConvCursor {
                        conv_id: (*c).into(),
                        local_seq: *s,
                    })
                    .collect(),
                limit_per_conv: 0,
            }))
            .await;
        let f = self.recv().await;
        assert_eq!(f.req_id, id);
        match f.body {
            Some(Body::SyncResp(r)) => r,
            other => panic!("expected SyncResp, got {other:?}"),
        }
    }
}

fn text(s: &str) -> Option<MsgContent> {
    Some(MsgContent {
        content: Some(Content::Text(TextContent {
            text: s.into(),
            at_uids: vec![],
        })),
    })
}

fn single(cid: &str, to: u64, s: &str) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: ChatType::Single as i32,
        to_uid: to,
        msg_type: MsgType::Text as i32,
        content: text(s),
        ..Default::default()
    }
}

fn group(cid: &str, g: u64, s: &str) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: ChatType::Group as i32,
        group_id: g,
        msg_type: MsgType::Text as i32,
        content: text(s),
        ..Default::default()
    }
}

fn msg_text(m: &Message) -> &str {
    match m.content.as_ref().and_then(|c| c.content.as_ref()) {
        Some(Content::Text(t)) => &t.text,
        other => panic!("not text: {other:?}"),
    }
}

// HTTP 辅助
impl Server {
    fn url(&self, p: &str) -> String {
        format!("http://{}{p}", self.addr)
    }
    async fn get(&self, uid: u64, path: &str) -> (StatusCode, Value) {
        let r = self
            .http
            .get(self.url(path))
            .bearer_auth(token(uid, "http"))
            .send()
            .await
            .unwrap();
        (r.status(), r.json().await.unwrap_or(Value::Null))
    }
    async fn post(&self, uid: u64, path: &str, body: Value) -> (StatusCode, Value) {
        let r = self
            .http
            .post(self.url(path))
            .bearer_auth(token(uid, "http"))
            .json(&body)
            .send()
            .await
            .unwrap();
        (r.status(), r.json().await.unwrap_or(Value::Null))
    }
}

// ------------------------------------------------------------ 单聊

#[tokio::test]
async fn single_chat_online_push_and_ack() {
    let s = start().await;
    let mut a = Client::connect(&s, 1).await;
    let mut b = Client::connect(&s, 2).await;

    let ack = a.send_msg(single("c1", 2, "hello")).await;
    assert_eq!(ack.code, ErrorCode::Ok as i32, "{ack:?}");
    assert_eq!(ack.conv_id, "s:1:2");
    assert_eq!(ack.seq, 1);
    assert!(!ack.duplicated);
    assert!(ack.msg_id > 0);

    let m = b.recv_push().await;
    assert_eq!(m.sender_uid, 1);
    assert_eq!(m.seq, 1);
    assert_eq!(m.msg_id, ack.msg_id);
    assert_eq!(msg_text(&m), "hello");

    // 发送端同设备走 Ack,不会收到自己消息的推送。
    a.expect_silence(200).await;

    // 回复:seq 继续递增,反向推送。
    let ack2 = b.send_msg(single("c2", 1, "hi back")).await;
    assert_eq!((ack2.code, ack2.seq), (ErrorCode::Ok as i32, 2));
    let m2 = a.recv_push().await;
    assert_eq!((m2.sender_uid, m2.seq, msg_text(&m2)), (2, 2, "hi back"));
}

#[tokio::test]
async fn sender_other_device_receives_multi_device_copy() {
    let s = start().await;
    let (mut web, _) = Client::connect_with(&s, 1, "web", &[]).await;
    let (mut phone, _) = Client::connect_with(&s, 1, "ios", &[]).await;
    let mut b = Client::connect(&s, 2).await;

    let ack = web.send_msg(single("c1", 2, "from web")).await;
    assert_eq!(ack.code, ErrorCode::Ok as i32);
    assert_eq!(b.recv_push().await.seq, 1);
    // 同一账号的另一端收到副本,发送端自身不收。
    assert_eq!(msg_text(&phone.recv_push().await), "from web");
    web.expect_silence(200).await;
}

#[tokio::test]
async fn duplicate_client_msg_id_is_deduplicated() {
    let s = start().await;
    let mut a = Client::connect(&s, 1).await;
    let mut b = Client::connect(&s, 2).await;

    let first = a.send_msg(single("dup-1", 2, "once")).await;
    assert_eq!(first.code, ErrorCode::Ok as i32);
    assert_eq!(b.recv_push().await.seq, 1);

    // 重发(ack 丢失的场景):返回首次结果,不产生新消息,也不再推送。
    let again = a.send_msg(single("dup-1", 2, "once")).await;
    assert_eq!(again.code, ErrorCode::Ok as i32);
    assert!(again.duplicated);
    assert_eq!((again.msg_id, again.seq), (first.msg_id, first.seq));
    b.expect_silence(300).await;

    // 不同发送者使用同一个 client_msg_id 互不影响。
    let other = b.send_msg(single("dup-1", 1, "mine")).await;
    assert!(!other.duplicated);
    assert_eq!(other.seq, 2);
    assert_eq!(a.recv_push().await.seq, 2);

    // 存储里只有两条。
    assert_eq!(s.app.core.store().max_seq("s:1:2").await.unwrap(), 2);
}

#[tokio::test]
async fn non_member_group_send_is_rejected() {
    let s = start().await;
    let mut d = Client::connect(&s, 9).await;
    let ack = d.send_msg(group("g-x", 77, "intruder")).await;
    assert_eq!(ack.code, ErrorCode::NotInConversation as i32);
    assert_eq!(s.app.core.store().max_seq("g:77").await.unwrap(), 0);
}

// ------------------------------------------------------------ 群聊

#[tokio::test]
async fn group_chat_fans_out_to_online_members_only() {
    let s = start().await;
    let (st, g) = s
        .post(
            1,
            "/v1/groups",
            json!({"name": "team", "member_uids": [2, 3]}),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{g}");
    let gid = g["group_id"].as_u64().unwrap();
    assert_eq!(g["conv_id"], format!("g:{gid}"));

    let mut a = Client::connect(&s, 1).await;
    let mut b = Client::connect(&s, 2).await;
    let mut c = Client::connect(&s, 3).await;
    let mut outsider = Client::connect(&s, 4).await;

    let ack = a.send_msg(group("g1", gid, "all hands")).await;
    assert_eq!(ack.code, ErrorCode::Ok as i32, "{ack:?}");
    assert_eq!(ack.conv_id, format!("g:{gid}"));
    assert_eq!(ack.seq, 1);

    for cl in [&mut b, &mut c] {
        let m = cl.recv_push().await;
        assert_eq!((m.group_id, m.sender_uid, m.seq), (gid, 1, 1));
        assert_eq!(msg_text(&m), "all hands");
    }
    outsider.expect_silence(300).await;
    a.expect_silence(100).await;

    // 群成员回复,其余成员(含群主)收到。
    let ack = c.send_msg(group("g2", gid, "ack")).await;
    assert_eq!(ack.seq, 2);
    assert_eq!(msg_text(&a.recv_push().await), "ack");
    assert_eq!(msg_text(&b.recv_push().await), "ack");

    // 非成员既不能发,也同步不到。
    let bad = outsider.send_msg(group("g3", gid, "x")).await;
    assert_eq!(bad.code, ErrorCode::NotInConversation as i32);
    let r = outsider.sync(&[(&format!("g:{gid}"), 0)]).await;
    assert!(r.convs.is_empty());
}

// ------------------------------------------------------------ 离线与同步

#[tokio::test]
async fn offline_user_syncs_after_coming_online() {
    let s = start().await;
    let mut a = Client::connect(&s, 1).await;
    // B 不在线:消息只落库。
    for i in 1..=3 {
        let ack = a
            .send_msg(single(&format!("off-{i}"), 2, &format!("m{i}")))
            .await;
        assert_eq!((ack.code, ack.seq), (ErrorCode::Ok as i32, i));
    }

    // B 上线(本地无任何游标):收到该会话的 SeqNotify。
    let (mut b, _) = Client::connect_with(&s, 2, "web", &[]).await;
    match b.recv().await.body {
        Some(Body::SeqNotify(n)) => assert_eq!((n.conv_id.as_str(), n.max_seq), ("s:1:2", 3)),
        other => panic!("expected SeqNotify, got {other:?}"),
    }

    // 带游标增量同步:先拿 seq 1,再补 2..3。
    let r = b.sync(&[("s:1:2", 0)]).await;
    assert_eq!(r.convs.len(), 1);
    let seqs: Vec<u64> = r.convs[0].msgs.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3]);
    assert_eq!(r.convs[0].max_seq, 3);
    assert!(!r.convs[0].has_more);

    let r = b.sync(&[("s:1:2", 2)]).await;
    assert_eq!(
        r.convs[0].msgs.iter().map(msg_text).collect::<Vec<_>>(),
        vec!["m3"]
    );

    // 空游标:返回有未读的会话。
    let r = b.sync(&[]).await;
    assert_eq!(r.convs.len(), 1);
    assert_eq!(r.convs[0].conv_id, "s:1:2");
    assert_eq!(r.convs[0].msgs.len(), 3);
    drop(b);

    // 已同步到 seq 3 的重连不再有提示;期间新消息会出现在提示里。
    let (mut b2, _) = Client::connect_with(&s, 2, "web", &[("s:1:2", 3)]).await;
    b2.expect_silence(300).await;
    drop(b2);
    a.send_msg(single("off-4", 2, "m4")).await;
    let (mut b3, _) = Client::connect_with(&s, 2, "web", &[("s:1:2", 3)]).await;
    match b3.recv().await.body {
        Some(Body::SeqNotify(n)) => assert_eq!(n.max_seq, 4),
        other => panic!("expected SeqNotify, got {other:?}"),
    }
}

// ------------------------------------------------------------ 已读

#[tokio::test]
async fn read_receipts_update_cursor_and_notify_peer_and_other_devices() {
    let s = start().await;
    let mut a = Client::connect(&s, 1).await;
    let (mut b_web, _) = Client::connect_with(&s, 2, "web", &[]).await;
    let (mut b_phone, _) = Client::connect_with(&s, 2, "ios", &[]).await;
    for i in 1..=3 {
        a.send_msg(single(&format!("r{i}"), 2, "x")).await;
        b_web.recv_push().await;
        b_phone.recv_push().await;
    }

    // 未读数:B 有 3 条未读,A(发送者)已读到自己发的。
    let (_, convs) = s.get(2, "/v1/conversations").await;
    assert_eq!(convs["conversations"][0]["unread"], 3);
    let (_, convs) = s.get(1, "/v1/conversations").await;
    assert_eq!(convs["conversations"][0]["unread"], 0);

    let id = b_web
        .send(Body::ReadReq(ReadReceiptReq {
            conv_id: "s:1:2".into(),
            read_seq: 2,
        }))
        .await;
    let f = b_web.recv().await;
    assert_eq!(f.req_id, id);
    match f.body {
        Some(Body::ReadAck(ack)) => assert_eq!((ack.code, ack.read_seq), (0, 2)),
        other => panic!("expected ReadAck, got {other:?}"),
    }
    // 对端 A 看到已读,B 的另一端也同步。
    for cl in [&mut a, &mut b_phone] {
        match cl.recv().await.body {
            Some(Body::ReadPush(p)) => {
                assert_eq!(
                    (p.conv_id.as_str(), p.reader_uid, p.read_seq),
                    ("s:1:2", 2, 2)
                )
            }
            other => panic!("expected ReadPush, got {other:?}"),
        }
    }

    // 游标只增不减:回退的已读被忽略,返回当前值,且不再推送。
    let id = b_web
        .send(Body::ReadReq(ReadReceiptReq {
            conv_id: "s:1:2".into(),
            read_seq: 1,
        }))
        .await;
    let f = b_web.recv().await;
    assert_eq!(f.req_id, id);
    match f.body {
        Some(Body::ReadAck(ack)) => assert_eq!(ack.read_seq, 2),
        other => panic!("expected ReadAck, got {other:?}"),
    }
    a.expect_silence(200).await;

    // 越界的已读被截断到 max_seq;非成员读他人会话被拒。
    b_web
        .send(Body::ReadReq(ReadReceiptReq {
            conv_id: "s:1:2".into(),
            read_seq: 999,
        }))
        .await;
    match b_web.recv().await.body {
        Some(Body::ReadAck(ack)) => assert_eq!(ack.read_seq, 3),
        other => panic!("{other:?}"),
    }
    let mut eve = Client::connect(&s, 5).await;
    eve.send(Body::ReadReq(ReadReceiptReq {
        conv_id: "s:1:2".into(),
        read_seq: 1,
    }))
    .await;
    match eve.recv().await.body {
        Some(Body::ReadAck(ack)) => assert_eq!(ack.code, ErrorCode::NotInConversation as i32),
        other => panic!("{other:?}"),
    }

    let (_, convs) = s.get(2, "/v1/conversations").await;
    assert_eq!(convs["conversations"][0]["unread"], 0);
}

// ------------------------------------------------------------ 红包 + 支付单绑定

#[derive(Default)]
struct FakePay {
    calls: Mutex<Vec<(String, Value)>>,
    /// 下一次(及之后)对该订单号返回的状态,默认 200。
    forced: Mutex<std::collections::HashMap<String, (u16, &'static str)>>,
    bad_key: AtomicUsize,
    hits: AtomicU16,
}

async fn fake_bind(
    State(p): State<Arc<FakePay>>,
    Path(no): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    p.hits.fetch_add(1, Ordering::SeqCst);
    if headers.get("x-internal-key").and_then(|v| v.to_str().ok()) != Some(PAY_KEY) {
        p.bad_key.fetch_add(1, Ordering::SeqCst);
        return (StatusCode::FORBIDDEN, Json(json!({"code": "FORBIDDEN"})));
    }
    p.calls.lock().unwrap().push((no.clone(), body.clone()));
    let forced = p.forced.lock().unwrap().get(&no).copied();
    match forced {
        Some((status, code)) => (
            StatusCode::from_u16(status).unwrap(),
            Json(json!({"code": code, "message": "forced"})),
        ),
        None => (
            StatusCode::OK,
            Json(json!({
                "order_no": no,
                "msg_type": body["msg_type"],
                "biz_id": body["biz_id"],
                "msg_id": body["msg_id"],
                "status": "BOUND",
            })),
        ),
    }
}

async fn start_fake_pay() -> (Arc<FakePay>, String) {
    let p = Arc::new(FakePay::default());
    let app = Router::new()
        .route("/internal/v1/orders/:no/bind", post(fake_bind))
        .with_state(p.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (p, url)
}

fn red_packet(cid: &str, to: u64, order: &str, amount: i64) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: ChatType::Single as i32,
        to_uid: to,
        msg_type: MsgType::RedPacket as i32,
        content: Some(MsgContent {
            content: Some(Content::RedPacket(RedPacketContent {
                red_packet_id: "rp_1".into(),
                pay_order_no: order.into(),
                kind: Kind::Random as i32,
                greeting: "gong xi".into(),
                total_count: 3,
                total_amount_cent: amount,
                currency: "CNY".into(),
                exclusive_uid: 0,
                expire_at_ms: 1_900_000_000_000,
            })),
        }),
        ..Default::default()
    }
}

async fn start_with_pay() -> (Server, Arc<FakePay>) {
    let (pay, url) = start_fake_pay().await;
    let v: Arc<dyn PayOrderVerifier> =
        Arc::new(HttpPayVerifier::new(&url, PAY_KEY, Duration::from_secs(2)).unwrap());
    (
        serve(Some(v), Some(INTERNAL_KEY), Stores::memory()).await,
        pay,
    )
}

#[tokio::test]
async fn red_packet_is_bound_to_pay_order_then_delivered_exactly_once() {
    let (s, pay) = start_with_pay().await;
    let mut a = Client::connect(&s, 1).await;
    let mut b = Client::connect(&s, 2).await;

    let ack = a.send_msg(red_packet("rp-c1", 2, "po_1", 5000)).await;
    assert_eq!(ack.code, ErrorCode::Ok as i32, "{ack:?}");
    assert_eq!(ack.seq, 1);

    // 支付层收到的绑定请求:订单号、已鉴权的 sender、与 Ack 一致的 msg_id、消息内容中的金额等。
    {
        let calls = pay.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let (no, body) = &calls[0];
        assert_eq!(no, "po_1");
        assert_eq!(body["sender_uid"], 1);
        assert_eq!(body["msg_id"].as_u64().unwrap(), ack.msg_id);
        assert_eq!(body["msg_type"], "RED_PACKET");
        assert_eq!(body["biz_id"], "rp_1");
        assert_eq!(body["kind"], "RANDOM");
        assert_eq!(body["conv_id"], "s:1:2");
        assert_eq!(body["total_count"], 3);
        assert_eq!(body["total_amount_cent"], 5000);
        assert_eq!(body["currency"], "CNY");
    }
    let m = b.recv_push().await;
    assert_eq!(m.msg_id, ack.msg_id);
    assert_eq!(m.msg_type, MsgType::RedPacket as i32);

    // 重发同一 client_msg_id:首次结果,不再调用支付层,也不再推送。
    let again = a.send_msg(red_packet("rp-c1", 2, "po_1", 5000)).await;
    assert!(again.duplicated);
    assert_eq!((again.msg_id, again.seq), (ack.msg_id, ack.seq));
    assert_eq!(
        pay.calls.lock().unwrap().len(),
        1,
        "bind must not be repeated"
    );
    b.expect_silence(300).await;
    assert_eq!(
        pay.bad_key.load(Ordering::SeqCst),
        0,
        "internal key must be sent"
    );
}

#[tokio::test]
async fn pay_order_rejections_block_delivery_and_do_not_consume_seq() {
    let (s, pay) = start_with_pay().await;
    {
        let mut f = pay.forced.lock().unwrap();
        f.insert("po_used".into(), (409, "PAY_ORDER_INVALID"));
        f.insert("po_gone".into(), (404, "PAY_ORDER_INVALID"));
        f.insert("po_amt".into(), (422, "PAY_ORDER_MISMATCH"));
        f.insert("po_down".into(), (503, ""));
    }
    let mut a = Client::connect(&s, 1).await;
    let mut b = Client::connect(&s, 2).await;

    let cases = [
        ("po_used", ErrorCode::PayOrderInvalid),
        ("po_gone", ErrorCode::PayOrderInvalid),
        ("po_amt", ErrorCode::PayOrderMismatch),
        ("po_down", ErrorCode::Internal),
        // 订单号含路径字符:不会发出请求。
        ("../x", ErrorCode::PayOrderInvalid),
        ("", ErrorCode::PayOrderInvalid),
    ];
    for (i, (order, want)) in cases.iter().enumerate() {
        let ack = a
            .send_msg(red_packet(&format!("rej-{i}"), 2, order, 100))
            .await;
        assert_eq!(ack.code, *want as i32, "order {order:?}: {ack:?}");
    }
    assert_eq!(
        pay.hits.load(Ordering::SeqCst),
        4,
        "malformed order numbers never leave im-server"
    );
    b.expect_silence(300).await;
    assert_eq!(s.app.core.store().max_seq("s:1:2").await.unwrap(), 0);

    // 支付层恢复后,用同一 client_msg_id 重试成功,seq 从 1 开始(失败不占 seq)。
    pay.forced.lock().unwrap().remove("po_down");
    let ack = a.send_msg(red_packet("rej-3", 2, "po_down", 100)).await;
    assert_eq!((ack.code, ack.seq), (ErrorCode::Ok as i32, 1));
    assert_eq!(b.recv_push().await.seq, 1);
}

#[tokio::test]
async fn transfer_and_red_packet_rules_with_pay_verifier() {
    let (s, pay) = start_with_pay().await;
    let mut a = Client::connect(&s, 1).await;
    let mut b = Client::connect(&s, 2).await;

    let transfer = |cid: &str, chat: ChatType, to: u64, gid: u64| SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: chat as i32,
        to_uid: to,
        group_id: gid,
        msg_type: MsgType::Transfer as i32,
        content: Some(MsgContent {
            content: Some(Content::Transfer(TransferContent {
                transfer_id: "tf_1".into(),
                pay_order_no: "po_t1".into(),
                amount_cent: 1234,
                currency: "CNY".into(),
                remark: "lunch".into(),
                to_uid: to,
                expire_at_ms: 0,
            })),
        }),
        ..Default::default()
    };
    let ack = a.send_msg(transfer("t1", ChatType::Single, 2, 0)).await;
    assert_eq!(ack.code, ErrorCode::Ok as i32, "{ack:?}");
    assert_eq!(b.recv_push().await.msg_type, MsgType::Transfer as i32);
    {
        let calls = pay.calls.lock().unwrap();
        let (_, body) = calls.last().unwrap();
        assert_eq!(body["msg_type"], "TRANSFER");
        assert_eq!(body["total_amount_cent"], 1234);
        assert_eq!(body["to_uid"], 2);
        assert_eq!(body["total_count"], 1);
        assert!(body.get("kind").is_none());
    }
    // 群里不允许转账,且不会打到支付层。
    let hits = pay.hits.load(Ordering::SeqCst);
    let (_, g) = s
        .post(1, "/v1/groups", json!({"name": "g", "member_uids": [2]}))
        .await;
    let gid = g["group_id"].as_u64().unwrap();
    let ack = a.send_msg(transfer("t2", ChatType::Group, 0, gid)).await;
    assert_eq!(ack.code, ErrorCode::InvalidArgument as i32);
    assert_eq!(pay.hits.load(Ordering::SeqCst), hits);

    // 群红包:成员可发,走同一个绑定接口。
    let mut rp = red_packet("grp-rp", 0, "po_g1", 900);
    rp.chat_type = ChatType::Group as i32;
    rp.group_id = gid;
    let ack = a.send_msg(rp).await;
    assert_eq!(ack.code, ErrorCode::Ok as i32, "{ack:?}");
    assert_eq!(b.recv_push().await.group_id, gid);
}

#[tokio::test]
async fn red_packet_rejected_when_no_pay_service_configured() {
    let s = start().await;
    let mut a = Client::connect(&s, 1).await;
    let ack = a.send_msg(red_packet("np", 2, "po_1", 100)).await;
    assert_eq!(ack.code, ErrorCode::PayOrderInvalid as i32);
}

#[tokio::test]
async fn pay_service_unreachable_is_internal_error_not_delivery() {
    // 指向一个没有监听的端口。
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let v: Arc<dyn PayOrderVerifier> = Arc::new(
        HttpPayVerifier::new(&format!("http://{dead}"), PAY_KEY, Duration::from_secs(1)).unwrap(),
    );
    let s = serve(Some(v), None, Stores::memory()).await;
    let mut a = Client::connect(&s, 1).await;
    let ack = a.send_msg(red_packet("dead", 2, "po_1", 100)).await;
    assert_eq!(ack.code, ErrorCode::Internal as i32);
    assert!(
        !ack.message.contains("127.0.0.1"),
        "must not leak addresses: {}",
        ack.message
    );
    assert_eq!(s.app.core.store().max_seq("s:1:2").await.unwrap(), 0);
}

// ------------------------------------------------------------ HTTP:好友/群/会话

#[tokio::test]
async fn http_requires_valid_jwt() {
    let s = start().await;
    let c = &s.http;
    let r = c.get(s.url("/v1/friends")).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let r = c
        .get(s.url("/v1/friends"))
        .bearer_auth("garbage")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    // 内部密钥不是用户身份。
    let r = c
        .get(s.url("/v1/friends"))
        .bearer_auth(INTERNAL_KEY)
        .header("X-Internal-Key", INTERNAL_KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn friends_are_mutual_idempotent_and_validated() {
    let s = start().await;
    let (st, v) = s.post(1, "/v1/friends", json!({"uid": 2})).await;
    assert_eq!((st, &v["created"]), (StatusCode::OK, &json!(true)));
    let (_, v) = s.post(1, "/v1/friends", json!({"uid": 2})).await;
    assert_eq!(v["created"], false);
    s.post(3, "/v1/friends", json!({"uid": 1})).await;

    assert_eq!(s.get(1, "/v1/friends").await.1["friends"], json!([2, 3]));
    assert_eq!(s.get(2, "/v1/friends").await.1["friends"], json!([1]));
    for bad in [0u64, 1] {
        let (st, _) = s.post(1, "/v1/friends", json!({"uid": bad})).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn group_management_rules() {
    let s = start().await;
    let (_, g) = s
        .post(
            1,
            "/v1/groups",
            json!({"name": "  crew  ", "member_uids": [2, 2, 3]}),
        )
        .await;
    let gid = g["group_id"].as_u64().unwrap();
    assert_eq!(g["name"], "crew");
    assert_eq!(g["owner_uid"], 1);
    assert_eq!(g["members"], json!([1, 2, 3]));

    // 非成员看不到群(404,不泄露存在性);成员可以。
    assert_eq!(s.get(9, &format!("/v1/groups/{gid}")).await.0, 404);
    assert_eq!(s.get(2, &format!("/v1/groups/{gid}")).await.0, 200);

    // 邀请:只有成员能邀请;非成员 404。
    let (st, v) = s
        .post(
            2,
            &format!("/v1/groups/{gid}/members"),
            json!({"uids": [4]}),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(v["members"], json!([1, 2, 3, 4]));
    let (st, _) = s
        .post(
            9,
            &format!("/v1/groups/{gid}/members"),
            json!({"uids": [9]}),
        )
        .await;
    assert_eq!(st, 404);

    // 邀请制群不能自行加入;开放群可以。
    assert_eq!(
        s.post(9, &format!("/v1/groups/{gid}/join"), json!({}))
            .await
            .0,
        403
    );
    let (_, og) = s
        .post(1, "/v1/groups", json!({"name": "open", "open_join": true}))
        .await;
    let ogid = og["group_id"].as_u64().unwrap();
    let (st, v) = s
        .post(9, &format!("/v1/groups/{ogid}/join"), json!({}))
        .await;
    assert_eq!((st, &v["members"]), (StatusCode::OK, &json!([1, 9])));

    // 参数校验。
    for body in [
        json!({"name": ""}),
        json!({"name": "   "}),
        json!({"name": "x".repeat(65)}),
        json!({"name": "ok", "member_uids": [0]}),
    ] {
        assert_eq!(s.post(1, "/v1/groups", body).await.0, 400);
    }
    let big: Vec<u64> = (10..10 + 201).collect();
    assert_eq!(
        s.post(1, "/v1/groups", json!({"name": "big", "member_uids": big}))
            .await
            .0,
        400
    );

    // 移除成员:仅群主;群主自己不能被移除或离开。
    let del = |uid: u64, target: u64| {
        let c = s.http.clone();
        let url = s.url(&format!("/v1/groups/{gid}/members/{target}"));
        async move {
            c.delete(url)
                .bearer_auth(token(uid, "http"))
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(del(2, 3).await, 403);
    assert_eq!(del(1, 1).await, 400);
    assert_eq!(del(1, 3).await, 200);
    assert_eq!(
        s.get(2, &format!("/v1/groups/{gid}")).await.1["members"],
        json!([1, 2, 4])
    );
    assert_eq!(
        s.post(1, &format!("/v1/groups/{gid}/leave"), json!({}))
            .await
            .0,
        400
    );
    assert_eq!(
        s.post(2, &format!("/v1/groups/{gid}/leave"), json!({}))
            .await
            .0,
        200
    );

    // 被移除/退出的人收不到群消息,也发不出。
    let mut gone = Client::connect(&s, 3).await;
    let ack = gone.send_msg(group("late", gid, "x")).await;
    assert_eq!(ack.code, ErrorCode::NotInConversation as i32);
}

#[tokio::test]
async fn conversation_list_reflects_messages_unread_and_group_names() {
    let s = start().await;
    let (_, g) = s
        .post(
            1,
            "/v1/groups",
            json!({"name": "lunch", "member_uids": [2]}),
        )
        .await;
    let gid = g["group_id"].as_u64().unwrap();
    let mut a = Client::connect(&s, 1).await;
    a.send_msg(single("l1", 2, "hi")).await;
    a.send_msg(group("l2", gid, "menu?")).await;
    a.send_msg(group("l3", gid, "noodles")).await;

    let (st, v) = s.get(2, "/v1/conversations").await;
    assert_eq!(st, 200);
    let convs = v["conversations"].as_array().unwrap();
    assert_eq!(convs.len(), 2);
    let grp = convs.iter().find(|c| c["type"] == "group").unwrap();
    assert_eq!(grp["name"], "lunch");
    assert_eq!(grp["group_id"], gid);
    assert_eq!(
        (grp["max_seq"].as_u64(), grp["unread"].as_u64()),
        (Some(2), Some(2))
    );
    let single_conv = convs.iter().find(|c| c["type"] == "single").unwrap();
    assert_eq!(single_conv["peer_uid"], 1);
    assert_eq!(single_conv["unread"], 1);
}

// ------------------------------------------------------------ 内部接口

#[tokio::test]
async fn internal_members_endpoint_auth_and_shape() {
    let s = start().await;
    let (_, g) = s
        .post(1, "/v1/groups", json!({"name": "g", "member_uids": [5, 6]}))
        .await;
    let gid = g["group_id"].as_u64().unwrap();
    let url = |id: &str| s.url(&format!("/internal/v1/conversations/{id}/members"));
    let c = &s.http;

    let r = c
        .get(url(&format!("g:{gid}")))
        .header("X-Internal-Key", INTERNAL_KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(
        v,
        json!({"conv_id": format!("g:{gid}"), "type": "group", "members": [1, 5, 6]})
    );

    // 冒号编码后同样可用;单聊返回两个 uid。
    let r = c
        .get(url("s%3A3%3A8"))
        .header("X-Internal-Key", INTERNAL_KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap()["members"], json!([3, 8]));

    // 无/错密钥、用户 JWT:403。
    for req in [
        c.get(url(&format!("g:{gid}"))),
        c.get(url(&format!("g:{gid}")))
            .header("X-Internal-Key", "wrong-wrong-wrong-wrong"),
        c.get(url(&format!("g:{gid}")))
            .header("X-Internal-Key", &INTERNAL_KEY[..INTERNAL_KEY.len() - 1]),
        c.get(url(&format!("g:{gid}")))
            .bearer_auth(token(1, "http")),
    ] {
        assert_eq!(req.send().await.unwrap().status(), 403);
    }
    // 参数错误与不存在(带正确密钥才会走到这里)。
    for (id, want) in [
        ("g:99999", 404),
        ("g:07", 400),
        ("x:1", 400),
        ("s:2:1", 400),
    ] {
        let r = c
            .get(url(id))
            .header("X-Internal-Key", INTERNAL_KEY)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), want, "{id}");
    }
}

#[tokio::test]
async fn internal_api_is_403_when_key_unconfigured_or_too_short() {
    for key in [None, Some(""), Some("short-key")] {
        let s = serve(None, key, Stores::memory()).await;
        s.post(1, "/v1/groups", json!({"name": "g"})).await;
        let url = s.url("/internal/v1/conversations/g:1/members");
        // 即便调用方发来相同的(过短)密钥,也必须拒绝。
        for header in [None, Some("short-key"), Some("")] {
            let mut r = s.http.get(&url);
            if let Some(h) = header {
                r = r.header("X-Internal-Key", h);
            }
            assert_eq!(
                r.send().await.unwrap().status(),
                403,
                "key={key:?} header={header:?}"
            );
        }
    }
}

// ------------------------------------------------------------ 组合场景

#[tokio::test]
async fn full_flow_friend_group_chat_offline_read() {
    let s = start().await;
    s.post(1, "/v1/friends", json!({"uid": 2})).await;
    let (_, g) = s
        .post(
            1,
            "/v1/groups",
            json!({"name": "all", "member_uids": [2, 3]}),
        )
        .await;
    let gid = g["group_id"].as_u64().unwrap();

    let mut a = Client::connect(&s, 1).await;
    let mut b = Client::connect(&s, 2).await;
    a.send_msg(single("f1", 2, "dm")).await;
    a.send_msg(group("f2", gid, "gm")).await;
    assert_eq!(msg_text(&b.recv_push().await), "dm");
    assert_eq!(msg_text(&b.recv_push().await), "gm");

    // 3 离线,上线后两个会话都有提示(群在入群时建立索引,单聊无 3 的会话)。
    let (mut c, _) = Client::connect_with(&s, 3, "web", &[]).await;
    match c.recv().await.body {
        Some(Body::SeqNotify(n)) => assert_eq!((n.conv_id, n.max_seq), (format!("g:{gid}"), 1)),
        other => panic!("{other:?}"),
    }
    let r = c.sync(&[]).await;
    assert_eq!(r.convs.len(), 1);
    assert_eq!(msg_text(&r.convs[0].msgs[0]), "gm");
}
