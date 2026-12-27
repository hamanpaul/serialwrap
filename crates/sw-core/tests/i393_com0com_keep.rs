//! issue 393：O1～O4、O6；只用記憶體 com0com 與假時鐘。
#![cfg(feature = "test-fakes")]

use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
use std::time::{Duration, Instant};
use sw_core::human_console::hub::{spawn_hub_with, HubCmd, HubHandle, StallGate};
use sw_core::mailbox::{control_channel, data_channel};
use sw_pal::fakes::{clock::FakeClock, console::{FakeConsoleFactory, FakeConsoleRef}};
use sw_pal::traits::PalErrorKind;
use sw_pal::ConsoleKind;

fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < limit, "等待逾時：{what}");
        std::thread::yield_now();
    }
}

struct Rig { hub: HubHandle, fake: FakeConsoleFactory, clock: Arc<FakeClock> }
impl Rig {
    fn new() -> Self {
        let fake = FakeConsoleFactory::new(ConsoleKind::TcpTelnet);
        let clock = FakeClock::at(0, 0);
        let (ct, _cr) = control_channel(128);
        let (dt, _dr) = data_channel(128);
        let hub = spawn_hub_with("COM0".into(), Arc::new(fake.clone()), ct, dt,
            clock.clone(), Arc::new(AtomicU64::new(0))).unwrap();
        Self { hub, fake, clock }
    }
    fn barrier(&self) {
        let gate = Arc::new(StallGate::default());
        self.hub.cmd.try_send(HubCmd::TestStall(gate.clone())).ok().unwrap();
        self.hub.waker.wake();
        wait("hub 已完成前輪", || gate.entered.load(Ordering::Acquire));
        *gate.released.lock().unwrap() = true;
        gate.cond.notify_all();
    }
    fn open(&self) {
        self.hub.cmd.try_send(HubCmd::OpenCom0com { port: "COM22".into(),
            serial_generation: self.hub.serial_generation(),
            close_generation: self.hub.close_generation() }).ok().unwrap();
        self.barrier();
    }
    fn advance(&self, seconds: u64) {
        self.clock.advance(Duration::from_secs(seconds));
        self.barrier();
    }
    fn console(&self) -> FakeConsoleRef { self.fake.com0com_opened().last().unwrap().1.clone() }
    fn rx(&self, bytes: &[u8]) { assert!(self.hub.tap().push(bytes, &|_| {})); self.barrier(); }
}
impl Drop for Rig {
    fn drop(&mut self) {
        self.hub.shutdown();
        self.hub.closed.recv_timeout(Duration::from_secs(30)).unwrap_err();
        if let Some(join) = self.hub.join.lock().unwrap().take() { join.join().unwrap(); }
    }
}

#[test]
fn o1_o2_o6_timeout_drops_display_keeps_handle_and_other_console_progresses() {
    let r = Rig::new(); r.open();
    let serial = r.console();
    r.hub.cmd.try_send(HubCmd::StartListener).ok().unwrap(); r.barrier();
    let tcp = r.fake.connect(); r.barrier();
    serial.set_write_error(Some(PalErrorKind::TimedOut));
    for _ in 0..128 { r.rx(&[b'x'; 8192]); }
    assert!(!serial.closed(), "O1：peer 未開不能關閉 handle");
    assert!(serial.write_attempts() >= 128, "O2：新輸出應再次嘗試");
    assert_eq!(tcp.written_len(), 12 + 128 * 8192, "O2：其他 console 不遺失資料");
    assert!(r.hub.status.ring_display.lock().unwrap().values().all(|n| *n == 0), "O2：逾時顯示應丟棄");
    r.advance(10);
    serial.set_write_error(None); r.rx(b"peer-now-open");
    assert_eq!(serial.written(), b"peer-now-open");
    serial.set_write_error(Some(PalErrorKind::TimedOut)); r.rx(b"peer-closed-again");
    assert!(!serial.closed());
    serial.set_write_error(None); r.rx(b"again");
    assert_eq!(serial.written(), b"peer-now-openagain");
    assert_eq!(r.fake.com0com_opened().len(), 1);
}

#[test]
fn o3_open_failure_retries_with_increasing_delays_and_deduplicates_warning() {
    let r = Rig::new(); r.fake.fail_next_com0com(); r.open();
    assert!(r.fake.com0com_opened().is_empty());
    r.fake.fail_next_com0com(); r.advance(1);
    assert!(r.fake.com0com_opened().is_empty());
    assert_eq!(r.hub.status.warnings.lock().unwrap().len(), 1, "O3：同錯誤不洗版");
    r.advance(1);
    assert!(r.fake.com0com_opened().is_empty(), "O3：第二次須等兩秒");
    r.advance(1);
    assert_eq!(r.fake.com0com_opened().len(), 1, "O3：到期重開");
    let serial = r.console(); serial.hangup(); r.barrier();
    assert!(serial.closed()); r.advance(1);
    assert_eq!(r.fake.com0com_opened().len(), 2, "O3：真正斷線後重開");
}

#[test]
fn o4_explicit_close_close_all_and_shutdown_release_without_reopening() {
    for mode in 0..3 {
        let r = Rig::new(); r.open(); let serial = r.console();
        if mode == 0 {
            let cid = r.hub.status.ring_display.lock().unwrap().keys().next().unwrap().clone();
            r.hub.close(&cid);
        } else if mode == 1 { r.hub.close_all(); } else { r.hub.shutdown(); }
        if mode == 2 { wait("shutdown 釋放 handle", || serial.closed()); }
        else { r.barrier(); r.advance(60); }
        assert!(serial.closed());
        assert_eq!(r.fake.com0com_opened().len(), 1, "O4：主動關閉不重開");
    }
}

#[test]
fn o3_o4_failed_open_close_all_cancels_retry_and_backoff_caps_at_thirty_seconds() {
    let r = Rig::new(); r.fake.fail_next_com0com(); r.open();
    for delay in [1, 2, 4, 8, 16, 30, 30] {
        r.fake.fail_next_com0com(); r.advance(delay);
        assert!(r.fake.com0com_opened().is_empty());
    }
    assert_eq!(r.hub.status.warnings.lock().unwrap().len(), 1);
    r.advance(29);
    assert!(r.fake.com0com_opened().is_empty(), "O3：上限退避尚未到期不能嘗試");
    // 尚未開成也必須取消重開；長時間跳鐘不會把它復活。
    r.hub.close_all(); r.barrier(); r.advance(3600);
    assert!(r.fake.com0com_opened().is_empty());
}

#[test]
fn o4_explicit_close_during_io_retry_cancels_pending_reopen() {
    let r = Rig::new(); r.open();
    let cid = r.hub.status.ring_display.lock().unwrap().keys().next().unwrap().clone();
    r.console().hangup(); r.barrier();
    r.hub.close(&cid); r.barrier(); r.advance(60);
    assert_eq!(r.fake.com0com_opened().len(), 1, "O4：斷線後的明確移除仍須取消重開");
}
