//! 真实跨服务验证(见 README.md):真实 im-server + 真实 pay-service + 真实 WebSocket 客户端。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use im_server::proto::frame::Body;
use im_server::proto::msg_content::Content;
use im_server::proto::red_packet_content::Kind;
use im_server::proto::{
    AuthReq, ChatType, ErrorCode, Frame, MsgContent, MsgType, RedPacketContent, SendMsgAck,
    SendMsgReq, TransferContent,
};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use prost::Message as _;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Args {
    im_ws: String,
    pay: String,
    im_secret: String,
    pay_secret: String,
    pay_key: String,
}

fn args() -> Args {
    let mut m = std::collections::HashMap::new();
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        m.insert(k, it.next().expect("missing value"));
    }
    let mut g = |k: &str| m.remove(k).unwrap_or_else(|| panic!("missing {k}"));
    Args {
        im_ws: g("--im-ws"),
        pay: g("--pay"),
        im_secret: g("--im-secret"),
        pay_secret: g("--pay-secret"),
        pay_key: g("--pay-key"),
    }
}

fn token(secret: &str, uid: u64, aud: &str) -> String {
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    encode(
        &Header::new(Algorithm::HS256),
        &json!({"sub": uid.to_string(), "did": format!("d{uid}"), "exp": exp, "aud": aud, "jti": format!("j{uid}")}),
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap()
}

struct Client {
    ws: Ws,
    next: u64,
}

impl Client {
    async fn connect(a: &Args, uid: u64) -> Client {
        let (ws, _) = tokio_tungstenite::connect_async(&a.im_ws)
            .await
            .expect("ws connect");
        let mut c = Client { ws, next: 1 };
        c.send(Body::AuthReq(AuthReq {
            token: token(&a.im_secret, uid, "payim-im"),
            device_id: format!("d{uid}"),
            platform: "web".into(),
            app_version: "1".into(),
            ..Default::default()
        }))
        .await;
        match c.recv().await.body {
            Some(Body::AuthResp(r)) => assert_eq!(r.code, ErrorCode::Ok as i32, "auth {r:?}"),
            other => panic!("expected AuthResp, got {other:?}"),
        }
        c
    }

    async fn send(&mut self, body: Body) -> u64 {
        let id = self.next;
        self.next += 1;
        let bytes = Frame {
            req_id: id,
            body: Some(body),
        }
        .encode_to_vec();
        self.ws.send(WsMsg::Binary(bytes)).await.unwrap();
        id
    }

    async fn recv(&mut self) -> Frame {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), self.ws.next())
                .await
                .expect("timed out waiting for a frame")
                .expect("stream ended")
                .expect("ws error");
            if let WsMsg::Binary(b) = m {
                let f = Frame::decode(b.as_slice()).unwrap();
                if !matches!(f.body, Some(Body::Pong(_))) {
                    return f;
                }
            }
        }
    }

    async fn send_msg(&mut self, req: SendMsgReq) -> SendMsgAck {
        let id = self.send(Body::SendMsgReq(req)).await;
        let f = self.recv().await;
        assert_eq!(f.req_id, id);
        match f.body {
            Some(Body::SendMsgAck(a)) => a,
            other => panic!("expected SendMsgAck, got {other:?}"),
        }
    }

    /// 等下一条推送,返回消息类型;超时返回 None。
    async fn push_within(&mut self, ms: u64) -> Option<(i32, u64)> {
        let r = tokio::time::timeout(Duration::from_millis(ms), async {
            loop {
                if let Some(Ok(WsMsg::Binary(b))) = self.ws.next().await {
                    let f = Frame::decode(b.as_slice()).unwrap();
                    if let Some(Body::PushMsg(p)) = f.body {
                        let m = p.msg.unwrap();
                        return (m.msg_type, m.msg_id);
                    }
                }
            }
        })
        .await;
        r.ok()
    }
}

struct Report {
    ok: u32,
    bad: u32,
}

impl Report {
    fn check(&mut self, name: &str, cond: bool, detail: impl std::fmt::Debug) {
        if cond {
            self.ok += 1;
            println!("PASS  {name}");
        } else {
            self.bad += 1;
            println!("FAIL  {name}: {detail:?}");
        }
    }
}

struct Pay {
    http: reqwest::Client,
    base: String,
    secret: String,
}

impl Pay {
    async fn post(&self, uid: u64, path: &str, body: Value) -> (u16, Value) {
        let r = self
            .http
            .post(format!("{}/api/pay/v1{path}", self.base))
            .bearer_auth(token(&self.secret, uid, "payim-pay"))
            .header("Idempotency-Key", format!("k-{uid}-{}", rand_id()))
            .json(&body)
            .send()
            .await
            .unwrap();
        let s = r.status().as_u16();
        (s, r.json().await.unwrap_or(Value::Null))
    }
}

fn rand_id() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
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
                greeting: "xverify".into(),
                total_count: 1,
                total_amount_cent: amount,
                currency: "CNY".into(),
                ..Default::default()
            })),
        }),
        ..Default::default()
    }
}

fn transfer_msg(cid: &str, to: u64, t: &Value, amount: i64) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: ChatType::Single as i32,
        to_uid: to,
        msg_type: MsgType::Transfer as i32,
        content: Some(MsgContent {
            content: Some(Content::Transfer(TransferContent {
                transfer_id: t["id"].to_string(),
                pay_order_no: t["payOrderNo"].as_str().unwrap().into(),
                amount_cent: amount,
                currency: "CNY".into(),
                to_uid: to,
                ..Default::default()
            })),
        }),
        ..Default::default()
    }
}

const U1: u64 = 4001; // 发送人
const U2: u64 = 4002; // 对端
const U3: u64 = 4003; // 第三人

#[tokio::main]
async fn main() {
    let a = args();
    let pay = Pay {
        http: reqwest::Client::new(),
        base: a.pay.clone(),
        secret: a.pay_secret.clone(),
    };
    let mut r = Report { ok: 0, bad: 0 };

    // 充值
    let (s, _) = pay
        .post(
            U1,
            "/recharges",
            json!({"channel": "SIM", "amount": 100000}),
        )
        .await;
    r.check("充值 200", s == 200, s);

    let mut c1 = Client::connect(&a, U1).await;
    let mut c2 = Client::connect(&a, U2).await;
    let mut c3 = Client::connect(&a, U3).await;

    // 1) 红包:真实创建 -> WS 发送被接受,对端收到,绑定写入
    let (s, rp1) = pay
        .post(U1, "/red-packets", json!({"conversationId": "s:4001:4002", "kind": "FIXED", "totalAmount": 100, "count": 1}))
        .await;
    r.check(
        "创建红包 200 且带 payOrderNo",
        s == 200 && rp1["payOrderNo"] == format!("RP{}", rp1["id"]),
        (&s, &rp1),
    );
    let ack = c1.send_msg(red_packet_msg("c-1", U2, &rp1, 100)).await;
    r.check(
        "真实红包消息被接受",
        ack.code == ErrorCode::Ok as i32 && ack.seq == 1,
        &ack,
    );
    let push = c2.push_within(2000).await;
    r.check(
        "对端收到红包推送",
        push == Some((MsgType::RedPacket as i32, ack.msg_id)),
        push,
    );

    // 2) 重复绑定
    //    2a 同一 client_msg_id 重发:命中去重,返回首次结果
    let again = c1.send_msg(red_packet_msg("c-1", U2, &rp1, 100)).await;
    r.check(
        "同 client_msg_id 重发返回首次结果",
        again.duplicated && again.msg_id == ack.msg_id,
        &again,
    );
    //    2b 新 client_msg_id 复用已绑定的订单:被拒绝
    let reuse = c1.send_msg(red_packet_msg("c-2", U2, &rp1, 100)).await;
    r.check(
        "已绑定订单被新消息复用 -> PAY_ORDER_INVALID",
        reuse.code == ErrorCode::PayOrderInvalid as i32,
        &reuse,
    );
    //    2c 直接调内部接口:同 msg_id 幂等成功,不同 msg_id 409
    let order = rp1["payOrderNo"].as_str().unwrap();
    let body = |mid: u64| {
        json!({"sender_uid": U1, "msg_id": mid, "conv_id": "s:4001:4002", "msg_type": "RED_PACKET",
               "biz_id": rp1["id"].to_string(), "kind": "FIXED", "total_count": 1,
               "total_amount_cent": 100, "currency": "CNY", "to_uid": 0, "expire_at_ms": 0})
    };
    let internal = |mid: u64| {
        let url = format!("{}/internal/v1/orders/{order}/bind", a.pay);
        let req = pay
            .http
            .post(url)
            .header("X-Internal-Key", &a.pay_key)
            .json(&body(mid));
        async move {
            let r = req.send().await.unwrap();
            (r.status().as_u16(), r.json::<Value>().await.unwrap())
        }
    };
    let (s, b) = internal(ack.msg_id).await;
    r.check(
        "同 msg_id 再绑定:200 ALREADY_BOUND",
        s == 200 && b["status"] == "ALREADY_BOUND" && b["msg_id"] == ack.msg_id,
        (&s, &b),
    );
    let (s, b) = internal(ack.msg_id + 1).await;
    r.check(
        "换 msg_id 绑定已绑定订单:409",
        s == 409 && b["code"] == "PAY_ORDER_INVALID",
        (&s, &b),
    );
    let bad_key = pay
        .http
        .post(format!("{}/internal/v1/orders/{order}/bind", a.pay))
        .header("X-Internal-Key", "wrong")
        .json(&body(1))
        .send()
        .await
        .unwrap();
    r.check(
        "错误内部密钥 403",
        bad_key.status().as_u16() == 403,
        bad_key.status(),
    );

    // 3) 他人订单被拒绝
    let (_, rp2) = pay
        .post(U1, "/red-packets", json!({"conversationId": "s:4001:4002", "kind": "FIXED", "totalAmount": 200, "count": 1}))
        .await;
    let steal = c3.send_msg(red_packet_msg("s-1", U2, &rp2, 200)).await;
    r.check(
        "他人(U3)盗用 U1 的订单 -> PAY_ORDER_INVALID",
        steal.code == ErrorCode::PayOrderInvalid as i32,
        &steal,
    );
    let steal2 = c2.send_msg(red_packet_msg("s-2", U1, &rp2, 200)).await;
    r.check(
        "对端(U2)盗用订单 -> PAY_ORDER_INVALID",
        steal2.code == ErrorCode::PayOrderInvalid as i32,
        &steal2,
    );
    let fake = c1
        .send_msg(red_packet_msg(
            "s-3",
            U2,
            &json!({"id": 999999, "payOrderNo": "RP999999"}),
            100,
        ))
        .await;
    r.check(
        "不存在的订单 -> PAY_ORDER_INVALID",
        fake.code == ErrorCode::PayOrderInvalid as i32,
        &fake,
    );

    // 4) 内容与订单不符
    let wrong_amt = c1.send_msg(red_packet_msg("m-1", U2, &rp2, 999)).await;
    r.check(
        "金额不符 -> PAY_ORDER_MISMATCH",
        wrong_amt.code == ErrorCode::PayOrderMismatch as i32,
        &wrong_amt,
    );
    let wrong_conv = c1.send_msg(red_packet_msg("m-2", U3, &rp2, 200)).await;
    r.check(
        "发到别的会话 -> PAY_ORDER_MISMATCH",
        wrong_conv.code == ErrorCode::PayOrderMismatch as i32,
        &wrong_conv,
    );
    let mut random_kind = red_packet_msg("m-3", U2, &rp2, 200);
    if let Some(Content::RedPacket(x)) = random_kind
        .content
        .as_mut()
        .and_then(|c| c.content.as_mut())
    {
        x.kind = Kind::Random as i32;
    }
    let k = c1.send_msg(random_kind).await;
    r.check(
        "类型不符(RANDOM vs FIXED) -> PAY_ORDER_MISMATCH",
        k.code == ErrorCode::PayOrderMismatch as i32,
        &k,
    );
    let mut excl = red_packet_msg("m-4", U2, &rp2, 200);
    if let Some(Content::RedPacket(x)) = excl.content.as_mut().and_then(|c| c.content.as_mut()) {
        x.exclusive_uid = U2;
    }
    let e = c1.send_msg(excl).await;
    r.check(
        "专属红包(exclusive_uid≠0) -> PAY_ORDER_MISMATCH",
        e.code == ErrorCode::PayOrderMismatch as i32,
        &e,
    );
    // 被拒绝的消息不占订单:正确内容仍可发送
    let good = c1.send_msg(red_packet_msg("m-5", U2, &rp2, 200)).await;
    r.check(
        "拒绝后订单仍可正常绑定发送",
        good.code == ErrorCode::Ok as i32 && good.seq == 2,
        &good,
    );

    // 5) 转账
    let (s, t1) = pay
        .post(U1, "/transfers", json!({"toUserId": U2, "amount": 500}))
        .await;
    r.check(
        "创建转账 200 且带 payOrderNo",
        s == 200 && t1["payOrderNo"] == format!("TF{}", t1["id"]),
        (&s, &t1),
    );
    let tw = c1.send_msg(transfer_msg("t-0", U3, &t1, 500)).await;
    r.check(
        "转账发给错误收款人 -> PAY_ORDER_MISMATCH",
        tw.code == ErrorCode::PayOrderMismatch as i32,
        &tw,
    );
    let tok = c1.send_msg(transfer_msg("t-1", U2, &t1, 500)).await;
    r.check("真实转账消息被接受", tok.code == ErrorCode::Ok as i32, &tok);
    let tsteal = c3.send_msg(transfer_msg("t-2", U2, &t1, 500)).await;
    r.check(
        "他人盗用转账订单 -> PAY_ORDER_INVALID",
        tsteal.code == ErrorCode::PayOrderInvalid as i32,
        &tsteal,
    );

    println!("\n{} 通过, {} 失败", r.ok, r.bad);
    std::process::exit(if r.bad == 0 { 0 } else { 1 });
}
