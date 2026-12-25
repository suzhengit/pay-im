//! 支付事件消费端:把支付层经 MQ(outbox 中继投递,至少一次)送来的资金事件,幂等地写成会话里的
//! `RED_PACKET_EVENT` / `TRANSFER_EVENT` 系统消息。设计见 docs/consistency.md。
//!
//! 幂等:去重键 `payevt:{msg_type}:{biz_id}:{event}:{actor_uid}`(即协议文档 §8.3 的
//! `(biz_id, event, actor_uid)`)作为系统消息的 `client_msg_id`,由存储层 `(sender_uid=0, client_msg_id)`
//! 唯一约束保证"去重 + 落库"原子完成。因此重复投递、消费端在"落库后、ack 前"宕机重启、并发重复消费,
//! 都不会产生第二条消息,也不会重复推送。
//!
//! Ack 约定(由 MQ 适配层遵守):`handle` 返回 `Ok(_)` 或永久错误(`!is_retryable()`)才 ack;
//! 可重试错误不 ack,等待队列重投。

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;

use super::error::CoreError;
use super::service::{ImCore, SystemTarget};
use super::types::{parse_conv_id, ConvKind};
use crate::proto::msg_content::Content;
use crate::proto::pay_event_content::Event;
use crate::proto::{MsgContent, MsgType, PayEventContent};

/// 事件载荷(JSON,由 pay-service 的 outbox 写入)。未知字段忽略,保证向前兼容。
#[derive(Debug, Clone, Deserialize)]
pub struct PayEventEnvelope {
    pub event_id: String,
    /// `TRANSFER_EVENT` 或 `RED_PACKET_EVENT`。
    pub msg_type: String,
    pub biz_id: String,
    /// `CLAIMED` / `FINISHED` / `EXPIRED` / `REFUNDED` / `REJECTED`。
    pub event: String,
    #[serde(default)]
    pub actor_uid: u64,
    #[serde(default)]
    pub amount_cent: i64,
    #[serde(default)]
    pub event_time_ms: i64,
    #[serde(default)]
    pub ref_msg_id: String,
    /// 转账事件携带双方 uid,可直接定位单聊会话。
    #[serde(default)]
    pub from_uid: u64,
    #[serde(default)]
    pub to_uid: u64,
    /// 可选:显式会话 id(`s:a:b` / `g:id`)。
    #[serde(default)]
    pub conv_id: Option<String>,
    #[serde(default)]
    pub aggregate_version: i64,
}

/// 事件自身不带会话信息时(如红包事件),由实现根据 `biz_id` 解析目标会话与原消息 id。
#[async_trait]
pub trait ConvResolver: Send + Sync {
    async fn resolve(&self, msg_type: MsgType, biz_id: &str) -> Option<(SystemTarget, String)>;
}

/// 不解析任何事件(默认):无法定位会话的事件按永久错误处理。
pub struct NoResolver;

#[async_trait]
impl ConvResolver for NoResolver {
    async fn resolve(&self, _: MsgType, _: &str) -> Option<(SystemTarget, String)> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandleOutcome {
    /// 新写入一条事件消息。
    Applied { msg_id: u64, seq: u64 },
    /// 该事件此前已处理,未产生新消息。
    Duplicate { msg_id: u64, seq: u64 },
}

#[derive(Debug, thiserror::Error)]
pub enum ConsumeError {
    /// 载荷不是合法事件(永久错误,重试无意义,应转死信)。
    #[error("malformed payment event: {0}")]
    Malformed(String),
    /// 找不到会话(永久错误,交对账处理)。
    #[error("cannot route payment event {0}")]
    Unroutable(String),
    /// 存储等暂时性故障,可重试。
    #[error("transient failure: {0}")]
    Transient(String),
}

impl ConsumeError {
    pub fn is_retryable(&self) -> bool {
        matches!(self, ConsumeError::Transient(_))
    }
}

pub struct PaymentEventConsumer {
    core: Arc<ImCore>,
    resolver: Arc<dyn ConvResolver>,
}

impl PaymentEventConsumer {
    pub fn new(core: Arc<ImCore>) -> Self {
        Self {
            core,
            resolver: Arc::new(NoResolver),
        }
    }

    pub fn with_resolver(mut self, r: Arc<dyn ConvResolver>) -> Self {
        self.resolver = r;
        self
    }

    /// 处理一条 MQ 消息体。可重复调用,结果幂等。
    pub async fn handle(&self, payload: &[u8]) -> Result<HandleOutcome, ConsumeError> {
        let env: PayEventEnvelope =
            serde_json::from_slice(payload).map_err(|e| ConsumeError::Malformed(e.to_string()))?;
        let msg_type = match env.msg_type.as_str() {
            "TRANSFER_EVENT" => MsgType::TransferEvent,
            "RED_PACKET_EVENT" => MsgType::RedPacketEvent,
            other => return Err(ConsumeError::Malformed(format!("msg_type {other}"))),
        };
        let event = match env.event.as_str() {
            "CLAIMED" => Event::Claimed,
            "FINISHED" => Event::Finished,
            "EXPIRED" => Event::Expired,
            "REFUNDED" => Event::Refunded,
            "REJECTED" => Event::Rejected,
            other => return Err(ConsumeError::Malformed(format!("event {other}"))),
        };
        if env.biz_id.is_empty() {
            return Err(ConsumeError::Malformed("empty biz_id".into()));
        }

        let (target, resolved_ref) = self.route(&env, msg_type).await?;
        let ref_msg_id = if env.ref_msg_id.is_empty() {
            resolved_ref
        } else {
            env.ref_msg_id.clone()
        };
        let content = MsgContent {
            content: Some(Content::PayEvent(PayEventContent {
                biz_id: env.biz_id.clone(),
                event: event as i32,
                actor_uid: env.actor_uid,
                amount_cent: env.amount_cent,
                ref_msg_id,
                event_time_ms: env.event_time_ms,
            })),
        };
        let key = dedup_key(&env);
        match self.core.post_system(target, &key, msg_type, content).await {
            Ok(ack) if ack.duplicated => Ok(HandleOutcome::Duplicate {
                msg_id: ack.msg_id,
                seq: ack.seq,
            }),
            Ok(ack) => Ok(HandleOutcome::Applied {
                msg_id: ack.msg_id,
                seq: ack.seq,
            }),
            Err(CoreError::InvalidArgument(m)) => Err(ConsumeError::Unroutable(m)),
            Err(e) => Err(ConsumeError::Transient(e.to_string())),
        }
    }

    async fn route(
        &self,
        env: &PayEventEnvelope,
        msg_type: MsgType,
    ) -> Result<(SystemTarget, String), ConsumeError> {
        if env.from_uid != 0 && env.to_uid != 0 {
            return Ok((
                SystemTarget::Single(env.from_uid, env.to_uid),
                String::new(),
            ));
        }
        if let Some(conv) = env.conv_id.as_deref() {
            return match parse_conv_id(conv) {
                Some(ConvKind::Single(a, b)) => Ok((SystemTarget::Single(a, b), String::new())),
                Some(ConvKind::Group(g)) => Ok((SystemTarget::Group(g), String::new())),
                None => Err(ConsumeError::Malformed(format!("conv_id {conv}"))),
            };
        }
        self.resolver
            .resolve(msg_type, &env.biz_id)
            .await
            .ok_or_else(|| ConsumeError::Unroutable(env.event_id.clone()))
    }
}

/// `(msg_type, biz_id, event, actor_uid)`:同一业务事件的稳定幂等键,与 `event_id` 是否重新生成无关。
fn dedup_key(env: &PayEventEnvelope) -> String {
    format!(
        "payevt:{}:{}:{}:{}",
        env.msg_type, env.biz_id, env.event, env.actor_uid
    )
}
