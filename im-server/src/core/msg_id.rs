//! msg_id 生成:`1bit 0 | 41bit 毫秒(自 2026-01-01) | 10bit 节点号 | 12bit 序列`。
//!
//! 只保证全局唯一与趋势递增,不用于排序(排序依据是 seq)。

use std::sync::{Arc, Mutex};

use super::clock::Clock;
use super::error::{CoreError, CoreResult};

/// 2026-01-01T00:00:00Z
const EPOCH_MS: i64 = 1_767_225_600_000;
const SEQ_BITS: u32 = 12;
const NODE_BITS: u32 = 10;
/// 允许的时钟回拨容忍(毫秒)。小幅回拨沿用上次时间戳继续发号,超过则拒绝。
const ROLLBACK_TOLERANCE_MS: i64 = 1000;

pub struct MsgIdGen {
    node: u64,
    clock: Arc<dyn Clock>,
    /// (last_ms, seq)
    state: Mutex<(i64, u64)>,
}

impl MsgIdGen {
    pub fn new(node: u16, clock: Arc<dyn Clock>) -> Self {
        Self {
            node: u64::from(node) & ((1 << NODE_BITS) - 1),
            clock,
            state: Mutex::new((0, 0)),
        }
    }

    pub fn next(&self) -> CoreResult<u64> {
        let now = self.clock.now_ms() - EPOCH_MS;
        if now < 0 {
            return Err(CoreError::Internal("clock before msg_id epoch".into()));
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (last, seq) = *st;
        let (ms, seq) = if now > last {
            (now, 0)
        } else if last - now > ROLLBACK_TOLERANCE_MS {
            return Err(CoreError::Internal(format!(
                "clock moved backwards by {}ms",
                last - now
            )));
        } else {
            let next = (seq + 1) & ((1 << SEQ_BITS) - 1);
            // 同一毫秒序列用尽:向前借用 1ms,保证唯一且单调。
            if next == 0 {
                (last + 1, 0)
            } else {
                (last, next)
            }
        };
        *st = (ms, seq);
        Ok(((ms as u64) << (NODE_BITS + SEQ_BITS)) | (self.node << SEQ_BITS) | seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::ManualClock;

    #[test]
    fn unique_monotonic_and_rollback_guard() {
        let clock = Arc::new(ManualClock::new(EPOCH_MS + 10_000));
        let g = MsgIdGen::new(3, clock.clone());
        let mut prev = 0;
        // 跨越同毫秒序列用尽(4096)的情况。
        for _ in 0..10_000 {
            let id = g.next().unwrap();
            assert!(id > prev);
            assert_eq!((id >> SEQ_BITS) & 0x3ff, 3);
            prev = id;
        }
        clock.advance(-500); // 小幅回拨:容忍,仍单调
        assert!(g.next().unwrap() > prev);
        clock.advance(-5_000); // 大幅回拨:拒绝
        assert!(g.next().is_err());
    }
}
