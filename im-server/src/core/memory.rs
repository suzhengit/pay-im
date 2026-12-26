//! 内存存储实现:用于测试与单机体验,进程退出即丢失。
//!
//! 单把互斥锁串行化所有操作,因此 append 天然原子。持锁期间不跨 await。

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;

use super::error::CoreResult;
use super::social::{GroupInfo, SocialStore};
use super::store::MessageStore;
use super::types::{parse_conv_id, AppendOutcome, ConvKind, ReadAdvance, Uid, UserConv};
use crate::proto::Message;

#[derive(Default)]
struct Conv {
    /// 下标 i 存 seq = i + 1 的消息(seq 连续)。
    msgs: Vec<Message>,
    last_msg_time_ms: i64,
}

#[derive(Default)]
struct Inner {
    convs: HashMap<String, Conv>,
    dedup: HashMap<(Uid, String), (String, u64)>,
    groups: HashMap<u64, BTreeSet<Uid>>,
    /// (uid, conv_id) -> read_seq
    user_convs: HashMap<(Uid, String), u64>,
    acks: HashMap<(Uid, String, String), u64>,
    friends: HashMap<Uid, BTreeSet<Uid>>,
    group_meta: HashMap<u64, GroupInfo>,
    next_group_id: u64,
}

#[derive(Default)]
pub struct MemoryStore {
    inner: Mutex<Inner>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn max_seq_of(inner: &Inner, conv_id: &str) -> u64 {
    inner.convs.get(conv_id).map_or(0, |c| c.msgs.len() as u64)
}

#[async_trait]
impl MessageStore for MemoryStore {
    async fn append(&self, mut msg: Message) -> CoreResult<AppendOutcome> {
        let mut g = self.lock();
        let key = (msg.sender_uid, msg.client_msg_id.clone());
        if let Some((conv, seq)) = g.dedup.get(&key) {
            let first = g.convs[conv].msgs[(*seq - 1) as usize].clone();
            return Ok(AppendOutcome::Duplicate(first));
        }
        let conv_id = msg.conv_id.clone();
        let conv = g.convs.entry(conv_id.clone()).or_default();
        let seq = conv.msgs.len() as u64 + 1;
        msg.seq = seq;
        conv.last_msg_time_ms = msg.server_time_ms;
        conv.msgs.push(msg.clone());
        g.dedup.insert(key, (conv_id.clone(), seq));

        if let Some(ConvKind::Single(a, b)) = parse_conv_id(&conv_id) {
            g.user_convs.entry((a, conv_id.clone())).or_insert(0);
            g.user_convs.entry((b, conv_id.clone())).or_insert(0);
        }
        if msg.sender_uid != 0 {
            let r = g.user_convs.entry((msg.sender_uid, conv_id)).or_insert(0);
            *r = (*r).max(seq);
        }
        Ok(AppendOutcome::Inserted(msg))
    }

    async fn find_by_client_msg_id(
        &self,
        sender_uid: Uid,
        client_msg_id: &str,
    ) -> CoreResult<Option<Message>> {
        let g = self.lock();
        Ok(g.dedup
            .get(&(sender_uid, client_msg_id.to_string()))
            .map(|(conv, seq)| g.convs[conv].msgs[(*seq - 1) as usize].clone()))
    }

    async fn range_after(
        &self,
        conv_id: &str,
        after_seq: u64,
        limit: u32,
    ) -> CoreResult<Vec<Message>> {
        let g = self.lock();
        let Some(c) = g.convs.get(conv_id) else {
            return Ok(vec![]);
        };
        let start = (after_seq as usize).min(c.msgs.len());
        let end = start.saturating_add(limit as usize).min(c.msgs.len());
        Ok(c.msgs[start..end].to_vec())
    }

    async fn latest(&self, conv_id: &str, limit: u32) -> CoreResult<Vec<Message>> {
        let g = self.lock();
        let Some(c) = g.convs.get(conv_id) else {
            return Ok(vec![]);
        };
        let start = c.msgs.len().saturating_sub(limit as usize);
        Ok(c.msgs[start..].to_vec())
    }

    async fn get_message(&self, conv_id: &str, msg_id: u64) -> CoreResult<Option<Message>> {
        let g = self.lock();
        Ok(g.convs
            .get(conv_id)
            .and_then(|c| c.msgs.iter().find(|m| m.msg_id == msg_id).cloned()))
    }

    async fn mark_recalled(&self, conv_id: &str, msg_id: u64) -> CoreResult<bool> {
        let mut g = self.lock();
        let Some(m) = g
            .convs
            .get_mut(conv_id)
            .and_then(|c| c.msgs.iter_mut().find(|m| m.msg_id == msg_id))
        else {
            return Ok(false);
        };
        m.recalled = true;
        m.content = Some(crate::proto::MsgContent::default());
        Ok(true)
    }

    async fn max_seq(&self, conv_id: &str) -> CoreResult<u64> {
        Ok(max_seq_of(&self.lock(), conv_id))
    }

    async fn advance_read(
        &self,
        uid: Uid,
        conv_id: &str,
        read_seq: u64,
    ) -> CoreResult<ReadAdvance> {
        let mut g = self.lock();
        let cur = g.user_convs.entry((uid, conv_id.to_string())).or_insert(0);
        if read_seq > *cur {
            *cur = read_seq;
            Ok(ReadAdvance {
                current: read_seq,
                advanced: true,
            })
        } else {
            Ok(ReadAdvance {
                current: *cur,
                advanced: false,
            })
        }
    }

    async fn get_read(&self, uid: Uid, conv_id: &str) -> CoreResult<u64> {
        Ok(self
            .lock()
            .user_convs
            .get(&(uid, conv_id.to_string()))
            .copied()
            .unwrap_or(0))
    }

    async fn advance_device_ack(
        &self,
        uid: Uid,
        device_id: &str,
        conv_id: &str,
        seq: u64,
    ) -> CoreResult<u64> {
        let mut g = self.lock();
        let cur = g
            .acks
            .entry((uid, device_id.to_string(), conv_id.to_string()))
            .or_insert(0);
        *cur = (*cur).max(seq);
        Ok(*cur)
    }

    async fn get_device_ack(&self, uid: Uid, device_id: &str, conv_id: &str) -> CoreResult<u64> {
        Ok(self
            .lock()
            .acks
            .get(&(uid, device_id.to_string(), conv_id.to_string()))
            .copied()
            .unwrap_or(0))
    }

    async fn add_group_member(&self, group_id: u64, uid: Uid) -> CoreResult<()> {
        let mut g = self.lock();
        g.groups.entry(group_id).or_default().insert(uid);
        let conv_id = super::types::group_conv_id(group_id);
        // 入群前的历史视为已读,避免未读数爆炸。
        let max = max_seq_of(&g, &conv_id);
        g.user_convs.entry((uid, conv_id)).or_insert(max);
        Ok(())
    }

    async fn remove_group_member(&self, group_id: u64, uid: Uid) -> CoreResult<()> {
        let mut g = self.lock();
        if let Some(m) = g.groups.get_mut(&group_id) {
            m.remove(&uid);
        }
        g.user_convs
            .remove(&(uid, super::types::group_conv_id(group_id)));
        Ok(())
    }

    async fn group_members(&self, group_id: u64) -> CoreResult<Vec<Uid>> {
        Ok(self
            .lock()
            .groups
            .get(&group_id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default())
    }

    async fn is_group_member(&self, group_id: u64, uid: Uid) -> CoreResult<bool> {
        Ok(self
            .lock()
            .groups
            .get(&group_id)
            .is_some_and(|s| s.contains(&uid)))
    }

    async fn user_convs(&self, uid: Uid) -> CoreResult<Vec<UserConv>> {
        let g = self.lock();
        Ok(g.user_convs
            .iter()
            .filter(|((u, _), _)| *u == uid)
            .map(|((_, conv_id), read)| UserConv {
                conv_id: conv_id.clone(),
                max_seq: max_seq_of(&g, conv_id),
                read_seq: *read,
                last_msg_time_ms: g.convs.get(conv_id).map_or(0, |c| c.last_msg_time_ms),
            })
            .collect())
    }
}

#[async_trait]
impl SocialStore for MemoryStore {
    async fn add_friend(&self, a: Uid, b: Uid, _now_ms: i64) -> CoreResult<bool> {
        let mut g = self.lock();
        let new = g.friends.entry(a).or_default().insert(b);
        g.friends.entry(b).or_default().insert(a);
        Ok(new)
    }

    async fn friends(&self, uid: Uid) -> CoreResult<Vec<Uid>> {
        Ok(self
            .lock()
            .friends
            .get(&uid)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default())
    }

    async fn create_group(
        &self,
        owner: Uid,
        name: &str,
        open_join: bool,
        now_ms: i64,
    ) -> CoreResult<GroupInfo> {
        let mut g = self.lock();
        g.next_group_id += 1;
        let info = GroupInfo {
            group_id: g.next_group_id,
            name: name.to_string(),
            owner_uid: owner,
            open_join,
            created_at_ms: now_ms,
        };
        g.group_meta.insert(info.group_id, info.clone());
        Ok(info)
    }

    async fn group_info(&self, group_id: u64) -> CoreResult<Option<GroupInfo>> {
        Ok(self.lock().group_meta.get(&group_id).cloned())
    }

    async fn group_infos(&self, group_ids: &[u64]) -> CoreResult<Vec<GroupInfo>> {
        let g = self.lock();
        Ok(group_ids
            .iter()
            .filter_map(|id| g.group_meta.get(id).cloned())
            .collect())
    }
}
