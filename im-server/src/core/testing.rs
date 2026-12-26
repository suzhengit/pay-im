//! 测试辅助:记录推送的 Pusher、可手动拨动的时钟。集成测试与 gateway 联调可复用。

use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;

use async_trait::async_trait;

use super::clock::Clock;
use super::pusher::Pusher;
use super::service::Session;
use super::types::Uid;
use crate::proto::{Message, ReadReceiptPush, RecallPush, SeqNotify};

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Pushed {
    Msg {
        uid: Uid,
        exclude: Option<String>,
        msg: Message,
    },
    Read {
        uid: Uid,
        exclude: Option<String>,
        push: ReadReceiptPush,
    },
    Notify {
        uid: Uid,
        notify: SeqNotify,
    },
    Recall {
        uid: Uid,
        exclude: Option<String>,
        push: RecallPush,
    },
}

/// 记录所有推送;被 `set_offline` 的用户视为不在线(不记录,返回 0)。
#[derive(Default)]
pub struct RecordingPusher {
    events: Mutex<Vec<Pushed>>,
    offline: Mutex<HashSet<Uid>>,
}

impl RecordingPusher {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_offline(&self, uid: Uid) {
        self.offline.lock().unwrap().insert(uid);
    }
    pub fn set_online(&self, uid: Uid) {
        self.offline.lock().unwrap().remove(&uid);
    }
    pub fn take(&self) -> Vec<Pushed> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    fn record(&self, uid: Uid, p: Pushed) -> usize {
        if self.offline.lock().unwrap().contains(&uid) {
            return 0;
        }
        self.events.lock().unwrap().push(p);
        1
    }
}

#[async_trait]
impl Pusher for RecordingPusher {
    async fn push_msg(&self, uid: Uid, exclude: Option<&Session>, msg: &Message) -> usize {
        self.record(
            uid,
            Pushed::Msg {
                uid,
                exclude: exclude.map(|s| s.device_id.clone()),
                msg: msg.clone(),
            },
        )
    }
    async fn push_read(
        &self,
        uid: Uid,
        exclude: Option<&Session>,
        push: &ReadReceiptPush,
    ) -> usize {
        self.record(
            uid,
            Pushed::Read {
                uid,
                exclude: exclude.map(|s| s.device_id.clone()),
                push: push.clone(),
            },
        )
    }
    async fn push_recall(&self, uid: Uid, exclude: Option<&Session>, push: &RecallPush) -> usize {
        self.record(
            uid,
            Pushed::Recall {
                uid,
                exclude: exclude.map(|s| s.device_id.clone()),
                push: push.clone(),
            },
        )
    }
    async fn push_seq_notify(&self, uid: Uid, notify: &SeqNotify) -> usize {
        self.record(
            uid,
            Pushed::Notify {
                uid,
                notify: notify.clone(),
            },
        )
    }
}

/// 手动时钟。
pub struct ManualClock(AtomicI64);

impl ManualClock {
    pub fn new(start_ms: i64) -> Self {
        Self(AtomicI64::new(start_ms))
    }
    pub fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}
