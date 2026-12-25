//! 支付事件消费端:重复/乱序/故障注入下不产生重复消息。

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use im_server::core::payment_events::{
    ConsumeError, ConvResolver, HandleOutcome, PaymentEventConsumer,
};
use im_server::core::testing::{ManualClock, Pushed, RecordingPusher};
use im_server::core::types::{AppendOutcome, ReadAdvance, Uid, UserConv};
use im_server::core::{
    CoreConfig, CoreError, CoreResult, ImCore, MemoryStore, MessageStore, SystemTarget,
};
use im_server::proto::msg_content::Content;
use im_server::proto::pay_event_content::Event;
use im_server::proto::{Message, MsgType};

const T0: i64 = 1_800_000_000_000;

/// 前 `fail_first` 次 append 返回存储错误(模拟落库失败/连接断开)。
struct FlakyStore {
    inner: MemoryStore,
    fail_first: Mutex<usize>,
}

#[async_trait]
impl MessageStore for FlakyStore {
    async fn append(&self, msg: Message) -> CoreResult<AppendOutcome> {
        {
            let mut n = self.fail_first.lock().unwrap();
            if *n > 0 {
                *n -= 1;
                return Err(CoreError::Storage("injected".into()));
            }
        }
        self.inner.append(msg).await
    }
    async fn range_after(&self, c: &str, a: u64, l: u32) -> CoreResult<Vec<Message>> {
        self.inner.range_after(c, a, l).await
    }
    async fn latest(&self, c: &str, l: u32) -> CoreResult<Vec<Message>> {
        self.inner.latest(c, l).await
    }
    async fn max_seq(&self, c: &str) -> CoreResult<u64> {
        self.inner.max_seq(c).await
    }
    async fn advance_read(&self, u: Uid, c: &str, r: u64) -> CoreResult<ReadAdvance> {
        self.inner.advance_read(u, c, r).await
    }
    async fn get_read(&self, u: Uid, c: &str) -> CoreResult<u64> {
        self.inner.get_read(u, c).await
    }
    async fn advance_device_ack(&self, u: Uid, d: &str, c: &str, s: u64) -> CoreResult<u64> {
        self.inner.advance_device_ack(u, d, c, s).await
    }
    async fn get_device_ack(&self, u: Uid, d: &str, c: &str) -> CoreResult<u64> {
        self.inner.get_device_ack(u, d, c).await
    }
    async fn add_group_member(&self, g: u64, u: Uid) -> CoreResult<()> {
        self.inner.add_group_member(g, u).await
    }
    async fn remove_group_member(&self, g: u64, u: Uid) -> CoreResult<()> {
        self.inner.remove_group_member(g, u).await
    }
    async fn group_members(&self, g: u64) -> CoreResult<Vec<Uid>> {
        self.inner.group_members(g).await
    }
    async fn is_group_member(&self, g: u64, u: Uid) -> CoreResult<bool> {
        self.inner.is_group_member(g, u).await
    }
    async fn user_convs(&self, u: Uid) -> CoreResult<Vec<UserConv>> {
        self.inner.user_convs(u).await
    }
}

struct Env {
    consumer: Arc<PaymentEventConsumer>,
    store: Arc<FlakyStore>,
    pusher: Arc<RecordingPusher>,
}

fn env(fail_first: usize) -> Env {
    let store = Arc::new(FlakyStore {
        inner: MemoryStore::new(),
        fail_first: Mutex::new(fail_first),
    });
    let pusher = Arc::new(RecordingPusher::new());
    let core = Arc::new(ImCore::new(
        store.clone(),
        pusher.clone(),
        Arc::new(ManualClock::new(T0)),
        CoreConfig::default(),
    ));
    Env {
        consumer: Arc::new(PaymentEventConsumer::new(core)),
        store,
        pusher,
    }
}

fn transfer_done(event_id: &str, id: u64, from: u64, to: u64) -> Vec<u8> {
    format!(
        r#"{{"event_id":"{event_id}","event_type":"transfer.completed","msg_type":"TRANSFER_EVENT",
        "biz_id":"{id}","event":"CLAIMED","actor_uid":{to},"amount_cent":1000,
        "event_time_ms":{T0},"from_uid":{from},"to_uid":{to},"aggregate_version":2,"unknown":1}}"#
    )
    .into_bytes()
}

async fn stored(e: &Env, conv: &str) -> Vec<Message> {
    e.store.latest(conv, 100).await.unwrap()
}

#[tokio::test]
async fn transfer_event_becomes_system_message_once() {
    let e = env(0);
    let r = e
        .consumer
        .handle(&transfer_done("e1", 7, 1, 2))
        .await
        .unwrap();
    assert!(matches!(r, HandleOutcome::Applied { seq: 1, .. }));
    let msgs = stored(&e, "s:1:2").await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].sender_uid, 0);
    assert_eq!(msgs[0].msg_type, MsgType::TransferEvent as i32);
    match msgs[0].content.as_ref().unwrap().content.as_ref().unwrap() {
        Content::PayEvent(p) => {
            assert_eq!(p.biz_id, "7");
            assert_eq!(p.event, Event::Claimed as i32);
            assert_eq!((p.actor_uid, p.amount_cent), (2, 1000));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn redelivery_produces_no_duplicate_message_or_push() {
    let e = env(0);
    let first = e
        .consumer
        .handle(&transfer_done("e1", 7, 1, 2))
        .await
        .unwrap();
    let pushes_after_first = e.pusher.take().len();
    assert_eq!(pushes_after_first, 2); // 单聊双方各一条
                                       // 消费端"落库后、ack 前"宕机 => 队列重投,甚至 event_id 被重新生成,业务键相同
    for id in ["e1", "e1", "e1-regenerated"] {
        let again = e
            .consumer
            .handle(&transfer_done(id, 7, 1, 2))
            .await
            .unwrap();
        assert!(matches!(again, HandleOutcome::Duplicate { .. }));
    }
    assert_eq!(stored(&e, "s:1:2").await.len(), 1);
    assert!(e.pusher.take().is_empty());
    let HandleOutcome::Applied { msg_id, .. } = first else {
        panic!()
    };
    assert_eq!(stored(&e, "s:1:2").await[0].msg_id, msg_id);
}

#[tokio::test]
async fn concurrent_duplicate_consumption_applies_once() {
    let e = env(0);
    let mut hs = vec![];
    for _ in 0..16 {
        let c = e.consumer.clone();
        hs.push(tokio::spawn(async move {
            c.handle(&transfer_done("e1", 9, 3, 4)).await.unwrap()
        }));
    }
    let mut applied = 0;
    for h in hs {
        if matches!(h.await.unwrap(), HandleOutcome::Applied { .. }) {
            applied += 1;
        }
    }
    assert_eq!(applied, 1);
    assert_eq!(stored(&e, "s:3:4").await.len(), 1);
    let pushes = e.pusher.take();
    assert_eq!(
        pushes
            .iter()
            .filter(|p| matches!(p, Pushed::Msg { .. }))
            .count(),
        2
    );
}

#[tokio::test]
async fn storage_failure_is_retryable_and_redelivery_succeeds_once() {
    let e = env(2); // 前两次落库失败
    for _ in 0..2 {
        let err = e
            .consumer
            .handle(&transfer_done("e1", 7, 1, 2))
            .await
            .unwrap_err();
        assert!(err.is_retryable(), "{err}");
    }
    assert!(stored(&e, "s:1:2").await.is_empty());
    assert!(e
        .consumer
        .handle(&transfer_done("e1", 7, 1, 2))
        .await
        .is_ok());
    assert!(e
        .consumer
        .handle(&transfer_done("e1", 7, 1, 2))
        .await
        .is_ok());
    assert_eq!(stored(&e, "s:1:2").await.len(), 1);
}

#[tokio::test]
async fn out_of_order_events_are_all_kept_with_distinct_keys() {
    let e = env(0);
    let ev = |event: &str, actor: u64| {
        format!(
            r#"{{"event_id":"x","msg_type":"RED_PACKET_EVENT","biz_id":"rp1","event":"{event}",
            "actor_uid":{actor},"conv_id":"g:5","event_time_ms":{T0}}}"#
        )
        .into_bytes()
    };
    // 领完事件先于最后一次领取事件到达;重复到达的领取事件不会多出消息
    e.consumer.handle(&ev("FINISHED", 0)).await.unwrap();
    e.consumer.handle(&ev("CLAIMED", 11)).await.unwrap();
    e.consumer.handle(&ev("CLAIMED", 12)).await.unwrap();
    e.consumer.handle(&ev("CLAIMED", 11)).await.unwrap();
    let msgs = stored(&e, "g:5").await;
    assert_eq!(msgs.len(), 3);
    assert_eq!(
        msgs.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}

#[tokio::test]
async fn same_biz_id_in_different_event_kinds_does_not_collide() {
    let e = env(0);
    let ev = |t: &str| {
        format!(
            r#"{{"event_id":"x","msg_type":"{t}","biz_id":"5","event":"EXPIRED","actor_uid":1,"conv_id":"s:1:2"}}"#
        )
        .into_bytes()
    };
    e.consumer.handle(&ev("TRANSFER_EVENT")).await.unwrap();
    e.consumer.handle(&ev("RED_PACKET_EVENT")).await.unwrap();
    assert_eq!(stored(&e, "s:1:2").await.len(), 2);
}

#[tokio::test]
async fn poison_and_unroutable_events_are_permanent_errors() {
    let e = env(0);
    for bad in [
        &b"not json"[..],
        br#"{"event_id":"x","msg_type":"BOGUS","biz_id":"1","event":"CLAIMED"}"#,
        br#"{"event_id":"x","msg_type":"TRANSFER_EVENT","biz_id":"1","event":"NOPE"}"#,
    ] {
        let err = e.consumer.handle(bad).await.unwrap_err();
        assert!(matches!(err, ConsumeError::Malformed(_)) && !err.is_retryable());
    }
    let no_route =
        br#"{"event_id":"x","msg_type":"RED_PACKET_EVENT","biz_id":"1","event":"CLAIMED"}"#;
    let err = e.consumer.handle(no_route).await.unwrap_err();
    assert!(matches!(err, ConsumeError::Unroutable(_)) && !err.is_retryable());
}

#[tokio::test]
async fn resolver_routes_events_without_conversation() {
    struct R;
    #[async_trait]
    impl ConvResolver for R {
        async fn resolve(&self, _: MsgType, biz: &str) -> Option<(SystemTarget, String)> {
            (biz == "rp9").then(|| (SystemTarget::Group(8), "123".to_string()))
        }
    }
    let e = env(0);
    let consumer = PaymentEventConsumer::new(Arc::new(ImCore::new(
        e.store.clone(),
        e.pusher.clone(),
        Arc::new(ManualClock::new(T0)),
        CoreConfig::default(),
    )))
    .with_resolver(Arc::new(R));
    let p = br#"{"event_id":"x","msg_type":"RED_PACKET_EVENT","biz_id":"rp9","event":"EXPIRED","actor_uid":1,"amount_cent":50}"#;
    consumer.handle(p).await.unwrap();
    let m = &stored(&e, "g:8").await[0];
    match m.content.as_ref().unwrap().content.as_ref().unwrap() {
        Content::PayEvent(p) => assert_eq!(p.ref_msg_id, "123"),
        other => panic!("unexpected {other:?}"),
    }
}
