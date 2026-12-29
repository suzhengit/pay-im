//! 连接注册表:`uid -> 各平台连接`,分片锁,支持多端。
//!
//! ## 单机 10 万长连接的容量估算(下面是设计时的估算;实测见 docs/performance-report.md:
//! 10 万空闲连接进程 RSS 约 1.63 GiB,约 17 KB/连接,高于这里的估算)
//!
//! 每条连接的用户态内存(稳态):
//! - 连接 task(单 task 同时处理读/写/定时器,不拆 reader/writer 两个 task):
//!   future 状态机 + WebSocket 编解码缓冲 ≈ 4~6 KiB(tungstenite 读缓冲是固定 4 KiB 块,
//!   写缓冲配置为 0 即写即 flush,不使用 tungstenite 默认的 128 KiB)。
//! - 有界下发队列 `mpsc::channel(256)`:tokio 按 32 槽一块惰性分配,空闲时只有 1 块
//!   ≈ 1~1.5 KiB;队列满前最多 256 × `Bytes`(32 B 句柄,载荷与其他端共享) ≈ 8 KiB。
//! - 注册表条目(`ConnSender` ≈ 40 B + HashMap 摊销 ≈ 100 B)≈ 0.2 KiB。
//! - 合计 ≈ 6~8 KiB / 连接,10 万连接 ≈ 0.6~0.8 GiB;再加内核 socket 缓冲
//!   (约 4~8 KiB / 连接,不计入进程 RSS)。按 1.5 GiB 进程内存预算留有余量。
//!
//! 并发与背压:
//! - 注册表分 256 片(`SHARDS`),每片一把 `RwLock<HashMap>`。推送只拿读锁,
//!   注册/注销拿写锁且持锁时间是 O(1) 的 map 操作;10 万连接下平均每片约 400 个 uid。
//! - 每连接下发队列有界(默认 256)。`try_send` 失败 = 慢消费者:丢弃该帧并以 1013
//!   关闭连接(客户端重连后靠 seq + SyncReq 补齐,见协议文档第 5 节),
//!   绝不让一个慢客户端无界占用内存或阻塞推送方。
//! - 系统层面还需:`ulimit -n` ≥ 20 万、`net.core.somaxconn`、
//!   `net.ipv4.ip_local_port_range`(压测侧)等,见 README。

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use bytes::Bytes;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::metrics::Metrics;

/// 分片数(2 的幂)。
pub const SHARDS: usize = 256;

/// 同一 uid 每个平台最多一个在线连接(协议文档第 1 节)。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Platform {
    Mobile = 0,
    Pc = 1,
    Web = 2,
}

impl Platform {
    pub const ALL: [Platform; 3] = [Platform::Mobile, Platform::Pc, Platform::Web];

    /// 解析 `AuthReq.platform`。`ios`/`android` 归为移动端。
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "ios" | "android" | "mobile" => Some(Platform::Mobile),
            "pc" | "desktop" => Some(Platform::Pc),
            "web" => Some(Platform::Web),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Mobile => "mobile",
            Platform::Pc => "pc",
            Platform::Web => "web",
        }
    }
}

/// 服务端主动关闭连接的描述。
#[derive(Clone, Debug)]
pub struct CloseSpec {
    pub code: u16,
    pub label: &'static str,
    /// 关闭前先发给客户端的最后一帧(例如 `Kick`)。
    pub frame: Option<Bytes>,
}

/// 单连接的控制面:取消信号 + 关闭原因。不受下发队列背压影响,保证 Kick 一定能送达关闭流程。
#[derive(Debug, Default)]
pub struct ConnCtl {
    pub(crate) cancel: CancellationToken,
    spec: Mutex<Option<CloseSpec>>,
}

impl ConnCtl {
    /// 请求关闭连接。只有第一次调用的原因生效。
    pub fn close(&self, spec: CloseSpec) {
        {
            let mut g = self.spec.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_none() {
                *g = Some(spec);
            }
        }
        self.cancel.cancel();
    }

    pub(crate) fn take_spec(&self) -> Option<CloseSpec> {
        self.spec.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// 向某条连接下发数据的句柄(可 clone,廉价)。
#[derive(Clone)]
pub struct ConnSender {
    pub conn_id: u64,
    tx: mpsc::Sender<Bytes>,
    ctl: Arc<ConnCtl>,
    metrics: Arc<Metrics>,
}

impl std::fmt::Debug for ConnSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnSender")
            .field("conn_id", &self.conn_id)
            .finish()
    }
}

/// 单次 `try_push` 的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendResult {
    Queued,
    /// 队列已满:该连接已被标记为慢消费者并关闭,此帧丢弃。
    Full,
    /// 连接已关闭。
    Closed,
}

impl ConnSender {
    pub fn new(
        conn_id: u64,
        capacity: usize,
        metrics: Arc<Metrics>,
    ) -> (Self, mpsc::Receiver<Bytes>, Arc<ConnCtl>) {
        let (tx, rx) = mpsc::channel(capacity);
        let ctl = Arc::new(ConnCtl::default());
        (
            Self {
                conn_id,
                tx,
                ctl: ctl.clone(),
                metrics,
            },
            rx,
            ctl,
        )
    }

    /// 非阻塞下发。队列满 => 慢消费者,关闭连接(1013)。
    pub fn try_push(&self, frame: Bytes) -> SendResult {
        match self.tx.try_send(frame) {
            Ok(()) => SendResult::Queued,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.metrics
                    .push_dropped_total
                    .with_label_values(&["queue_full"])
                    .inc();
                self.ctl.close(CloseSpec {
                    code: 1013,
                    label: "slow_consumer",
                    frame: None,
                });
                SendResult::Full
            }
            Err(mpsc::error::TrySendError::Closed(_)) => SendResult::Closed,
        }
    }

    /// 请求关闭该连接。
    pub fn close(&self, spec: CloseSpec) {
        self.ctl.close(spec);
    }
}

/// 一次推送的汇总结果。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PushOutcome {
    pub delivered: usize,
    pub dropped_full: usize,
    /// 用户没有任何(匹配的)在线连接。
    pub offline: bool,
}

type UserSlot = [Option<ConnSender>; 3];

pub struct Registry {
    shards: Box<[RwLock<HashMap<u64, UserSlot>>]>,
    conns: AtomicUsize,
    users: AtomicUsize,
    metrics: Arc<Metrics>,
}

#[inline]
fn shard_of(uid: u64) -> usize {
    // Fibonacci hashing,避免连续/规律 uid 集中到少数分片。
    (uid.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize & (SHARDS - 1)
}

fn kick_spec(frame: Bytes) -> CloseSpec {
    CloseSpec {
        code: 4003,
        label: "kicked",
        frame: Some(frame),
    }
}

impl Registry {
    pub fn new(metrics: Arc<Metrics>) -> Self {
        let shards = (0..SHARDS)
            .map(|_| RwLock::new(HashMap::new()))
            .collect::<Vec<_>>();
        Self {
            shards: shards.into_boxed_slice(),
            conns: AtomicUsize::new(0),
            users: AtomicUsize::new(0),
            metrics,
        }
    }

    fn read(&self, uid: u64) -> std::sync::RwLockReadGuard<'_, HashMap<u64, UserSlot>> {
        self.shards[shard_of(uid)]
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self, uid: u64) -> std::sync::RwLockWriteGuard<'_, HashMap<u64, UserSlot>> {
        self.shards[shard_of(uid)]
            .write()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn connection_count(&self) -> usize {
        self.conns.load(Ordering::Relaxed)
    }

    pub fn user_count(&self) -> usize {
        self.users.load(Ordering::Relaxed)
    }

    fn sync_gauges(&self) {
        self.metrics
            .online_connections
            .set(self.conns.load(Ordering::Relaxed) as i64);
        self.metrics
            .online_users
            .set(self.users.load(Ordering::Relaxed) as i64);
    }

    /// 注册连接。同 uid 同平台已有连接时,旧连接收到 `kick_frame`(`Kick{KICKED}`)并以 4003 关闭。
    /// 返回被踢掉的旧连接 id。
    pub fn register(
        &self,
        uid: u64,
        platform: Platform,
        sender: ConnSender,
        kick_frame: Bytes,
    ) -> Option<u64> {
        let old = {
            let mut shard = self.write(uid);
            let new_user = !shard.contains_key(&uid);
            let slot = shard.entry(uid).or_default();
            let old = slot[platform as usize].replace(sender);
            if new_user {
                self.users.fetch_add(1, Ordering::Relaxed);
            }
            if old.is_none() {
                self.conns.fetch_add(1, Ordering::Relaxed);
            }
            old
        };
        self.sync_gauges();
        old.map(|o| {
            self.metrics.kicks_total.inc();
            o.close(kick_spec(kick_frame));
            o.conn_id
        })
    }

    /// 注销连接。仅当当前登记的连接 id 与 `conn_id` 相同才移除(避免旧连接误删新连接)。
    pub fn unregister(&self, uid: u64, platform: Platform, conn_id: u64) -> bool {
        let removed = {
            let mut shard = self.write(uid);
            let Some(slot) = shard.get_mut(&uid) else {
                return false;
            };
            let hit = matches!(&slot[platform as usize], Some(s) if s.conn_id == conn_id);
            if hit {
                slot[platform as usize] = None;
                self.conns.fetch_sub(1, Ordering::Relaxed);
                if slot.iter().all(Option::is_none) {
                    shard.remove(&uid);
                    self.users.fetch_sub(1, Ordering::Relaxed);
                }
            }
            hit
        };
        if removed {
            self.sync_gauges();
        }
        removed
    }

    pub fn is_online(&self, uid: u64) -> bool {
        self.read(uid).contains_key(&uid)
    }

    /// 推给用户全部在线端。
    pub fn push_user(&self, uid: u64, frame: Bytes) -> PushOutcome {
        self.push_filtered(uid, frame, None)
    }

    pub fn push_platform(&self, uid: u64, platform: Platform, frame: Bytes) -> PushOutcome {
        self.push_filtered(uid, frame, Some(platform))
    }

    fn push_filtered(&self, uid: u64, frame: Bytes, only: Option<Platform>) -> PushOutcome {
        // 先在读锁内克隆出句柄(几十字节),释放锁后再 try_send,把锁持有时间降到最低。
        let targets: [Option<ConnSender>; 3] = {
            let shard = self.read(uid);
            match shard.get(&uid) {
                Some(slot) => std::array::from_fn(|i| match only {
                    Some(p) if p as usize != i => None,
                    _ => slot[i].clone(),
                }),
                None => Default::default(),
            }
        };
        let mut out = PushOutcome::default();
        let mut any = false;
        for t in targets.iter().flatten() {
            any = true;
            match t.try_push(frame.clone()) {
                SendResult::Queued => out.delivered += 1,
                SendResult::Full => out.dropped_full += 1,
                SendResult::Closed => {}
            }
        }
        if !any {
            out.offline = true;
            self.metrics
                .push_dropped_total
                .with_label_values(&["offline"])
                .inc();
        }
        out
    }

    /// 踢掉用户全部连接,返回被踢连接数。
    pub fn kick_user(&self, uid: u64, kick_frame: Bytes) -> usize {
        let targets: Vec<ConnSender> = {
            let shard = self.read(uid);
            shard
                .get(&uid)
                .map(|s| s.iter().flatten().cloned().collect())
                .unwrap_or_default()
        };
        for t in &targets {
            self.metrics.kicks_total.inc();
            t.close(kick_spec(kick_frame.clone()));
        }
        targets.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> (Arc<Metrics>, Registry) {
        let m = Arc::new(Metrics::new());
        (m.clone(), Registry::new(m))
    }

    fn sender(
        m: &Arc<Metrics>,
        id: u64,
        cap: usize,
    ) -> (ConnSender, mpsc::Receiver<Bytes>, Arc<ConnCtl>) {
        ConnSender::new(id, cap, m.clone())
    }

    #[test]
    fn platform_parse() {
        assert_eq!(Platform::parse("iOS"), Some(Platform::Mobile));
        assert_eq!(Platform::parse("android"), Some(Platform::Mobile));
        assert_eq!(Platform::parse("pc"), Some(Platform::Pc));
        assert_eq!(Platform::parse("web"), Some(Platform::Web));
        assert_eq!(Platform::parse("tv"), None);
    }

    #[test]
    fn multi_device_and_counts() {
        let (m, r) = reg();
        let (a, _ra, _) = sender(&m, 1, 4);
        let (b, _rb, _) = sender(&m, 2, 4);
        assert!(r.register(7, Platform::Mobile, a, Bytes::new()).is_none());
        assert!(r.register(7, Platform::Pc, b, Bytes::new()).is_none());
        assert_eq!(r.connection_count(), 2);
        assert_eq!(r.user_count(), 1);
        assert_eq!(m.online_connections.get(), 2);
        assert!(r.is_online(7));
        assert!(r.unregister(7, Platform::Pc, 2));
        assert_eq!(r.connection_count(), 1);
        assert!(r.unregister(7, Platform::Mobile, 1));
        assert_eq!((r.connection_count(), r.user_count()), (0, 0));
        assert!(!r.is_online(7));
    }

    #[test]
    fn same_platform_kicks_old_and_stale_unregister_is_ignored() {
        let (m, r) = reg();
        let (old, _ro, old_ctl) = sender(&m, 1, 4);
        let (new, _rn, new_ctl) = sender(&m, 2, 4);
        r.register(7, Platform::Mobile, old, Bytes::new());
        let kicked = r.register(7, Platform::Mobile, new, Bytes::from_static(b"kick"));
        assert_eq!(kicked, Some(1));
        assert!(old_ctl.cancel.is_cancelled());
        let spec = old_ctl.take_spec().unwrap();
        assert_eq!((spec.code, spec.label), (4003, "kicked"));
        assert_eq!(spec.frame.as_deref(), Some(&b"kick"[..]));
        assert!(!new_ctl.cancel.is_cancelled());
        // 旧连接退出时的注销不能删掉新连接
        assert!(!r.unregister(7, Platform::Mobile, 1));
        assert_eq!(r.connection_count(), 1);
        assert!(r.unregister(7, Platform::Mobile, 2));
    }

    #[tokio::test]
    async fn push_fans_out_to_all_platforms() {
        let (m, r) = reg();
        let (a, mut ra, _) = sender(&m, 1, 4);
        let (b, mut rb, _) = sender(&m, 2, 4);
        r.register(9, Platform::Mobile, a, Bytes::new());
        r.register(9, Platform::Web, b, Bytes::new());
        let out = r.push_user(9, Bytes::from_static(b"x"));
        assert_eq!(
            (out.delivered, out.dropped_full, out.offline),
            (2, 0, false)
        );
        assert_eq!(ra.recv().await.unwrap(), Bytes::from_static(b"x"));
        assert_eq!(rb.recv().await.unwrap(), Bytes::from_static(b"x"));
        let out = r.push_platform(9, Platform::Web, Bytes::from_static(b"y"));
        assert_eq!(out.delivered, 1);
        assert!(ra.try_recv().is_err());
        assert!(r.push_user(404, Bytes::new()).offline);
    }

    #[test]
    fn full_queue_marks_slow_consumer() {
        let (m, r) = reg();
        let (a, _ra, ctl) = sender(&m, 1, 2);
        r.register(5, Platform::Pc, a, Bytes::new());
        assert_eq!(r.push_user(5, Bytes::new()).delivered, 1);
        assert_eq!(r.push_user(5, Bytes::new()).delivered, 1);
        let out = r.push_user(5, Bytes::new());
        assert_eq!((out.delivered, out.dropped_full), (0, 1));
        assert!(ctl.cancel.is_cancelled());
        assert_eq!(ctl.take_spec().unwrap().code, 1013);
        assert_eq!(
            m.push_dropped_total
                .with_label_values(&["queue_full"])
                .get(),
            1
        );
    }

    #[test]
    fn kick_user_closes_all() {
        let (m, r) = reg();
        let (a, _ra, ca) = sender(&m, 1, 2);
        let (b, _rb, cb) = sender(&m, 2, 2);
        r.register(5, Platform::Pc, a, Bytes::new());
        r.register(5, Platform::Web, b, Bytes::new());
        assert_eq!(r.kick_user(5, Bytes::new()), 2);
        assert!(ca.cancel.is_cancelled() && cb.cancel.is_cancelled());
    }

    #[test]
    fn shards_spread_sequential_uids() {
        let mut hits = vec![0usize; SHARDS];
        for uid in 1..=100_000u64 {
            hits[shard_of(uid)] += 1;
        }
        let max = *hits.iter().max().unwrap();
        let min = *hits.iter().min().unwrap();
        // 理想均值 ≈ 390;允许 ±30%
        assert!(max < 510 && min > 270, "min={min} max={max}");
    }

    #[test]
    fn hundred_thousand_registrations() {
        let (m, r) = reg();
        let mut keep = Vec::with_capacity(100_000);
        for uid in 1..=100_000u64 {
            let (s, rx, ctl) = sender(&m, uid, 256);
            r.register(uid, Platform::Mobile, s, Bytes::new());
            keep.push((rx, ctl));
        }
        assert_eq!(r.connection_count(), 100_000);
        assert_eq!(r.user_count(), 100_000);
        assert!(r.is_online(77_777));
        assert_eq!(m.online_connections.get(), 100_000);
    }
}
