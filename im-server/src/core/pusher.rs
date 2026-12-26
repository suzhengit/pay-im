//! 在线推送接口(core -> 连接)。由 `adapter::SinkPusher` 经 gateway 的 `MessageSink` 实现;core 只依赖该 trait。
//!
//! 推送是尽力而为:返回值为实际送达的连接数(0 = 对方不在线或推送失败)。
//! 消息已先落库,丢失的推送由客户端按 seq 缺口检测 + `SyncReq` 补偿。

use async_trait::async_trait;

use super::service::Session;
use super::types::Uid;
use crate::proto::{Message, ReadReceiptPush, RecallPush, SeqNotify};

#[async_trait]
pub trait Pusher: Send + Sync {
    /// 向 `uid` 的所有在线设备推送新消息;`exclude` 指定的那个设备不推送(发送端自身,它走 SendMsgAck)。
    async fn push_msg(&self, uid: Uid, exclude: Option<&Session>, msg: &Message) -> usize;

    /// 推送已读回执。
    async fn push_read(&self, uid: Uid, exclude: Option<&Session>, push: &ReadReceiptPush)
        -> usize;

    /// 推送撤回通知。默认丢弃(离线成员经 sync 得到 `recalled=true` 的占位消息)。
    async fn push_recall(
        &self,
        _uid: Uid,
        _exclude: Option<&Session>,
        _push: &RecallPush,
    ) -> usize {
        0
    }

    /// 轻量通知(大群降级路径):只告知最新 seq,由客户端自行 sync。
    async fn push_seq_notify(&self, uid: Uid, notify: &SeqNotify) -> usize;
}

/// 丢弃所有推送的实现(无网关时使用)。
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopPusher;

#[async_trait]
impl Pusher for NoopPusher {
    async fn push_msg(&self, _: Uid, _: Option<&Session>, _: &Message) -> usize {
        0
    }
    async fn push_read(&self, _: Uid, _: Option<&Session>, _: &ReadReceiptPush) -> usize {
        0
    }
    async fn push_seq_notify(&self, _: Uid, _: &SeqNotify) -> usize {
        0
    }
}
