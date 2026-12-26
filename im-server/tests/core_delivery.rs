//! core 消息投递集成测试(记录型 Dispatcher)。默认用内存存储;设置 `IM_TEST_PG_URL` 后同一批用例改跑真实 Postgres 实现
//! (每个用例一个独立数据库,见 `tests/common`)。

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use im_server::core::testing::{ManualClock, Pushed, RecordingPusher};
use im_server::core::types::{group_conv_id, single_conv_id};
use im_server::core::{CoreConfig, ImCore, MemoryStore, MessageStore, Session, SystemTarget};
use im_server::proto::msg_content::Content;
use im_server::proto::sync_req::ConvCursor;
use im_server::proto::{
    ChatType, ErrorCode, MsgContent, MsgType, PayEventContent, PushAck, ReadReceiptReq, RecallReq,
    RedPacketContent, SendMsgReq, SyncReq, TextContent,
};

const T0: i64 = 1_800_000_000_000;

struct Env {
    core: Arc<ImCore>,
    disp: Arc<RecordingPusher>,
    clock: Arc<ManualClock>,
    store: Arc<dyn MessageStore>,
}

async fn env_with(cfg: CoreConfig) -> Env {
    let store: Arc<dyn MessageStore> = match common::pg_store().await {
        Some((pg, _)) => pg,
        None => Arc::new(MemoryStore::new()),
    };
    let disp = Arc::new(RecordingPusher::new());
    let clock = Arc::new(ManualClock::new(T0));
    let core = Arc::new(ImCore::new(store.clone(), disp.clone(), clock.clone(), cfg));
    Env {
        core,
        disp,
        clock,
        store,
    }
}

async fn env() -> Env {
    env_with(CoreConfig::default()).await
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

fn cursor(conv: &str, seq: u64) -> SyncReq {
    SyncReq {
        cursors: vec![ConvCursor {
            conv_id: conv.into(),
            local_seq: seq,
        }],
        limit_per_conv: 0,
    }
}

#[tokio::test]
async fn single_chat_persists_pushes_and_syncs_multi_device() {
    let e = env().await;
    let a1 = Session::new(1, "a-phone");
    let ack = e.core.send(&a1, single("c1", 2, "hi")).await;
    assert_eq!(ack.code, ErrorCode::Ok as i32);
    assert_eq!(
        (ack.seq, ack.conv_id.as_str(), ack.duplicated),
        (1, "s:1:2", false)
    );
    assert_ne!(ack.msg_id, 0);

    let pushed = e.disp.take();
    assert_eq!(pushed.len(), 2);
    // 对端全设备推送;发送者仅排除发送设备(其他端多端同步)。
    assert!(pushed.iter().any(
        |p| matches!(p, Pushed::Msg { uid: 2, exclude: None, msg } if msg.seq == 1 && msg.sender_uid == 1)
    ));
    assert!(pushed
        .iter()
        .any(|p| matches!(p, Pushed::Msg { uid: 1, exclude: Some(d), .. } if d == "a-phone")));

    let ack2 = e.core.send(&a1, single("c2", 2, "yo")).await;
    assert_eq!(ack2.seq, 2);
    assert!(ack2.msg_id > ack.msg_id);

    // 发送者另一端(pc,本地游标 0)与对端都能同步到消息。
    let b = Session::new(2, "b-phone");
    let r = e.core.sync(&b, cursor("s:1:2", 0)).await.unwrap();
    assert_eq!(
        r.convs[0].msgs.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(r.convs[0].max_seq, 2);
    let r = e
        .core
        .sync(&Session::new(1, "a-pc"), cursor("s:1:2", 1))
        .await
        .unwrap();
    assert_eq!(r.convs[0].msgs.len(), 1);
    assert_eq!(r.convs[0].msgs[0].seq, 2);
}

#[tokio::test]
async fn duplicate_client_msg_id_returns_first_result_without_repush() {
    let e = env().await;
    let a = Session::new(1, "d");
    let first = e.core.send(&a, single("same", 2, "once")).await;
    e.disp.take();
    // 重发时即使内容被改动,也只返回首次结果。
    let again = e.core.send(&a, single("same", 2, "changed")).await;
    assert!(again.duplicated);
    assert_eq!((again.msg_id, again.seq), (first.msg_id, first.seq));
    assert!(e.disp.take().is_empty());
    assert_eq!(e.store.max_seq("s:1:2").await.unwrap(), 1);
    // 其他发送者可使用相同 client_msg_id。
    let other = e
        .core
        .send(&Session::new(2, "d"), single("same", 1, "x"))
        .await;
    assert!(!other.duplicated);
    assert_eq!(other.seq, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sends_get_contiguous_unique_seq() {
    let e = env().await;
    let mut handles = vec![];
    for t in 0..8u64 {
        let core = e.core.clone();
        handles.push(tokio::spawn(async move {
            let s = Session::new(1 + t % 2, format!("d{t}"));
            let to = if s.uid == 1 { 2 } else { 1 };
            let mut seqs = vec![];
            for i in 0..50 {
                seqs.push(
                    core.send(&s, single(&format!("t{t}-{i}"), to, "m"))
                        .await
                        .seq,
                );
            }
            seqs
        }));
    }
    let mut all: Vec<u64> = vec![];
    for h in handles {
        all.extend(h.await.unwrap());
    }
    all.sort_unstable();
    assert_eq!(all, (1..=400).collect::<Vec<u64>>());
    // 库内消息按 seq 连续。
    let msgs = e.store.range_after("s:1:2", 0, 1000).await.unwrap();
    assert!(msgs.iter().enumerate().all(|(i, m)| m.seq == i as u64 + 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_client_msg_id_inserts_once() {
    let e = env().await;
    let mut hs = vec![];
    for _ in 0..16 {
        let core = e.core.clone();
        hs.push(tokio::spawn(async move {
            core.send(&Session::new(1, "d"), single("race", 2, "x"))
                .await
        }));
    }
    let acks: Vec<_> = futures_join(hs).await;
    assert_eq!(acks.iter().filter(|a| !a.duplicated).count(), 1);
    assert!(acks
        .iter()
        .all(|a| a.seq == 1 && a.msg_id == acks[0].msg_id));
    assert_eq!(e.store.max_seq("s:1:2").await.unwrap(), 1);
}

async fn futures_join<T>(hs: Vec<tokio::task::JoinHandle<T>>) -> Vec<T> {
    let mut v = vec![];
    for h in hs {
        v.push(h.await.unwrap());
    }
    v
}

#[tokio::test]
async fn offline_user_syncs_incrementally_with_pagination() {
    let e = env().await;
    e.disp.set_offline(2);
    let a = Session::new(1, "d");
    for i in 0..5 {
        e.core.send(&a, single(&format!("c{i}"), 2, "m")).await;
    }
    let b = Session::new(2, "b");
    // 本地已有 seq<=1,分页拉取 2..=5,每页 2 条。
    let mut req = cursor("s:1:2", 1);
    req.limit_per_conv = 2;
    let r = e.core.sync(&b, req.clone()).await.unwrap();
    let c = &r.convs[0];
    assert_eq!(c.msgs.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![2, 3]);
    assert!(c.has_more);
    req.cursors[0].local_seq = 3;
    let c = &e.core.sync(&b, req.clone()).await.unwrap().convs[0].clone();
    assert_eq!(c.msgs.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![4, 5]);
    assert!(!c.has_more);
    // 已追平:空。
    req.cursors[0].local_seq = 5;
    let c = &e.core.sync(&b, req).await.unwrap().convs[0].clone();
    assert!(c.msgs.is_empty() && !c.has_more && c.max_seq == 5);
}

#[tokio::test]
async fn empty_cursor_sync_returns_unread_convs_only() {
    let e = env().await;
    e.core
        .send(&Session::new(1, "d"), single("a", 2, "from1"))
        .await;
    e.clock.advance(10);
    e.core
        .send(&Session::new(3, "d"), single("b", 2, "from3"))
        .await;
    let b = Session::new(2, "b");
    let r = e.core.sync(&b, SyncReq::default()).await.unwrap();
    // 最近有消息的会话在前。
    assert_eq!(
        r.convs
            .iter()
            .map(|c| c.conv_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s:2:3", "s:1:2"]
    );
    e.core
        .mark_read(
            &b,
            ReadReceiptReq {
                conv_id: "s:1:2".into(),
                read_seq: 1,
            },
        )
        .await;
    let r = e.core.sync(&b, SyncReq::default()).await.unwrap();
    assert_eq!(r.convs.len(), 1);
    assert_eq!(r.convs[0].conv_id, "s:2:3");
    // 发送者自己的消息不算未读。
    let r = e
        .core
        .sync(&Session::new(1, "x"), SyncReq::default())
        .await
        .unwrap();
    assert!(r.convs.is_empty());
}

#[tokio::test]
async fn group_fanout_membership_and_offline_members() {
    let e = env().await;
    for u in [1, 2, 3] {
        e.store.add_group_member(9, u).await.unwrap();
    }
    e.disp.set_offline(3);
    let a = Session::new(1, "a-phone");
    let ack = e.core.send(&a, group("g1", 9, "hello all")).await;
    assert_eq!((ack.code, ack.seq, ack.conv_id.as_str()), (0, 1, "g:9"));
    let pushed = e.disp.take();
    // 在线成员 1(排除发送设备)、2 收到推送;离线的 3 不记录。
    assert_eq!(pushed.len(), 2);
    assert!(pushed
        .iter()
        .any(|p| matches!(p, Pushed::Msg { uid: 2, .. })));
    // 非成员不能发,也不能同步。
    let outsider = Session::new(7, "d");
    let nack = e.core.send(&outsider, group("g2", 9, "x")).await;
    assert_eq!(nack.code, ErrorCode::NotInConversation as i32);
    let r = e.core.sync(&outsider, cursor("g:9", 0)).await.unwrap();
    assert!(r.convs.is_empty());
    // 离线成员上线后补齐;群内一份时间线。
    let r = e
        .core
        .sync(&Session::new(3, "d"), SyncReq::default())
        .await
        .unwrap();
    assert_eq!(r.convs[0].conv_id, "g:9");
    assert_eq!(r.convs[0].msgs[0].client_msg_id, "g1");
    // 被移出后不再可见。
    e.store.remove_group_member(9, 3).await.unwrap();
    assert!(e
        .core
        .sync(&Session::new(3, "d"), cursor("g:9", 0))
        .await
        .unwrap()
        .convs
        .is_empty());
}

#[tokio::test]
async fn big_group_degrades_to_seq_notify() {
    let e = env_with(CoreConfig {
        big_group_threshold: 3,
        ..Default::default()
    })
    .await;
    for u in 1..=5 {
        e.store.add_group_member(1, u).await.unwrap();
    }
    e.core
        .send(&Session::new(1, "d1"), group("g", 1, "big"))
        .await;
    let pushed = e.disp.take();
    let notifies = pushed
        .iter()
        .filter(|p| matches!(p, Pushed::Notify { .. }))
        .count();
    assert_eq!(notifies, 4);
    // 发送者自己的其他端仍收完整消息。
    assert!(pushed.iter().any(|p| matches!(
        p,
        Pushed::Msg {
            uid: 1,
            exclude: Some(_),
            ..
        }
    )));
    // 之后可通过 sync 拿到消息。
    let r = e
        .core
        .sync(&Session::new(5, "d"), cursor("g:1", 0))
        .await
        .unwrap();
    assert_eq!(r.convs[0].msgs.len(), 1);
}

#[tokio::test]
async fn read_receipts_are_monotonic_clamped_and_pushed() {
    let e = env().await;
    let a = Session::new(1, "a");
    for i in 0..3 {
        e.core.send(&a, single(&format!("c{i}"), 2, "m")).await;
    }
    e.disp.take();
    let b1 = Session::new(2, "b-phone");
    let ack = e
        .core
        .mark_read(
            &b1,
            ReadReceiptReq {
                conv_id: "s:1:2".into(),
                read_seq: 2,
            },
        )
        .await;
    assert_eq!((ack.code, ack.read_seq), (0, 2));
    let pushed = e.disp.take();
    // 本人其他端(排除当前设备)+ 单聊对端。
    assert!(pushed.iter().any(|p| matches!(p,
        Pushed::Read { uid: 2, exclude: Some(d), push } if d == "b-phone" && push.read_seq == 2)));
    assert!(pushed.iter().any(|p| matches!(p,
        Pushed::Read { uid: 1, exclude: None, push } if push.reader_uid == 2)));
    // 回退被忽略,但仍返回 Ack(当前值),不推送。
    let ack = e
        .core
        .mark_read(
            &b1,
            ReadReceiptReq {
                conv_id: "s:1:2".into(),
                read_seq: 1,
            },
        )
        .await;
    assert_eq!(ack.read_seq, 2);
    assert!(e.disp.take().is_empty());
    // 超过 max_seq 截断。
    let ack = e
        .core
        .mark_read(
            &b1,
            ReadReceiptReq {
                conv_id: "s:1:2".into(),
                read_seq: 99,
            },
        )
        .await;
    assert_eq!(ack.read_seq, 3);
    // 非成员。
    let bad = e
        .core
        .mark_read(
            &Session::new(9, "x"),
            ReadReceiptReq {
                conv_id: "s:1:2".into(),
                read_seq: 1,
            },
        )
        .await;
    assert_eq!(bad.code, ErrorCode::NotInConversation as i32);
}

#[tokio::test]
async fn group_read_is_not_broadcast() {
    let e = env().await;
    for u in [1, 2, 3] {
        e.store.add_group_member(5, u).await.unwrap();
    }
    e.core.send(&Session::new(1, "a"), group("g", 5, "m")).await;
    e.disp.take();
    e.core
        .mark_read(
            &Session::new(2, "b"),
            ReadReceiptReq {
                conv_id: "g:5".into(),
                read_seq: 1,
            },
        )
        .await;
    let pushed = e.disp.take();
    assert_eq!(pushed.len(), 1);
    assert!(matches!(&pushed[0], Pushed::Read { uid: 2, .. }));
}

#[tokio::test]
async fn gap_reset_when_cursor_too_old_or_ahead() {
    let e = env_with(CoreConfig {
        retention_ms: 1000,
        default_sync_limit: 2,
        ..Default::default()
    })
    .await;
    let a = Session::new(1, "a");
    for i in 0..4 {
        e.core.send(&a, single(&format!("c{i}"), 2, "m")).await;
    }
    e.clock.advance(5000);
    let r = e
        .core
        .sync(&Session::new(2, "b"), cursor("s:1:2", 1))
        .await
        .unwrap();
    let c = &r.convs[0];
    assert!(c.gap_reset && !c.has_more);
    assert_eq!(c.msgs.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![3, 4]);
    // 本地游标超前服务端。
    let r = e
        .core
        .sync(&Session::new(2, "b"), cursor("s:1:2", 100))
        .await
        .unwrap();
    assert!(r.convs[0].gap_reset);
}

#[tokio::test]
async fn validation_rejects_bad_requests() {
    let e = env().await;
    let a = Session::new(1, "a");
    let code = |ack: im_server::proto::SendMsgAck| ack.code;
    let inv = ErrorCode::InvalidArgument as i32;
    assert_eq!(code(e.core.send(&a, single("", 2, "x")).await), inv);
    assert_eq!(code(e.core.send(&a, single("c", 1, "x")).await), inv); // 给自己
    assert_eq!(code(e.core.send(&a, single("c", 0, "x")).await), inv);
    assert_eq!(code(e.core.send(&a, single("c", 2, "")).await), inv); // 空文本
    let mut mismatch = single("c", 2, "x");
    mismatch.msg_type = MsgType::Image as i32;
    assert_eq!(code(e.core.send(&a, mismatch).await), inv);
    let mut sys = single("c", 2, "x");
    sys.msg_type = MsgType::System as i32;
    assert_eq!(code(e.core.send(&a, sys).await), inv);
    // 无校验器时红包一律拒绝,且不占用 seq。
    let mut rp = single("c", 2, "");
    rp.msg_type = MsgType::RedPacket as i32;
    rp.content = Some(MsgContent {
        content: Some(Content::RedPacket(RedPacketContent::default())),
    });
    assert_eq!(
        code(e.core.send(&a, rp).await),
        ErrorCode::PayOrderInvalid as i32
    );
    assert_eq!(e.store.max_seq("s:1:2").await.unwrap(), 0);
    assert!(e.disp.take().is_empty());
}

#[tokio::test]
async fn system_event_messages_are_idempotent() {
    let e = env().await;
    let content = MsgContent {
        content: Some(Content::PayEvent(PayEventContent {
            biz_id: "rp1".into(),
            ..Default::default()
        })),
    };
    let key = "evt:rp1:CLAIMED:2";
    let r1 = e
        .core
        .post_system(
            SystemTarget::Single(1, 2),
            key,
            MsgType::RedPacketEvent,
            content.clone(),
        )
        .await
        .unwrap();
    let r2 = e
        .core
        .post_system(
            SystemTarget::Single(1, 2),
            key,
            MsgType::RedPacketEvent,
            content,
        )
        .await
        .unwrap();
    assert!(!r1.duplicated && r2.duplicated);
    assert_eq!((r1.seq, r2.seq, r1.msg_id), (1, 1, r2.msg_id));
    assert_eq!(e.store.max_seq("s:1:2").await.unwrap(), 1);
    assert_eq!(e.disp.take().len(), 2); // 只推送一次(双方各一条)
}

#[tokio::test]
async fn push_ack_and_connect_hints() {
    let e = env().await;
    let a = Session::new(1, "a");
    for i in 0..3 {
        e.core.send(&a, single(&format!("c{i}"), 2, "m")).await;
    }
    let b = Session::new(2, "b-phone");
    let acked = e
        .core
        .ack_push(
            &b,
            &PushAck {
                conv_id: "s:1:2".into(),
                seq: 2,
            },
        )
        .await
        .unwrap();
    assert_eq!(acked, 2);
    // 累计确认只增不减,且按设备独立。
    e.core
        .ack_push(
            &b,
            &PushAck {
                conv_id: "s:1:2".into(),
                seq: 1,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        e.store.get_device_ack(2, "b-phone", "s:1:2").await.unwrap(),
        2
    );
    assert_eq!(e.store.get_device_ack(2, "b-pc", "s:1:2").await.unwrap(), 0);
    assert!(e
        .core
        .ack_push(
            &Session::new(9, "x"),
            &PushAck {
                conv_id: "s:1:2".into(),
                seq: 1
            }
        )
        .await
        .is_err());

    let hints = e
        .core
        .connect_hints(&b, &HashMap::from([("s:1:2".to_string(), 1)]))
        .await
        .unwrap();
    assert_eq!((hints.len(), hints[0].max_seq), (1, 3));
    let hints = e
        .core
        .connect_hints(&b, &HashMap::from([("s:1:2".to_string(), 3)]))
        .await
        .unwrap();
    assert!(hints.is_empty());
}

#[test]
fn conv_id_helpers_match_protocol_doc() {
    assert_eq!(single_conv_id(2, 1), "s:1:2");
    assert_eq!(group_conv_id(9), "g:9");
}

mod adapter {
    use std::sync::Mutex;

    use bytes::Bytes;
    use im_server::core::{Pusher, Session, SinkPusher};
    use im_server::gateway::traits::MessageSink;
    use im_server::gateway::{Platform, PushOutcome};
    use im_server::proto::{ChatType, Message};

    #[derive(Default)]
    struct FakeSink(Mutex<Vec<(u64, Option<Platform>)>>);

    impl MessageSink for FakeSink {
        fn push_user(&self, uid: u64, _: Bytes) -> PushOutcome {
            self.0.lock().unwrap().push((uid, None));
            PushOutcome {
                delivered: 1,
                ..Default::default()
            }
        }
        fn push_platform(&self, uid: u64, p: Platform, _: Bytes) -> PushOutcome {
            self.0.lock().unwrap().push((uid, Some(p)));
            PushOutcome {
                delivered: 1,
                ..Default::default()
            }
        }
        fn kick_user(&self, _: u64, _: &str) -> usize {
            0
        }
        fn is_online(&self, _: u64) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn sink_pusher_skips_sender_platform_only() {
        let sink = Arc::new(FakeSink::default());
        let pusher = SinkPusher::new(sink.clone());
        let msg = Message {
            chat_type: ChatType::Single as i32,
            ..Default::default()
        };
        let who = Session::new(1, "d").with_platform(Platform::Mobile);
        assert_eq!(pusher.push_msg(1, Some(&who), &msg).await, 2);
        assert_eq!(
            std::mem::take(&mut *sink.0.lock().unwrap()),
            vec![(1, Some(Platform::Pc)), (1, Some(Platform::Web))]
        );
        assert_eq!(pusher.push_msg(2, None, &msg).await, 1);
        assert_eq!(*sink.0.lock().unwrap(), vec![(2, None)]);
    }

    use std::sync::Arc;
}

#[tokio::test]
async fn recall_rules_push_and_sync_placeholder() {
    let e = env().await;
    let a = Session::new(1, "a");
    let ack = e.core.send(&a, single("r1", 2, "oops")).await;
    let conv = single_conv_id(1, 2);
    e.disp.take();

    // 非发送者不能撤回;不存在的消息;
    let b = Session::new(2, "b");
    let r = e
        .core
        .recall(
            &b,
            RecallReq {
                conv_id: conv.clone(),
                msg_id: ack.msg_id,
            },
        )
        .await;
    assert_eq!(r.code, ErrorCode::RecallForbidden as i32);
    let r = e
        .core
        .recall(
            &a,
            RecallReq {
                conv_id: conv.clone(),
                msg_id: 42,
            },
        )
        .await;
    assert_eq!(r.code, ErrorCode::MsgNotFound as i32);
    // 非会话成员
    let c = Session::new(3, "c");
    let r = e
        .core
        .recall(
            &c,
            RecallReq {
                conv_id: conv.clone(),
                msg_id: ack.msg_id,
            },
        )
        .await;
    assert_eq!(r.code, ErrorCode::NotInConversation as i32);

    // 发送者撤回成功,推给对端和自己的其他设备(排除发送设备),重复撤回幂等且不再推送
    let req = RecallReq {
        conv_id: conv.clone(),
        msg_id: ack.msg_id,
    };
    let r = e.core.recall(&a, req.clone()).await;
    assert_eq!(r.code, ErrorCode::Ok as i32);
    let pushed = e.disp.take();
    assert!(pushed.iter().any(|p| matches!(p, Pushed::Recall { uid: 2, exclude: None, push } if push.seq == 1 && push.operator_uid == 1)));
    assert!(pushed
        .iter()
        .any(|p| matches!(p, Pushed::Recall { uid: 1, exclude: Some(d), .. } if d == "a")));
    assert_eq!(e.core.recall(&a, req).await.code, ErrorCode::Ok as i32);
    assert!(e.disp.take().is_empty());

    // 离线端 sync:seq 占位保留,recalled=true,内容清空
    let resp = e.core.sync(&b, cursor(&conv, 0)).await.unwrap();
    let m = &resp.convs[0].msgs[0];
    assert!(m.recalled && m.seq == 1);
    assert_eq!(m.content.clone().unwrap_or_default().content, None);

    // 超时不可撤回
    let ack2 = e.core.send(&a, single("r2", 2, "late")).await;
    e.clock.advance(120_001);
    let r = e
        .core
        .recall(
            &a,
            RecallReq {
                conv_id: conv.clone(),
                msg_id: ack2.msg_id,
            },
        )
        .await;
    assert_eq!(r.code, ErrorCode::RecallTimeout as i32);
    // 红包/转账消息不可撤回由 e2e(真实 pay-service 绑定)覆盖。
}
