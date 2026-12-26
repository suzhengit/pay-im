//! 存储抽象。首版 Postgres,大规模时可换 Scylla(见架构文档 §4.1/§11)。
//!
//! 约定:
//! - `append` 必须原子地完成 去重 + 会话内 seq 分配 + 落库 + 会话索引更新;
//!   同一会话内 seq 严格连续递增、无空洞。
//! - 去重键 `(sender_uid, client_msg_id)` 全局唯一。

use async_trait::async_trait;

use super::error::{CoreError, CoreResult};
use super::types::{AppendOutcome, ReadAdvance, Uid, UserConv};
use crate::proto::Message;

#[async_trait]
pub trait MessageStore: Send + Sync {
    /// 写入消息。`msg.seq` 被忽略并由存储分配。单聊会同时为双方建立会话索引,
    /// 发送者(非 0)的已读游标自动推进到该消息。
    async fn append(&self, msg: Message) -> CoreResult<AppendOutcome>;

    /// 按去重键 `(sender_uid, client_msg_id)` 查已写入的消息。发送链路在调用支付校验前先查它,
    /// 使得"绑定成功但入库失败"后的重发直接返回首次结果,不会再次绑定支付单。
    /// 默认实现返回 `None`(不做预检,仍由 `append` 原子去重)。
    async fn find_by_client_msg_id(
        &self,
        _sender_uid: Uid,
        _client_msg_id: &str,
    ) -> CoreResult<Option<Message>> {
        Ok(None)
    }

    /// `seq > after_seq` 的消息,按 seq 升序,最多 `limit` 条。
    async fn range_after(
        &self,
        conv_id: &str,
        after_seq: u64,
        limit: u32,
    ) -> CoreResult<Vec<Message>>;

    /// 最近 `limit` 条,按 seq 升序返回。
    async fn latest(&self, conv_id: &str, limit: u32) -> CoreResult<Vec<Message>>;

    /// 按 msg_id 取会话内的一条消息(撤回用)。默认不支持。
    async fn get_message(&self, _conv_id: &str, _msg_id: u64) -> CoreResult<Option<Message>> {
        Err(CoreError::Internal("get_message not supported".into()))
    }

    /// 标记撤回:`recalled=true` 并清空内容,seq 不变。幂等。返回 false 表示消息不存在。
    async fn mark_recalled(&self, _conv_id: &str, _msg_id: u64) -> CoreResult<bool> {
        Err(CoreError::Internal("mark_recalled not supported".into()))
    }

    /// 会话当前最大 seq,无消息为 0。
    async fn max_seq(&self, conv_id: &str) -> CoreResult<u64>;

    /// 已读游标单调推进(调用方负责不超过 max_seq)。
    async fn advance_read(&self, uid: Uid, conv_id: &str, read_seq: u64)
        -> CoreResult<ReadAdvance>;

    async fn get_read(&self, uid: Uid, conv_id: &str) -> CoreResult<u64>;

    /// 设备级累计确认游标(PushAck),单调推进,返回推进后的值。
    async fn advance_device_ack(
        &self,
        uid: Uid,
        device_id: &str,
        conv_id: &str,
        seq: u64,
    ) -> CoreResult<u64>;

    async fn get_device_ack(&self, uid: Uid, device_id: &str, conv_id: &str) -> CoreResult<u64>;

    /// 加入群(幂等)。群成员的事实来源是账号/群服务,这里是 IM 层的同步副本。
    async fn add_group_member(&self, group_id: u64, uid: Uid) -> CoreResult<()>;
    async fn remove_group_member(&self, group_id: u64, uid: Uid) -> CoreResult<()>;
    async fn group_members(&self, group_id: u64) -> CoreResult<Vec<Uid>>;
    async fn is_group_member(&self, group_id: u64, uid: Uid) -> CoreResult<bool>;

    /// 用户参与的全部会话摘要。
    async fn user_convs(&self, uid: Uid) -> CoreResult<Vec<UserConv>>;
}
