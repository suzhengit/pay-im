//! 好友与群元数据存储(最小实现)。群成员本身由 [`super::store::MessageStore`] 维护
//! (消息链路的成员校验也读它),这里只管好友关系与群的名称/群主/入群方式。

use async_trait::async_trait;

use super::error::CoreResult;
use super::types::Uid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupInfo {
    pub group_id: u64,
    pub name: String,
    pub owner_uid: Uid,
    /// `true` 时任何登录用户可自行加入;默认只能由群成员邀请。
    pub open_join: bool,
    pub created_at_ms: i64,
}

#[async_trait]
pub trait SocialStore: Send + Sync {
    /// 建立双向好友关系(幂等)。返回 `true` 表示新建立。调用方保证 `a != b` 且都非 0。
    async fn add_friend(&self, a: Uid, b: Uid, now_ms: i64) -> CoreResult<bool>;

    /// `uid` 的好友,按 uid 升序。
    async fn friends(&self, uid: Uid) -> CoreResult<Vec<Uid>>;

    /// 新建群,返回带分配 `group_id` 的信息。不写成员(由调用方通过 `MessageStore::add_group_member` 加入)。
    async fn create_group(
        &self,
        owner: Uid,
        name: &str,
        open_join: bool,
        now_ms: i64,
    ) -> CoreResult<GroupInfo>;

    async fn group_info(&self, group_id: u64) -> CoreResult<Option<GroupInfo>>;

    /// 用 `group_ids` 批量取群信息(会话列表用);不存在的 id 被忽略。
    async fn group_infos(&self, group_ids: &[u64]) -> CoreResult<Vec<GroupInfo>>;
}
