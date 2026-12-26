//! 消息投递编排:校验 → 去重/seq/落库(存储层原子完成)→ 在线推送 → Ack。
//!
//! 顺序保证:先持久化后推送。推送丢失由客户端按 seq 缺口 + `sync` 补偿。

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;

use super::clock::Clock;
use super::error::{CoreError, CoreResult};
use super::msg_id::MsgIdGen;
use super::pusher::Pusher;
use super::store::MessageStore;
use super::types::{
    group_conv_id, parse_conv_id, single_conv_id, AppendOutcome, ConvKind, Uid, UserConv,
};
use crate::gateway::registry::Platform;
use crate::proto::msg_content::Content;
use crate::proto::sync_resp::ConvMessages;
use crate::proto::{
    ChatType, ErrorCode, Message, MsgContent, MsgType, PushAck, ReadReceiptAck, ReadReceiptPush,
    ReadReceiptReq, RecallAck, RecallPush, RecallReq, SendMsgAck, SendMsgReq, SeqNotify, SyncReq,
    SyncResp,
};

const DAY_MS: i64 = 86_400_000;

/// 单次 `SyncReq` 最多带的游标数。每个游标触发一次成员校验和一次存储查询,不设上限时
/// 一个 64 KB 的帧可放大成数千次查询。
pub const MAX_SYNC_CURSORS: usize = 200;
/// 媒体 URL 最大长度。
const MAX_MEDIA_URL_LEN: usize = 2048;

#[derive(Debug, Clone)]
pub struct CoreConfig {
    /// msg_id 节点号(0..1024)。
    pub node_id: u16,
    pub default_sync_limit: u32,
    pub max_sync_limit: u32,
    /// 空游标 sync 最多返回的会话数。
    pub max_convs_per_sync: usize,
    /// 游标落后超过该时长(毫秒)返回 gap_reset,默认 30 天(热存储保留期)。
    pub retention_ms: i64,
    /// 群成员数超过该值时,对其他成员只发 `SeqNotify`,不推完整消息。见 docs/group-fanout.md。
    pub big_group_threshold: usize,
    /// 发送者可撤回自己消息的时限(毫秒),默认 2 分钟(协议文档 §7)。
    pub recall_window_ms: i64,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            node_id: 0,
            default_sync_limit: 100,
            max_sync_limit: 500,
            max_convs_per_sync: 100,
            retention_ms: 30 * DAY_MS,
            big_group_threshold: 1000,
            recall_window_ms: 120_000,
        }
    }
}

/// 调用方身份,来自已鉴权的连接(JWT),绝不取自客户端自报字段。
#[derive(Debug, Clone)]
pub struct Session {
    pub uid: Uid,
    pub device_id: String,
    /// 连接平台。网关保证同 uid 同平台只有一个连接,因此 (uid, platform) 可定位设备。
    pub platform: Option<Platform>,
}

impl Session {
    pub fn new(uid: Uid, device_id: impl Into<String>) -> Self {
        Self {
            uid,
            device_id: device_id.into(),
            platform: None,
        }
    }

    pub fn with_platform(mut self, platform: Platform) -> Self {
        self.platform = Some(platform);
        self
    }
}

/// 支付单校验与绑定(协议文档 §8.1):红包/转账消息落库前调用。
/// 未配置时红包/转账消息一律拒绝(默认安全)。
#[async_trait]
pub trait PayOrderVerifier: Send + Sync {
    /// 校验并原子绑定支付单到 `msg_id`;失败返回 `PayOrderInvalid`/`PayOrderMismatch`。
    async fn verify_and_bind(
        &self,
        sender_uid: Uid,
        msg_id: u64,
        conv_id: &str,
        msg_type: MsgType,
        content: &MsgContent,
    ) -> CoreResult<()>;
}

/// 系统消息(支付事件等)的目标会话。
#[derive(Debug, Clone, Copy)]
pub enum SystemTarget {
    Single(Uid, Uid),
    Group(u64),
}

pub struct ImCore {
    store: Arc<dyn MessageStore>,
    pusher: Arc<dyn Pusher>,
    verifier: Option<Arc<dyn PayOrderVerifier>>,
    ids: MsgIdGen,
    clock: Arc<dyn Clock>,
    cfg: CoreConfig,
}

impl ImCore {
    pub fn new(
        store: Arc<dyn MessageStore>,
        pusher: Arc<dyn Pusher>,
        clock: Arc<dyn Clock>,
        cfg: CoreConfig,
    ) -> Self {
        let ids = MsgIdGen::new(cfg.node_id, clock.clone());
        Self {
            store,
            pusher,
            verifier: None,
            ids,
            clock,
            cfg,
        }
    }

    pub fn with_pay_verifier(mut self, v: Arc<dyn PayOrderVerifier>) -> Self {
        self.verifier = Some(v);
        self
    }

    pub fn store(&self) -> &Arc<dyn MessageStore> {
        &self.store
    }

    // ---------------------------------------------------------------- 发送

    /// 处理 `SendMsgReq`。任何错误都体现在 Ack 的 `code` 中。
    pub async fn send(&self, who: &Session, req: SendMsgReq) -> SendMsgAck {
        let client_msg_id = req.client_msg_id.clone();
        match self.try_send(who, req).await {
            Ok(ack) => ack,
            Err(e) => {
                if matches!(e, CoreError::Storage(_) | CoreError::Internal(_)) {
                    tracing::error!(uid = who.uid, error = %e, "send failed");
                }
                SendMsgAck {
                    code: e.code() as i32,
                    message: e.to_string(),
                    client_msg_id,
                    ..Default::default()
                }
            }
        }
    }

    async fn try_send(&self, who: &Session, req: SendMsgReq) -> CoreResult<SendMsgAck> {
        if req.client_msg_id.is_empty() || req.client_msg_id.len() > 64 {
            return Err(CoreError::InvalidArgument(
                "client_msg_id must be 1..=64 bytes".into(),
            ));
        }
        let content = req
            .content
            .clone()
            .ok_or_else(|| CoreError::InvalidArgument("content is required".into()))?;
        let msg_type = MsgType::try_from(req.msg_type)
            .map_err(|_| CoreError::InvalidArgument("unknown msg_type".into()))?;
        check_content(msg_type, &content)?;
        check_media_urls(&content)?;
        // 客户端不能冒充系统事件/系统消息。
        if matches!(
            msg_type,
            MsgType::System | MsgType::RedPacketEvent | MsgType::TransferEvent
        ) {
            return Err(CoreError::InvalidArgument(
                "msg_type reserved for system".into(),
            ));
        }
        let chat_type = ChatType::try_from(req.chat_type)
            .map_err(|_| CoreError::InvalidArgument("unknown chat_type".into()))?;

        let (conv_id, to_uid, group_id) = match chat_type {
            ChatType::Single => {
                if req.to_uid == 0 || req.to_uid == who.uid {
                    return Err(CoreError::InvalidArgument("invalid to_uid".into()));
                }
                (single_conv_id(who.uid, req.to_uid), req.to_uid, 0)
            }
            ChatType::Group => {
                if req.group_id == 0 {
                    return Err(CoreError::InvalidArgument("group_id is required".into()));
                }
                if msg_type == MsgType::Transfer {
                    return Err(CoreError::InvalidArgument(
                        "transfer is single-chat only".into(),
                    ));
                }
                if !self.store.is_group_member(req.group_id, who.uid).await? {
                    return Err(CoreError::NotInConversation);
                }
                (group_conv_id(req.group_id), 0, req.group_id)
            }
            ChatType::Unspecified => {
                return Err(CoreError::InvalidArgument("chat_type is required".into()))
            }
        };

        // 重发预检:同一 (sender, client_msg_id) 已落库则直接返回首次结果,不再生成 msg_id、
        // 不再调用支付层绑定。只对支付消息做(普通消息由 append 原子去重即可,省一次查询)。
        let is_pay = matches!(msg_type, MsgType::RedPacket | MsgType::Transfer);
        if is_pay {
            if let Some(first) = self
                .store
                .find_by_client_msg_id(who.uid, &req.client_msg_id)
                .await?
            {
                return Ok(ack_of(&first, true));
            }
        }
        let msg_id = self.ids.next()?;
        if is_pay {
            let v = self.verifier.as_ref().ok_or_else(|| {
                CoreError::PayOrderInvalid("payment verifier not configured".into())
            })?;
            v.verify_and_bind(who.uid, msg_id, &conv_id, msg_type, &content)
                .await?;
        }

        let msg = Message {
            msg_id,
            client_msg_id: req.client_msg_id,
            conv_id,
            chat_type: chat_type as i32,
            seq: 0,
            sender_uid: who.uid,
            to_uid,
            group_id,
            msg_type: msg_type as i32,
            content: Some(content),
            server_time_ms: self.clock.now_ms(),
            recalled: false,
            reply_to_msg_id: req.reply_to_msg_id,
        };
        match self.store.append(msg).await? {
            AppendOutcome::Duplicate(first) => Ok(ack_of(&first, true)),
            AppendOutcome::Inserted(m) => {
                self.fanout(&m, Some(who)).await;
                Ok(ack_of(&m, false))
            }
        }
    }

    /// 以系统身份(sender_uid=0)写入会话,如红包/转账状态事件。
    /// `client_msg_id` 作为幂等键,调用方应使用 `(biz_id, event, actor_uid)` 拼接,重复消费不会产生重复消息。
    pub async fn post_system(
        &self,
        target: SystemTarget,
        client_msg_id: &str,
        msg_type: MsgType,
        content: MsgContent,
    ) -> CoreResult<SendMsgAck> {
        if client_msg_id.is_empty() {
            return Err(CoreError::InvalidArgument(
                "client_msg_id is required".into(),
            ));
        }
        check_content(msg_type, &content)?;
        let (conv_id, chat_type, to_uid, group_id) = match target {
            SystemTarget::Single(a, b) if a != b && a != 0 && b != 0 => {
                (single_conv_id(a, b), ChatType::Single, b, 0)
            }
            SystemTarget::Group(g) if g != 0 => (group_conv_id(g), ChatType::Group, 0, g),
            _ => return Err(CoreError::InvalidArgument("invalid system target".into())),
        };
        let msg = Message {
            msg_id: self.ids.next()?,
            client_msg_id: client_msg_id.to_string(),
            conv_id,
            chat_type: chat_type as i32,
            seq: 0,
            sender_uid: 0,
            to_uid,
            group_id,
            msg_type: msg_type as i32,
            content: Some(content),
            server_time_ms: self.clock.now_ms(),
            recalled: false,
            reply_to_msg_id: 0,
        };
        match self.store.append(msg).await? {
            AppendOutcome::Duplicate(first) => Ok(ack_of(&first, true)),
            AppendOutcome::Inserted(m) => {
                self.fanout(&m, None).await;
                Ok(ack_of(&m, false))
            }
        }
    }

    /// 在线推送。已落库,推送失败不影响结果。
    /// 群聊:写扩散推送给在线成员(大群降级为 SeqNotify),存储是读扩散(一份时间线)。
    async fn fanout(&self, m: &Message, sender: Option<&Session>) {
        let recipients: Vec<Uid> = match parse_conv_id(&m.conv_id) {
            Some(ConvKind::Single(a, b)) => vec![a, b],
            Some(ConvKind::Group(g)) => match self.store.group_members(g).await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(conv = %m.conv_id, error = %e, "load group members failed; sync will compensate");
                    return;
                }
            },
            None => return,
        };
        let big = recipients.len() > self.cfg.big_group_threshold;
        let notify = SeqNotify {
            conv_id: m.conv_id.clone(),
            max_seq: m.seq,
        };
        for uid in recipients {
            let own = sender.filter(|s| s.uid == uid);
            if big && own.is_none() {
                self.pusher.push_seq_notify(uid, &notify).await;
            } else {
                // 发送端设备自身走 SendMsgAck,不重复推送;其他端正常推送(多端同步)。
                self.pusher.push_msg(uid, own, m).await;
            }
        }
    }

    // ---------------------------------------------------------------- 同步

    async fn check_member(&self, uid: Uid, conv_id: &str) -> CoreResult<ConvKind> {
        match parse_conv_id(conv_id) {
            Some(k @ ConvKind::Single(a, b)) if uid == a || uid == b => Ok(k),
            Some(k @ ConvKind::Group(g)) if self.store.is_group_member(g, uid).await? => Ok(k),
            _ => Err(CoreError::NotInConversation),
        }
    }

    /// 增量同步。非成员的会话游标被忽略。
    pub async fn sync(&self, who: &Session, req: SyncReq) -> CoreResult<SyncResp> {
        let limit = match req.limit_per_conv {
            0 => self.cfg.default_sync_limit,
            n => n.min(self.cfg.max_sync_limit),
        };
        if req.cursors.len() > MAX_SYNC_CURSORS {
            return Err(CoreError::InvalidArgument(format!(
                "too many cursors (max {MAX_SYNC_CURSORS})"
            )));
        }
        if req.cursors.is_empty() {
            return self.sync_unread(who, limit).await;
        }
        let mut convs = Vec::with_capacity(req.cursors.len());
        for c in &req.cursors {
            if self.check_member(who.uid, &c.conv_id).await.is_err() {
                continue;
            }
            convs.push(self.sync_conv(&c.conv_id, c.local_seq, limit).await?);
        }
        Ok(SyncResp {
            convs,
            has_more_convs: false,
        })
    }

    /// 空游标:返回有未读的会话及其最近 `limit` 条消息。
    async fn sync_unread(&self, who: &Session, limit: u32) -> CoreResult<SyncResp> {
        let mut convs: Vec<UserConv> = self
            .store
            .user_convs(who.uid)
            .await?
            .into_iter()
            .filter(|c| c.max_seq > c.read_seq)
            .collect();
        convs.sort_by_key(|c| std::cmp::Reverse(c.last_msg_time_ms));
        let has_more_convs = convs.len() > self.cfg.max_convs_per_sync;
        convs.truncate(self.cfg.max_convs_per_sync);
        let mut out = Vec::with_capacity(convs.len());
        for c in convs {
            let msgs = self.store.latest(&c.conv_id, limit).await?;
            out.push(ConvMessages {
                conv_id: c.conv_id,
                msgs,
                max_seq: c.max_seq,
                has_more: false,
                gap_reset: false,
            });
        }
        Ok(SyncResp {
            convs: out,
            has_more_convs,
        })
    }

    async fn sync_conv(
        &self,
        conv_id: &str,
        local_seq: u64,
        limit: u32,
    ) -> CoreResult<ConvMessages> {
        let max_seq = self.store.max_seq(conv_id).await?;
        let reply = |msgs, has_more, gap_reset| ConvMessages {
            conv_id: conv_id.to_string(),
            msgs,
            max_seq,
            has_more,
            gap_reset,
        };
        // 本地游标超前于服务端(服务端数据回退):要求客户端重置。
        if local_seq > max_seq {
            return Ok(reply(self.store.latest(conv_id, limit).await?, false, true));
        }
        // 新会话(无本地游标):只给最近 N 条。
        if local_seq == 0 {
            return Ok(reply(
                self.store.latest(conv_id, limit).await?,
                false,
                false,
            ));
        }
        let mut msgs = self
            .store
            .range_after(conv_id, local_seq, limit + 1)
            .await?;
        // 落后超过保留期:只返回最近 N 条并要求重置,更早历史走 HTTP 历史接口。
        if let Some(first) = msgs.first() {
            if self.clock.now_ms() - first.server_time_ms > self.cfg.retention_ms {
                return Ok(reply(self.store.latest(conv_id, limit).await?, false, true));
            }
        }
        let has_more = msgs.len() > limit as usize;
        msgs.truncate(limit as usize);
        Ok(reply(msgs, has_more, false))
    }

    /// 重连带 `AuthReq.last_seq` 时,返回需要补发的 `SeqNotify`(由 gateway 下发给该连接)。
    pub async fn connect_hints(
        &self,
        who: &Session,
        last_seq: &HashMap<String, u64>,
    ) -> CoreResult<Vec<SeqNotify>> {
        let mut out: Vec<SeqNotify> = self
            .store
            .user_convs(who.uid)
            .await?
            .into_iter()
            .filter(|c| c.max_seq > last_seq.get(&c.conv_id).copied().unwrap_or(0))
            .map(|c| SeqNotify {
                conv_id: c.conv_id,
                max_seq: c.max_seq,
            })
            .collect();
        out.sort_by(|a, b| a.conv_id.cmp(&b.conv_id));
        Ok(out)
    }

    /// `PushAck`:记录设备级累计确认游标。
    pub async fn ack_push(&self, who: &Session, ack: &PushAck) -> CoreResult<u64> {
        self.check_member(who.uid, &ack.conv_id).await?;
        let seq = ack.seq.min(self.store.max_seq(&ack.conv_id).await?);
        self.store
            .advance_device_ack(who.uid, &who.device_id, &ack.conv_id, seq)
            .await
    }

    // ---------------------------------------------------------------- 撤回

    /// 撤回(协议文档 §7)。仅发送者、限时;红包/转账/系统消息不可撤回;重复撤回幂等返回 OK。
    /// 推送给会话所有成员(发送端设备以外),离线成员经 sync 得到 `recalled=true` 的占位消息。
    pub async fn recall(&self, who: &Session, req: RecallReq) -> RecallAck {
        let msg_id = req.msg_id;
        match self.try_recall(who, &req).await {
            Ok(()) => RecallAck {
                code: ErrorCode::Ok as i32,
                message: String::new(),
                msg_id,
            },
            Err(e) => RecallAck {
                code: e.code() as i32,
                message: e.to_string(),
                msg_id,
            },
        }
    }

    async fn try_recall(&self, who: &Session, req: &RecallReq) -> CoreResult<()> {
        let kind = self.check_member(who.uid, &req.conv_id).await?;
        let m = self
            .store
            .get_message(&req.conv_id, req.msg_id)
            .await?
            .ok_or(CoreError::MsgNotFound)?;
        if m.sender_uid != who.uid {
            return Err(CoreError::RecallForbidden(
                "only the sender can recall".into(),
            ));
        }
        if matches!(
            MsgType::try_from(m.msg_type),
            Ok(MsgType::RedPacket | MsgType::Transfer | MsgType::System)
        ) {
            return Err(CoreError::RecallForbidden(
                "this message type cannot be recalled".into(),
            ));
        }
        if m.recalled {
            return Ok(());
        }
        if self.clock.now_ms() - m.server_time_ms > self.cfg.recall_window_ms {
            return Err(CoreError::RecallTimeout);
        }
        if !self.store.mark_recalled(&req.conv_id, req.msg_id).await? {
            return Err(CoreError::MsgNotFound);
        }
        let push = RecallPush {
            conv_id: req.conv_id.clone(),
            msg_id: req.msg_id,
            seq: m.seq,
            operator_uid: who.uid,
            recall_time_ms: self.clock.now_ms(),
        };
        let recipients = match kind {
            ConvKind::Single(a, b) => vec![a, b],
            ConvKind::Group(g) => self.store.group_members(g).await?,
        };
        for uid in recipients {
            let own = Some(who).filter(|s| s.uid == uid);
            self.pusher.push_recall(uid, own, &push).await;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- 已读

    /// 已读回执(累计语义)。游标只增不减,超过 max_seq 的部分截断。
    /// 推送:本人其他端(清未读);单聊再推对端(展示已读);群聊不广播。
    pub async fn mark_read(&self, who: &Session, req: ReadReceiptReq) -> ReadReceiptAck {
        match self.try_mark_read(who, &req).await {
            Ok(seq) => ReadReceiptAck {
                code: ErrorCode::Ok as i32,
                conv_id: req.conv_id,
                read_seq: seq,
            },
            Err(e) => ReadReceiptAck {
                code: e.code() as i32,
                conv_id: req.conv_id,
                read_seq: req.read_seq,
            },
        }
    }

    async fn try_mark_read(&self, who: &Session, req: &ReadReceiptReq) -> CoreResult<u64> {
        let kind = self.check_member(who.uid, &req.conv_id).await?;
        let max = self.store.max_seq(&req.conv_id).await?;
        let adv = self
            .store
            .advance_read(who.uid, &req.conv_id, req.read_seq.min(max))
            .await?;
        if adv.advanced {
            let push = ReadReceiptPush {
                conv_id: req.conv_id.clone(),
                reader_uid: who.uid,
                read_seq: adv.current,
                read_time_ms: self.clock.now_ms(),
            };
            self.pusher.push_read(who.uid, Some(who), &push).await;
            if let ConvKind::Single(a, b) = kind {
                let peer = if a == who.uid { b } else { a };
                self.pusher.push_read(peer, None, &push).await;
            }
        }
        Ok(adv.current)
    }
}

fn ack_of(m: &Message, duplicated: bool) -> SendMsgAck {
    SendMsgAck {
        code: ErrorCode::Ok as i32,
        message: String::new(),
        client_msg_id: m.client_msg_id.clone(),
        msg_id: m.msg_id,
        conv_id: m.conv_id.clone(),
        seq: m.seq,
        server_time_ms: m.server_time_ms,
        duplicated,
    }
}

/// 媒体消息的 URL 只允许 http(s),且长度有限。客户端会把它当链接/资源地址渲染,
/// `javascript:`、`data:`、`file:` 等协议会变成存储型 XSS 或本地文件读取的入口。
fn check_media_urls(c: &MsgContent) -> CoreResult<()> {
    if let Some(Content::Media(m)) = c.content.as_ref() {
        for u in [m.url.as_str(), m.thumb_url.as_str()] {
            if u.is_empty() {
                continue; // thumb_url 可选;url 非空已由 check_content 保证
            }
            let lower = u.to_ascii_lowercase();
            let scheme_ok = lower.starts_with("https://") || lower.starts_with("http://");
            if !scheme_ok
                || u.len() > MAX_MEDIA_URL_LEN
                || u.chars().any(|ch| ch.is_control() || ch.is_whitespace())
            {
                return Err(CoreError::InvalidArgument("invalid media url".into()));
            }
        }
    }
    Ok(())
}

/// `msg_type` 必须与 `content` 分支一致(协议文档 §3.3)。
fn check_content(t: MsgType, c: &MsgContent) -> CoreResult<()> {
    let ok = match (t, c.content.as_ref()) {
        (MsgType::Text, Some(Content::Text(x))) => !x.text.is_empty(),
        (
            MsgType::Image | MsgType::Voice | MsgType::Video | MsgType::File,
            Some(Content::Media(x)),
        ) => !x.url.is_empty(),
        (MsgType::System, Some(Content::System(_))) => true,
        (MsgType::RedPacket, Some(Content::RedPacket(_))) => true,
        (MsgType::Transfer, Some(Content::Transfer(_))) => true,
        (MsgType::RedPacketEvent | MsgType::TransferEvent, Some(Content::PayEvent(_))) => true,
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(CoreError::InvalidArgument(
            "msg_type does not match content".into(),
        ))
    }
}
