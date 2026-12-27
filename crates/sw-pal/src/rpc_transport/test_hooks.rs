//! C5 定向注入；只影響呼叫執行緒，不讀環境、不改正式後端。
use crate::traits::{PalError, PalResult};
use std::cell::{Cell, RefCell};
use std::time::Duration;
thread_local! {
    static CREATE: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
    static FREEZE: Cell<bool> = const { Cell::new(false) };
    static FAIL_WAKE: Cell<bool> = const { Cell::new(false) };
    static POLL: RefCell<Option<Box<dyn FnMut(i32)>>> = RefCell::new(None);
    static WAIT: RefCell<Option<Box<dyn FnMut(Option<Duration>)>>> = RefCell::new(None);
}
/// 下一次通知配置注入 EMFILE；消耗後自動解除。
pub fn fail_next_wake() { FAIL_WAKE.with(|v| v.set(true)); }
pub(crate) fn creating_wake() -> PalResult<()> {
    CREATE.with(|v| { if let Some(f) = v.borrow_mut().as_mut() { f(); } });
    if FAIL_WAKE.with(|v| v.replace(false)) { Err(PalError::from_errno(24)) } else { Ok(()) }
}
/// 記錄真正交給 OS 的等待期限（-1 為無期限）：`poll` 的引數，或阻塞 `recv` 時 socket 當下的 `SO_RCVTIMEO`。
pub fn observe_poll(hook: Option<Box<dyn FnMut(i32)>>) { POLL.with(|v| *v.borrow_mut() = hook); }
pub(crate) fn polling(ms: i32) { POLL.with(|v| { if let Some(f) = v.borrow_mut().as_mut() { f(ms); } }); }
/// 阻塞讀取沒有引數可看，期限由 socket 讀回；沒有觀測者時不查詢，不影響系統呼叫計數。
#[cfg(unix)]
pub(crate) fn blocking(timeout: impl Fn() -> std::io::Result<Option<Duration>>) {
    if POLL.with(|v| v.borrow().is_some()) {
        polling(timeout().expect("讀回 SO_RCVTIMEO").map_or(-1, super::timeout_ms));
    }
}
/// 在持有 pending 鎖、進入 condvar 前回報；通知者須經同一把鎖，沒有登記空窗。
pub fn observe_wait(hook: Option<Box<dyn FnMut(Option<Duration>)>>) { WAIT.with(|v| *v.borrow_mut() = hook); }
pub(crate) fn waiting(d: Option<Duration>) { WAIT.with(|v| { if let Some(f) = v.borrow_mut().as_mut() { f(d); } }); }

/// J7、J8：觀察真正的通知配置入口。
pub fn observe_creating_wake(hook: Option<Box<dyn FnMut()>>) { CREATE.with(|v| *v.borrow_mut() = hook); }
/// R2：凍住退避到期事件，只允許真正的停止通知結束 condvar 等待。
pub fn freeze_wait_deadlines() { FREEZE.with(|v| v.set(true)); }
pub(crate) fn wait_timeout(d: Option<Duration>) -> Option<Duration> {
    if FREEZE.with(Cell::get) { d.map(|_| Duration::from_secs(3600)) } else { d }
}
