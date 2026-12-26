//! C8 Y1：先詢問，再以 5、10、20、40、50 ms 等待；所有等待受原期限約束。
use std::time::Duration;
use sw_pal::traits::Clock;

pub(crate) struct Backoff(u64);
impl Backoff {
    pub(crate) fn new() -> Self { Self(5) }
    pub(crate) fn sleep(&mut self, clock: &dyn Clock, remaining: Duration) {
        clock.sleep(Duration::from_millis(self.0).min(remaining));
        self.0 = (self.0 * 2).min(50);
    }
}

/// 最後一次仍在原期限詢問（與舊版最後一輪相同），不再以次數限制就緒窗口。
pub(crate) struct PollWindow {
    deadline: u64,
    first: bool,
    done: bool,
    backoff: Backoff,
}
impl PollWindow {
    pub(crate) fn new(clock: &dyn Clock, timeout: Duration) -> Self {
        Self { deadline: clock.mono_ns().saturating_add(timeout.as_nanos() as u64),
            first: true, done: false, backoff: Backoff::new() }
    }
    pub(crate) fn next(&mut self, clock: &dyn Clock) -> bool {
        if self.done { return false; }
        if self.first { self.first = false; return true; }
        let remaining = self.deadline.saturating_sub(clock.mono_ns());
        if remaining == 0 { return false; }
        self.backoff.sleep(clock, Duration::from_nanos(remaining));
        self.done = clock.mono_ns() >= self.deadline;
        true
    }
}
