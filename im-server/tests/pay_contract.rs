//! 契约测试:`HttpPayVerifier` 与 docs/internal-api.md §2(支付单绑定)逐字段一致。
//! 直接读取文档里 `<!-- example:NAME -->` 标记后的 JSON 代码块作为期望值,文档改了测试就会失败。
//! 对端是进程内的假 pay-service(真实 HTTP),它按文档示例返回响应。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use im_server::core::{CoreError, HttpPayVerifier, PayOrderVerifier};
use im_server::proto::msg_content::Content;
use im_server::proto::red_packet_content::Kind;
use im_server::proto::{MsgContent, MsgType, RedPacketContent, TransferContent};
use serde_json::Value;

const KEY: &str = "pay-internal-key-0123456789";

/// 取文档里 `<!-- example:name -->` 之后第一个 ```json 代码块。
fn doc_example(name: &str) -> Value {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../docs/internal-api.md"
    ))
    .expect("read docs/internal-api.md");
    let marker = format!("<!-- example:{name} -->");
    let at = doc
        .find(&marker)
        .unwrap_or_else(|| panic!("example {name} not found in docs"));
    let rest = &doc[at + marker.len()..];
    let start = rest.find("```json\n").expect("json block") + "```json\n".len();
    let end = rest[start..].find("```").expect("block end");
    serde_json::from_str(&rest[start..start + end]).expect("valid json example")
}

#[derive(Default)]
struct Fake {
    /// (订单号, 请求头密钥是否正确, 请求体)
    seen: Mutex<Vec<(String, bool, Value)>>,
    /// 要返回的(状态码, 响应体)。
    reply: Mutex<Option<(u16, Value)>>,
}

async fn handler(
    State(f): State<Arc<Fake>>,
    Path(no): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let key_ok = headers.get("x-internal-key").and_then(|v| v.to_str().ok()) == Some(KEY);
    f.seen.lock().unwrap().push((no, key_ok, body));
    let (s, b) = f.reply.lock().unwrap().clone().expect("reply configured");
    (StatusCode::from_u16(s).unwrap(), Json(b))
}

async fn start(reply: (u16, Value)) -> (Arc<Fake>, HttpPayVerifier) {
    let f = Arc::new(Fake::default());
    *f.reply.lock().unwrap() = Some(reply);
    let app = Router::new()
        .route("/internal/v1/orders/:no/bind", post(handler))
        .with_state(f.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let v = HttpPayVerifier::new(&url, KEY, Duration::from_secs(2)).unwrap();
    (f, v)
}

fn red_packet() -> MsgContent {
    MsgContent {
        content: Some(Content::RedPacket(RedPacketContent {
            red_packet_id: "42".into(),
            pay_order_no: "RP42".into(),
            kind: Kind::Random as i32,
            greeting: "hi".into(),
            total_count: 5,
            total_amount_cent: 1000,
            currency: "CNY".into(),
            exclusive_uid: 0,
            expire_at_ms: 1_900_000_000_000,
        })),
    }
}

fn transfer() -> MsgContent {
    MsgContent {
        content: Some(Content::Transfer(TransferContent {
            transfer_id: "7".into(),
            pay_order_no: "TF7".into(),
            amount_cent: 500,
            currency: "CNY".into(),
            remark: String::new(),
            to_uid: 1002,
            expire_at_ms: 1_900_000_000_000,
        })),
    }
}

#[tokio::test]
async fn red_packet_request_matches_doc_example_and_response_parses() {
    let (f, v) = start((200, doc_example("bind-response-red-packet"))).await;
    let req = doc_example("bind-request-red-packet");
    let msg_id = req["msg_id"].as_u64().unwrap();
    v.verify_and_bind(
        req["sender_uid"].as_u64().unwrap(),
        msg_id,
        req["conv_id"].as_str().unwrap(),
        MsgType::RedPacket,
        &red_packet(),
    )
    .await
    .expect("doc response must be accepted");
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let (no, key_ok, body) = &seen[0];
    assert_eq!(no, "RP42");
    assert!(key_ok, "X-Internal-Key must be sent");
    // 逐字段(含字段集合)与文档示例一致。
    assert_eq!(body, &req);
}

#[tokio::test]
async fn transfer_request_matches_doc_example() {
    let req = doc_example("bind-request-transfer");
    let msg_id = req["msg_id"].as_u64().unwrap();
    let mut resp = doc_example("bind-response-red-packet");
    resp["order_no"] = "TF7".into();
    resp["msg_type"] = "TRANSFER".into();
    resp["biz_id"] = "7".into();
    resp["msg_id"] = msg_id.into();
    let (f, v) = start((200, resp)).await;
    v.verify_and_bind(
        req["sender_uid"].as_u64().unwrap(),
        msg_id,
        req["conv_id"].as_str().unwrap(),
        MsgType::Transfer,
        &transfer(),
    )
    .await
    .unwrap();
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen[0].0, "TF7");
    assert_eq!(seen[0].2, req);
}

#[tokio::test]
async fn already_bound_is_success() {
    let req = doc_example("bind-request-red-packet");
    let mut resp = doc_example("bind-response-red-packet");
    resp["status"] = "ALREADY_BOUND".into();
    let (_f, v) = start((200, resp)).await;
    v.verify_and_bind(
        1001,
        req["msg_id"].as_u64().unwrap(),
        "g:123",
        MsgType::RedPacket,
        &red_packet(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn doc_error_example_maps_to_mismatch_and_status_table_holds() {
    let err = doc_example("bind-error-mismatch");
    let req = doc_example("bind-request-red-packet");
    let msg_id = req["msg_id"].as_u64().unwrap();
    // (状态码, code, 期望分类)
    let cases: [(u16, &str, &str); 6] = [
        (422, "PAY_ORDER_MISMATCH", "mismatch"),
        (404, "PAY_ORDER_INVALID", "invalid"),
        (409, "PAY_ORDER_INVALID", "invalid"),
        (403, "FORBIDDEN", "internal"),
        (400, "BAD_REQUEST", "internal"),
        (503, "", "internal"),
    ];
    for (status, code, want) in cases {
        let mut body = err.clone();
        body["code"] = code.into();
        let (_f, v) = start((status, body)).await;
        let got = v
            .verify_and_bind(1001, msg_id, "g:123", MsgType::RedPacket, &red_packet())
            .await
            .unwrap_err();
        let kind = match got {
            CoreError::PayOrderMismatch(_) => "mismatch",
            CoreError::PayOrderInvalid(_) => "invalid",
            CoreError::Internal(_) => "internal",
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(kind, want, "status {status} code {code:?}");
    }
    // 文档里的错误示例本身:422 + PAY_ORDER_MISMATCH。
    assert_eq!(err["code"], "PAY_ORDER_MISMATCH");
}

#[tokio::test]
async fn malformed_or_foreign_success_body_is_internal_error() {
    let req = doc_example("bind-request-red-packet");
    let msg_id = req["msg_id"].as_u64().unwrap();
    let mut wrong_id = doc_example("bind-response-red-packet");
    wrong_id["msg_id"] = (msg_id + 1).into();
    let mut wrong_status = doc_example("bind-response-red-packet");
    wrong_status["status"] = "WHATEVER".into();
    for body in [
        wrong_id,
        wrong_status,
        serde_json::json!({}),
        serde_json::json!("ok"),
    ] {
        let (_f, v) = start((200, body.clone())).await;
        let got = v
            .verify_and_bind(1001, msg_id, "g:123", MsgType::RedPacket, &red_packet())
            .await;
        assert!(
            matches!(got, Err(CoreError::Internal(_))),
            "{body}: {got:?}"
        );
    }
}
