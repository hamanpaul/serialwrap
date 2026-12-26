//! C5 定向注入；只影響呼叫執行緒，不讀環境、不改正式後端。
use crate::traits::{PalError, PalResult};
use std::cell::{Cell, RefCell};
use std::time::Duration;
thread_local! {
    static FAIL_WAKE: Cell<bool> = const { Cell::new(false) };
    static POLL: RefCell<Option<Box<dyn FnMut(i32)>>> = RefCell::new(None);
    static WAIT: RefCell<Option<Box<dyn FnMut(Option<Duration>)>>> = RefCell::new(None);
}
/// 下一次通知配置注入 EMFILE；消耗後自動解除。
pub fn fail_next_wake() { FAIL_WAKE.with(|v| v.set(true)); }
pub(crate) fn creating_wake() -> PalResult<()> {
    if FAIL_WAKE.with(|v| v.replace(false)) { Err(PalError::from_errno(24)) } else { Ok(()) }
}
/// 記錄真正交給 OS 的 poll 期限（-1 為無期限）。
pub fn observe_poll(hook: Option<Box<dyn FnMut(i32)>>) { POLL.with(|v| *v.borrow_mut() = hook); }
pub(crate) fn polling(ms: i32) { POLL.with(|v| { if let Some(f) = v.borrow_mut().as_mut() { f(ms); } }); }
/// 在持有 pending 鎖、進入 condvar 前回報；通知者須經同一把鎖，沒有登記空窗。
pub fn observe_wait(hook: Option<Box<dyn FnMut(Option<Duration>)>>) { WAIT.with(|v| *v.borrow_mut() = hook); }
pub(crate) fn waiting(d: Option<Duration>) { WAIT.with(|v| { if let Some(f) = v.borrow_mut().as_mut() { f(d); } }); }
