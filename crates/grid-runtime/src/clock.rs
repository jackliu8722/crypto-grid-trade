//! 可注入的确定性时钟：无墙上时钟、无 `sleep`。

use grid_core::model::ids::TimestampMillis;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clock {
    now_ms: u64,
}

impl Clock {
    pub fn new(now_ms: u64) -> Self {
        Self { now_ms }
    }

    pub fn now(&self) -> TimestampMillis {
        TimestampMillis(self.now_ms)
    }

    pub fn now_ms(&self) -> u64 {
        self.now_ms
    }

    /// 显式推进模拟时间；所有计时器据此判定，不依赖真实时间流逝。
    pub fn advance(&mut self, delta_ms: u64) {
        self.now_ms = self.now_ms.saturating_add(delta_ms);
    }

    pub fn set(&mut self, now_ms: u64) {
        self.now_ms = now_ms;
    }
}
