//! 时钟抽象,便于测试注入。

use std::time::{SystemTime, UNIX_EPOCH};

pub trait Clock: Send + Sync {
    /// 当前 Unix 毫秒时间戳。
    fn now_ms(&self) -> i64;
}

/// 系统时钟。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
}
