//! manager 經手的序列埠 handle 依實體路徑計數（rulings v053「issue 412、420」Y12，BC-34）。
//!
//! 同一塊板在掃描中改了名稱（例如 by-path 連結晚出現，板子改回宣告它的 YAML target）時，新名稱的開埠必須等到舊名稱下
//! 開啟的所有 handle 都確認關閉，否則兩個 session 會以不同名稱同時開同一個實體裝置。既有的開埠閘門
//! （`UnconfirmedCloses`、保管帳本、`Inner::inflight`）都以名稱為鍵，擋不住改名；這裡改以實體路徑計數，涵蓋所有開埠
//! 來源：動態偵測的預開 handle、actor 的開埠工作、正式 bridge 與退休 bridge。
//!
//! 計數規則：
//! - 呼叫後端開埠**之前**即計入（開埠在途也算持有），開埠失敗扣回。
//! - handle 關閉成功（`CloseReceipt.closed`），或未經關閉即被釋放（handle 或 `CloseToken` 被 drop），扣回。
//! - 關閉失敗（`closed:false`）不扣回並記下：handle 狀態不明，交接維持阻擋（與未確認關閉的既有政策一致，D1 iii）。
//!
//! 只有 manager 登記關注的實體路徑（`watch`，即有待辦的改名交接）才發通知：計數歸零或關閉失敗時經
//! `ManagerNote::DeviceHandlesClosed` 送進 manager 的通知通道（只送無界通道，不取 manager 鎖）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use crossbeam_channel::Sender;
use sw_pal::console_pty::PtySlaveRef;
use sw_pal::traits::{
    CloseImpl, CloseReceipt, CloseToken, DevicePath, IoWaker, OpenError, PalResult, SerialBackend,
    SerialConfig, SerialHandle, SerialLineControl, SerialReader, SerialWriter,
};

use crate::session_core::ManagerNote;

#[derive(Default)]
struct HoldState {
    /// 實體路徑 → 開埠在途或仍開啟的 handle 數。
    held: HashMap<String, usize>,
    /// 曾有 handle 關閉失敗的實體路徑（不再扣回，持續阻擋交接）。
    close_failed: HashSet<String>,
    /// manager 關注的實體路徑 → 關注次數（有待辦的改名交接）。
    watched: HashMap<String, usize>,
}

/// 依實體路徑計數的 handle 帳。
pub(crate) struct HoldTracker {
    state: Mutex<HoldState>,
    notify: Sender<ManagerNote>,
    /// 只供測試（test-fakes）：handle 關閉、計數結算（通知已送出）之後，關閉回條交回呼叫端之前的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    after_close_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl HoldTracker {
    pub(crate) fn new(notify: Sender<ManagerNote>) -> Arc<HoldTracker> {
        Arc::new(HoldTracker {
            state: Mutex::new(HoldState::default()),
            notify,
            #[cfg(feature = "test-fakes")]
            after_close_hook: Mutex::new(None),
        })
    }

    /// 只供測試（test-fakes）：設定 `after_close_hook`。
    #[cfg(feature = "test-fakes")]
    pub(crate) fn set_after_close_hook(&self, hook: Box<dyn FnOnce() + Send>) {
        *self
            .after_close_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    fn state(&self) -> MutexGuard<'_, HoldState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 該實體路徑是否仍有開埠在途或未確認關閉的 handle。
    pub(crate) fn is_held(&self, real_path: &str) -> bool {
        self.state().held.get(real_path).is_some_and(|n| *n > 0)
    }

    /// 該實體路徑是否曾有 handle 關閉失敗。
    pub(crate) fn close_failed(&self, real_path: &str) -> bool {
        self.state().close_failed.contains(real_path)
    }

    /// 開始關注該實體路徑：之後計數歸零或關閉失敗時通知 manager。
    pub(crate) fn watch(&self, real_path: &str) {
        *self
            .state()
            .watched
            .entry(real_path.to_string())
            .or_insert(0) += 1;
    }

    /// 解除一次關注（與 `watch` 成對）。
    pub(crate) fn unwatch(&self, real_path: &str) {
        let mut st = self.state();
        if let Some(n) = st.watched.get_mut(real_path) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.watched.remove(real_path);
            }
        }
    }

    fn acquire(&self, real_path: &str) {
        *self.state().held.entry(real_path.to_string()).or_insert(0) += 1;
    }

    fn release(&self, real_path: &str) {
        let notify = {
            let mut st = self.state();
            let remaining = match st.held.get_mut(real_path) {
                Some(n) => {
                    *n = n.saturating_sub(1);
                    *n
                }
                None => 0,
            };
            if remaining == 0 {
                st.held.remove(real_path);
            }
            remaining == 0 && st.watched.contains_key(real_path)
        };
        if notify {
            let _ = self.notify.send(ManagerNote::DeviceHandlesClosed {
                real_path: real_path.to_string(),
                close_failed: false,
            });
        }
    }

    fn mark_close_failed(&self, real_path: &str) {
        let notify = {
            let mut st = self.state();
            st.close_failed.insert(real_path.to_string());
            st.watched.contains_key(real_path)
        };
        if notify {
            let _ = self.notify.send(ManagerNote::DeviceHandlesClosed {
                real_path: real_path.to_string(),
                close_failed: true,
            });
        }
    }
}

/// 一個開埠在途或已開啟的 handle 的計數；釋放（drop）即扣回，關閉失敗改為記下、不扣回。
struct HoldGuard {
    tracker: Arc<HoldTracker>,
    real_path: String,
    settled: bool,
}

impl HoldGuard {
    fn acquire(tracker: &Arc<HoldTracker>, real_path: &str) -> HoldGuard {
        tracker.acquire(real_path);
        HoldGuard {
            tracker: tracker.clone(),
            real_path: real_path.to_string(),
            settled: false,
        }
    }

    /// 依關閉回條結算：關閉成功扣回，失敗記下並維持計數。
    fn settle(mut self, receipt: &CloseReceipt) {
        if !receipt.closed {
            self.settled = true;
            self.tracker.mark_close_failed(&self.real_path);
        }
    }
}

impl Drop for HoldGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.tracker.release(&self.real_path);
        }
    }
}

/// 包裝 manager 的序列埠後端，所有開埠都經 `HoldTracker` 計數。
pub(crate) struct TrackedSerial {
    inner: Arc<dyn SerialBackend>,
    tracker: Arc<HoldTracker>,
}

impl TrackedSerial {
    pub(crate) fn new(inner: Arc<dyn SerialBackend>, tracker: Arc<HoldTracker>) -> TrackedSerial {
        TrackedSerial { inner, tracker }
    }
}

impl SerialBackend for TrackedSerial {
    fn open_exclusive(
        &self,
        dev: &DevicePath,
        cfg: &SerialConfig,
    ) -> Result<Box<dyn SerialHandle>, OpenError> {
        let guard = HoldGuard::acquire(&self.tracker, &dev.0);
        let inner = self.inner.open_exclusive(dev, cfg)?;
        Ok(Box::new(TrackedHandle { inner, guard }))
    }
}

struct TrackedHandle {
    inner: Box<dyn SerialHandle>,
    guard: HoldGuard,
}

impl SerialHandle for TrackedHandle {
    fn split(
        self: Box<Self>,
    ) -> (
        Box<dyn SerialReader>,
        Box<dyn SerialWriter>,
        Arc<dyn IoWaker>,
        CloseToken,
    ) {
        let TrackedHandle { inner, guard } = *self;
        let (reader, writer, waker, token) = inner.split();
        let close = TrackedClose {
            inner: token.into_impl(),
            guard,
        };
        (reader, writer, waker, CloseToken::new(Box::new(close)))
    }

    fn set_baud(&self, baud: u32) -> PalResult<()> {
        self.inner.set_baud(baud)
    }

    fn mirror_termios_from(&self, pty: &PtySlaveRef, fallback_baud: Option<u32>) -> PalResult<()> {
        self.inner.mirror_termios_from(pty, fallback_baud)
    }

    fn line_control(&self) -> Arc<dyn SerialLineControl> {
        self.inner.line_control()
    }

    fn is_alive(&self) -> bool {
        self.inner.is_alive()
    }
}

struct TrackedClose {
    inner: Box<dyn CloseImpl>,
    guard: HoldGuard,
}

impl CloseImpl for TrackedClose {
    fn is_alive(&self) -> bool {
        self.inner.is_alive()
    }

    fn configure(&self, cfg: &SerialConfig) -> PalResult<()> {
        self.inner.configure(cfg)
    }

    fn close(self: Box<Self>) -> CloseReceipt {
        let TrackedClose { inner, guard } = *self;
        #[cfg(feature = "test-fakes")]
        let tracker = guard.tracker.clone();
        let receipt = inner.close();
        guard.settle(&receipt);
        #[cfg(feature = "test-fakes")]
        {
            // 先取出再呼叫：鉤子執行期間不持鎖。
            let hook = tracker
                .after_close_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(hook) = hook {
                hook();
            }
        }
        receipt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_pal::fakes::serial::FakeSerialBackend;
    use sw_pal::traits::PalError;

    const PATH: &str = "/dev/hold0";

    fn cfg() -> SerialConfig {
        SerialConfig::from_uart_profile(115_200, 8, "N", 1, "none", false)
    }

    fn rig() -> (
        TrackedSerial,
        sw_pal::fakes::serial::FakeDevice,
        Arc<HoldTracker>,
        crossbeam_channel::Receiver<ManagerNote>,
    ) {
        let fake = FakeSerialBackend::new();
        let dev = fake.add_device(PATH);
        let (tx, rx) = crossbeam_channel::unbounded();
        let tracker = HoldTracker::new(tx);
        (TrackedSerial::new(fake, tracker.clone()), dev, tracker, rx)
    }

    fn open(serial: &TrackedSerial) -> Box<dyn SerialHandle> {
        serial
            .open_exclusive(&DevicePath(PATH.into()), &cfg())
            .unwrap_or_else(|_| panic!("開埠失敗"))
    }

    #[test]
    fn close_releases_and_notifies_watched_path() {
        let (serial, _dev, tracker, rx) = rig();
        tracker.watch(PATH);
        let (r, w, _waker, token) = open(&serial).split();
        assert!(tracker.is_held(PATH));
        assert!(rx.try_recv().is_err(), "仍開啟時不通知");
        assert!(token.close(r, w).closed);
        assert!(!tracker.is_held(PATH));
        assert_eq!(
            rx.try_recv().ok(),
            Some(ManagerNote::DeviceHandlesClosed {
                real_path: PATH.into(),
                close_failed: false
            })
        );
    }

    #[test]
    fn unwatched_path_is_counted_without_notification() {
        let (serial, _dev, tracker, rx) = rig();
        let handle = open(&serial);
        assert!(tracker.is_held(PATH));
        drop(handle);
        assert!(!tracker.is_held(PATH), "未經關閉即釋放也扣回");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn failed_open_is_not_counted() {
        let (serial, dev, tracker, _rx) = rig();
        let _held = open(&serial);
        assert!(serial
            .open_exclusive(&DevicePath(PATH.into()), &cfg())
            .is_err());
        assert_eq!(dev.open_attempts(), 2);
        drop(_held);
        assert!(!tracker.is_held(PATH), "開埠失敗不留下計數");
    }

    #[test]
    fn failed_close_keeps_path_held_and_reports() {
        let (serial, dev, tracker, rx) = rig();
        tracker.watch(PATH);
        let (r, w, _waker, token) = open(&serial).split();
        dev.fail_close(PalError::io(5, "[Errno 5] Input/output error"));
        assert!(!token.close(r, w).closed);
        assert!(tracker.is_held(PATH), "關閉失敗維持阻擋");
        assert!(tracker.close_failed(PATH));
        assert_eq!(
            rx.try_recv().ok(),
            Some(ManagerNote::DeviceHandlesClosed {
                real_path: PATH.into(),
                close_failed: true
            })
        );
    }

    #[test]
    fn dropped_close_token_releases() {
        let (serial, _dev, tracker, _rx) = rig();
        let (r, w, _waker, token) = open(&serial).split();
        drop(r);
        drop(w);
        drop(token);
        assert!(!tracker.is_held(PATH));
    }
}
