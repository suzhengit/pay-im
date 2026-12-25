//! 安全回归测试(任务 3.3,见 docs/security-review.md)。
//!
//! 覆盖:IM 侧伪造 sender、越权读/写会话、客户端冒充系统消息、媒体 URL 注入、
//! 同步放大、幂等键跨用户隔离、支付单校验收到的发送者身份。

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use im_server::core::service::MAX_SYNC_CURSORS;
use im_server::core::testing::{ManualClock, Pushed, RecordingPusher};
use im_server::core::types::Uid;
use im_server::core::{
    CoreConfig, CoreError, CoreResult, ImCore, MemoryStore, MessageStore, PayOrderVerifier, Session,
};
use im_server::proto::msg_content::Content;
use im_server::proto::sync_req::ConvCursor;
use im_server::proto::{
    ChatType, ErrorCode, MediaContent, MsgContent, MsgType, PayEventContent, PushAck,
    ReadReceiptReq, RedPacketContent, SendMsgReq, SyncReq, TextContent, TransferContent,
};

struct Env {
    core: Arc<ImCore>,
    disp: Arc<RecordingPusher>,
    store: Arc<MemoryStore>,
}

fn env_with_verifier(v: Option<Arc<dyn PayOrderVerifier>>) -> Env {
    let store = Arc::new(MemoryStore::new());
    let disp = Arc::new(RecordingPusher::new());
    let clock = Arc::new(ManualClock::new(1_800_000_000_000));
    let mut core = ImCore::new(store.clone(), disp.clone(), clock, CoreConfig::default());
    if let Some(v) = v {
        core = core.with_pay_verifier(v);
    }
    Env {
        core: Arc::new(core),
        disp,
        store,
    }
}

fn env() -> Env {
    env_with_verifier(None)
}

fn text_content(s: &str) -> Option<MsgContent> {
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
        content: text_content(s),
        ..Default::default()
    }
}

fn group(cid: &str, g: u64, s: &str) -> SendMsgReq {
    SendMsgReq {
        client_msg_id: cid.into(),
        chat_type: ChatType::Group as i32,
        group_id: g,
        msg_type: MsgType::Text as i32,
        content: text_content(s),
        ..Default::default()
    }
}

fn cursor(conv: &str, seq: u64) -> SyncReq {
    SyncReq {
        cursors: vec![ConvCursor {
            conv_id: conv.into(),
            local_seq: seq,
        }],
        limit_per_conv: 0,
    }
}

fn media(url: &str, thumb: &str) -> Option<MsgContent> {
    Some(MsgContent {
        content: Some(Content::Media(MediaContent {
            url: url.into(),
            thumb_url: thumb.into(),
            ..Default::default()
        })),
    })
}

// ------------------------------------------------------------ IM-01 伪造 sender

#[tokio::test]
async fn sender_is_always_the_authenticated_uid() {
    let e = env();
    // SendMsgReq 里没有任何 sender 字段;落库与推送的 sender_uid 只能来自 Session。
    let mallory = Session::new(3, "m");
    let ack = e.core.send(&mallory, single("c1", 2, "hi")).await;
    assert_eq!(ack.code, ErrorCode::Ok as i32);
    // 会话 id 由 (调用者, 对端) 推出:mallory 无法往 s:1:2 里写消息冒充 uid=1。
    assert_eq!(ack.conv_id, "s:2:3");
    let pushed = e.disp.take();
    assert!(!pushed.is_empty());
    for p in pushed {
        if let Pushed::Msg { msg, .. } = p {
            assert_eq!(msg.sender_uid, 3);
            assert_ne!(msg.sender_uid, 1);
        }
    }
    let stored = e.store.latest("s:2:3", 10).await.unwrap();
    assert!(stored.iter().all(|m| m.sender_uid == 3));
    // s:1:2 没有被写入。
    assert_eq!(e.store.max_seq("s:1:2").await.unwrap(), 0);
}

#[tokio::test]
async fn client_cannot_forge_system_or_event_messages() {
    let e = env();
    let a = Session::new(1, "a");
    let inv = ErrorCode::InvalidArgument as i32;
    let ev = Some(MsgContent {
        content: Some(Content::PayEvent(PayEventContent {
            biz_id: "rp1".into(),
            ..Default::default()
        })),
    });
    for t in [MsgType::RedPacketEvent, MsgType::TransferEvent] {
        let mut r = single("ev", 2, "");
        r.msg_type = t as i32;
        r.content = ev.clone();
        assert_eq!(e.core.send(&a, r).await.code, inv, "{t:?}");
    }
    let mut sys = single("sys", 2, "");
    sys.msg_type = MsgType::System as i32;
    sys.content = Some(MsgContent {
        content: Some(Content::System(Default::default())),
    });
    assert_eq!(e.core.send(&a, sys).await.code, inv);
    assert_eq!(e.store.max_seq("s:1:2").await.unwrap(), 0);
}

// ------------------------------------------------------------ IM-02 越权访问会话

#[tokio::test]
async fn outsider_cannot_read_ack_or_mark_read_others_conversations() {
    let e = env();
    let a = Session::new(1, "a");
    e.core.send(&a, single("c1", 2, "secret")).await;
    e.store.add_group_member(9, 1).await.unwrap();
    e.store.add_group_member(9, 2).await.unwrap();
    e.core.send(&a, group("g1", 9, "group secret")).await;
    e.disp.take();

    let eve = Session::new(7, "e");
    // 同步别人的单聊/群聊:游标被忽略,没有任何内容。
    for conv in ["s:1:2", "g:9"] {
        let r = e.core.sync(&eve, cursor(conv, 0)).await.unwrap();
        assert!(r.convs.is_empty(), "{conv} leaked");
    }
    // 空游标同步只返回自己的会话。
    let r = e.core.sync(&eve, SyncReq::default()).await.unwrap();
    assert!(r.convs.is_empty());
    // 已读/PushAck 对非成员无效且不改变他人状态、不给对端推送。
    for conv in ["s:1:2", "g:9"] {
        let ack = e
            .core
            .mark_read(
                &eve,
                ReadReceiptReq {
                    conv_id: conv.into(),
                    read_seq: 1,
                },
            )
            .await;
        assert_eq!(ack.code, ErrorCode::NotInConversation as i32, "{conv}");
        assert!(e
            .core
            .ack_push(
                &eve,
                &PushAck {
                    conv_id: conv.into(),
                    seq: 1,
                }
            )
            .await
            .is_err());
    }
    assert!(e.disp.take().is_empty());
    // 非成员不能往群里或他人单聊里发。
    let nack = e.core.send(&eve, group("x", 9, "spam")).await;
    assert_eq!(nack.code, ErrorCode::NotInConversation as i32);
    // 单聊是 (调用者, 对端) 的会话,无法写入 1-2 之间。
    let ack = e.core.send(&eve, single("y", 2, "hi")).await;
    assert_eq!(ack.conv_id, "s:2:7");
    assert_eq!(e.store.max_seq("s:1:2").await.unwrap(), 1);
}

#[tokio::test]
async fn removed_group_member_loses_access() {
    let e = env();
    e.store.add_group_member(5, 1).await.unwrap();
    e.store.add_group_member(5, 2).await.unwrap();
    let a = Session::new(1, "a");
    e.core.send(&a, group("g1", 5, "x")).await;
    let b = Session::new(2, "b");
    assert_eq!(
        e.core.sync(&b, cursor("g:5", 0)).await.unwrap().convs.len(),
        1
    );
    e.store.remove_group_member(5, 2).await.unwrap();
    assert!(e
        .core
        .sync(&b, cursor("g:5", 0))
        .await
        .unwrap()
        .convs
        .is_empty());
    assert_eq!(
        e.core.send(&b, group("g2", 5, "x")).await.code,
        ErrorCode::NotInConversation as i32
    );
}

#[tokio::test]
async fn non_canonical_conv_ids_are_rejected() {
    let e = env();
    let a = Session::new(1, "a");
    e.core.send(&a, single("c1", 2, "x")).await;
    // 带前导零、顺序颠倒、带多余分段的 conv_id 都不能当作成员会话。
    let b = Session::new(2, "b");
    for conv in [
        "s:2:1", "s:01:2", "s:1:2:3", "S:1:2", "s:1:+2", " s:1:2", "s:1:2 ",
    ] {
        let r = e.core.sync(&b, cursor(conv, 0)).await.unwrap();
        assert!(r.convs.is_empty(), "{conv:?}");
    }
}

// ------------------------------------------------------------ IM-03 幂等键隔离

#[tokio::test]
async fn client_msg_id_dedup_is_scoped_per_sender() {
    let e = env();
    let a = Session::new(1, "a");
    let first = e.core.send(&a, single("same-id", 2, "from alice")).await;
    // 另一个用户拿同一个 client_msg_id:既不能读到 alice 的消息,也不能因撞键发送失败。
    let m = Session::new(3, "m");
    let other = e.core.send(&m, single("same-id", 4, "from mallory")).await;
    assert_eq!(other.code, ErrorCode::Ok as i32);
    assert!(!other.duplicated);
    assert_ne!(other.msg_id, first.msg_id);
    assert_eq!(other.conv_id, "s:3:4");
}

// ------------------------------------------------------------ IM-04 内容注入/放大

#[tokio::test]
async fn media_urls_must_be_http_or_https() {
    let e = env();
    let a = Session::new(1, "a");
    let inv = ErrorCode::InvalidArgument as i32;
    let bad = [
        "javascript:alert(1)",
        "data:text/html;base64,PHNjcmlwdD4=",
        "file:///etc/passwd",
        "//evil.example/x.png",
        "ftp://x/y",
        "https://ok.example/a b.png",
        "https://ok.example/\u{0}",
    ];
    for (i, u) in bad.iter().enumerate() {
        let mut r = single(&format!("m{i}"), 2, "");
        r.msg_type = MsgType::Image as i32;
        r.content = media(u, "");
        assert_eq!(e.core.send(&a, r).await.code, inv, "{u}");
    }
    // 缩略图同样检查。
    let mut r = single("t", 2, "");
    r.msg_type = MsgType::Image as i32;
    r.content = media("https://cdn.example/a.png", "javascript:alert(1)");
    assert_eq!(e.core.send(&a, r).await.code, inv);
    // 超长 URL。
    let mut r = single("long", 2, "");
    r.msg_type = MsgType::Image as i32;
    r.content = media(&format!("https://cdn.example/{}", "a".repeat(3000)), "");
    assert_eq!(e.core.send(&a, r).await.code, inv);
    // 合法 URL 通过。
    let mut r = single("ok", 2, "");
    r.msg_type = MsgType::Image as i32;
    r.content = media("https://cdn.example/a.png", "http://cdn.example/t.png");
    assert_eq!(e.core.send(&a, r).await.code, ErrorCode::Ok as i32);
}

#[tokio::test]
async fn sync_rejects_cursor_amplification() {
    let e = env();
    let a = Session::new(1, "a");
    let cursors = (0..=MAX_SYNC_CURSORS)
        .map(|i| ConvCursor {
            conv_id: format!("g:{}", i + 1),
            local_seq: 0,
        })
        .collect::<Vec<_>>();
    let err = e
        .core
        .sync(
            &a,
            SyncReq {
                cursors,
                limit_per_conv: 0,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidArgument(_)), "{err:?}");
    // 上限以内正常。
    let ok = (0..MAX_SYNC_CURSORS)
        .map(|i| ConvCursor {
            conv_id: format!("g:{}", i + 1),
            local_seq: 0,
        })
        .collect::<Vec<_>>();
    assert!(e
        .core
        .sync(
            &a,
            SyncReq {
                cursors: ok,
                limit_per_conv: 0,
            }
        )
        .await
        .is_ok());
}

#[tokio::test]
async fn sync_limit_is_clamped() {
    let e = env();
    let a = Session::new(1, "a");
    for i in 0..30 {
        e.core.send(&a, single(&format!("c{i}"), 2, "m")).await;
    }
    let mut req = cursor("s:1:2", 0);
    req.limit_per_conv = u32::MAX;
    let r = e.core.sync(&Session::new(2, "b"), req).await.unwrap();
    assert!(r.convs[0].msgs.len() <= CoreConfig::default().max_sync_limit as usize);
}

// ------------------------------------------------------------ IM-05 支付单校验

struct RecordingVerifier {
    seen: Mutex<Vec<(Uid, MsgType)>>,
    reject: bool,
}

#[async_trait]
impl PayOrderVerifier for RecordingVerifier {
    async fn verify_and_bind(
        &self,
        sender_uid: Uid,
        _msg_id: u64,
        _conv_id: &str,
        msg_type: MsgType,
        _content: &MsgContent,
    ) -> CoreResult<()> {
        self.seen.lock().unwrap().push((sender_uid, msg_type));
        if self.reject {
            Err(CoreError::PayOrderMismatch("order not owned".into()))
        } else {
            Ok(())
        }
    }
}

fn red_packet_req(cid: &str, to: u64) -> SendMsgReq {
    let mut r = single(cid, to, "");
    r.msg_type = MsgType::RedPacket as i32;
    r.content = Some(MsgContent {
        content: Some(Content::RedPacket(RedPacketContent {
            red_packet_id: "1".into(),
            pay_order_no: "po-1".into(),
            ..Default::default()
        })),
    });
    r
}

#[tokio::test]
async fn pay_verifier_sees_authenticated_sender_and_rejection_blocks_delivery() {
    let v = Arc::new(RecordingVerifier {
        seen: Mutex::new(vec![]),
        reject: true,
    });
    let e = env_with_verifier(Some(v.clone()));
    let mallory = Session::new(3, "m");
    // 别人的支付单:校验器拒绝 -> 不落库、不推送、不占 seq。
    let ack = e.core.send(&mallory, red_packet_req("rp1", 2)).await;
    assert_eq!(ack.code, ErrorCode::PayOrderMismatch as i32);
    assert_eq!(*v.seen.lock().unwrap(), vec![(3, MsgType::RedPacket)]);
    assert_eq!(e.store.max_seq("s:2:3").await.unwrap(), 0);
    assert!(e.disp.take().is_empty());
}

#[tokio::test]
async fn transfer_in_group_is_rejected_and_never_reaches_verifier() {
    let v = Arc::new(RecordingVerifier {
        seen: Mutex::new(vec![]),
        reject: false,
    });
    let e = env_with_verifier(Some(v.clone()));
    e.store.add_group_member(9, 1).await.unwrap();
    let mut r = group("t1", 9, "");
    r.msg_type = MsgType::Transfer as i32;
    r.content = Some(MsgContent {
        content: Some(Content::Transfer(TransferContent::default())),
    });
    let ack = e.core.send(&Session::new(1, "a"), r).await;
    assert_eq!(ack.code, ErrorCode::InvalidArgument as i32);
    assert!(v.seen.lock().unwrap().is_empty());
}
