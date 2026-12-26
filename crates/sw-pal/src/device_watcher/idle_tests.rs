//! J10、J11：全部路徑位於暫存目錄；假時鐘不前進，不能靠輪詢取得最後狀態。
use super::*;
use crate::device_source::PosixDeviceSource;
use crate::fakes::clock::FakeClock;
use std::path::Path;
use std::os::unix::fs::symlink;
const GUARD: Duration = Duration::from_secs(30);
fn tick(rx: &Receiver<WatcherEvent>) {
    loop {
        match rx.recv_timeout(GUARD).expect("J10：事件必須叫醒監看，不可等保底") {
            WatcherEvent::Delta { ack, .. } => { ack.unwrap().send(true).unwrap(); }
            WatcherEvent::Tick => return,
            e => panic!("意外事件 {e:?}"),
        }
    }
}
fn delta(rx: &Receiver<WatcherEvent>, expected: Option<&Path>) {
    loop {
        if let WatcherEvent::Delta { snapshot, ack, .. } = rx.recv_timeout(GUARD).expect("J10：漏掉裝置變動") {
            ack.unwrap().send(true).unwrap();
            match expected {
                Some(path) => assert!(snapshot.iter().any(|(_, d)| Path::new(&d.real_path) == path)),
                None => assert!(snapshot.is_empty()),
            }
            return;
        }
    }
}
#[test]
fn j10_missing_directories_create_remove_retarget_and_recreate() {
    let dir = tempfile::tempdir().unwrap();
    let serial = dir.path().join("serial");
    let byid = serial.join("by-id");
    let bypath = serial.join("by-path");
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    let clock = FakeClock::at(0, 0);
    let (tx, rx) = bounded(32);
    let handle = DeviceWatcher::start(Box::new(PosixDeviceSource::new(vec![byid.clone(), bypath.clone()], None)), Duration::from_secs(1), tx, clock);
    tick(&rx);
    std::fs::create_dir(&serial).unwrap();
    std::fs::create_dir(&byid).unwrap();
    symlink(&a, byid.join("dut")).unwrap();
    delta(&rx, Some(&a));
    // 原子改指，同名仍必須產生 changed Delta。
    symlink(&b, dir.path().join("next")).unwrap();
    std::fs::rename(dir.path().join("next"), byid.join("dut")).unwrap();
    delta(&rx, Some(&b));
    std::fs::remove_file(byid.join("dut")).unwrap();
    delta(&rx, None);
    std::fs::remove_dir(&byid).unwrap();
    std::fs::create_dir(&byid).unwrap();
    symlink(&a, byid.join("dut")).unwrap();
    delta(&rx, Some(&a));
    // 逐層建立的另一個監看目錄：別名也要回報。
    std::fs::create_dir(&bypath).unwrap();
    symlink(&a, bypath.join("port")).unwrap();
    loop {
        if let WatcherEvent::Delta { snapshot, ack, .. } = rx.recv_timeout(GUARD).unwrap() {
            ack.unwrap().send(true).unwrap();
            if snapshot.iter().any(|(_, d)| !d.aliases.is_empty()) { break; }
        }
    }
    handle.stop();
}
#[test]
fn j11_rapid_events_always_scan_after_last_event() {
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    std::fs::create_dir(&byid).unwrap();
    let a = dir.path().join("a");
    std::fs::write(&a, "a").unwrap();
    let (tx, rx) = bounded(32);
    let handle = DeviceWatcher::start(Box::new(PosixDeviceSource::new(vec![byid.clone()], None)), Duration::from_secs(1), tx, FakeClock::at(0, 0));
    tick(&rx);
    for _ in 0..50 {
        symlink(&a, byid.join("dut")).unwrap();
        std::fs::remove_file(byid.join("dut")).unwrap();
    }
    symlink(&a, byid.join("last")).unwrap();
    loop {
        if let WatcherEvent::Delta { snapshot, ack, .. } = rx.recv_timeout(GUARD).expect("J11：最後事件後必須再掃描") {
            ack.unwrap().send(true).unwrap();
            if snapshot.iter().any(|(id, _)| id.ends_with("/last")) { break; }
        }
    }
    handle.stop();
}

fn wait_duration(rx: &Receiver<(&'static str, Option<Duration>)>, expected: Duration) {
    loop {
        let (name, duration) = rx.recv_timeout(GUARD).unwrap();
        if name == "device-watcher" { assert_eq!(duration, Some(expected)); return; }
    }
}

#[test]
fn j10_watch_failure_keeps_one_second_poll_and_stop_notification() {
    struct FailingWatch(PosixDeviceSource);
    impl DeviceSource for FailingWatch {
        fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> {
            inotify::FAIL_INIT.with(|flag| flag.set(true));
            self.0.watch_dirs()
        }
        fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> { self.0.scan() }
    }
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    std::fs::create_dir(&byid).unwrap();
    let file = dir.path().join("dut");
    std::fs::write(&file, "a").unwrap();
    let clock = FakeClock::at(0, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, rx) = bounded(32);
    let handle = DeviceWatcher::start(Box::new(FailingWatch(PosixDeviceSource::new(vec![byid.clone()], None))), Duration::from_secs(1), tx, clock.clone());
    tick(&rx);
    wait_duration(&waits, Duration::from_secs(1));
    symlink(&file, byid.join("link")).unwrap();
    clock.advance(Duration::from_millis(999));
    wait_duration(&waits, Duration::from_millis(1));
    assert!(rx.try_recv().is_err(), "未到一秒不得掃描");
    clock.advance(Duration::from_millis(1));
    delta(&rx, Some(&file));
    handle.stop();
}

#[test]
fn j11_rejected_event_retries_at_one_second_without_new_filesystem_event() {
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    std::fs::create_dir(&byid).unwrap();
    let file = dir.path().join("dut");
    std::fs::write(&file, "a").unwrap();
    symlink(&file, byid.join("link")).unwrap();
    let clock = FakeClock::at(0, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, rx) = bounded(32);
    let handle = DeviceWatcher::start(Box::new(PosixDeviceSource::new(vec![byid], None)), Duration::from_secs(1), tx, clock.clone());
    match rx.recv_timeout(GUARD).unwrap() {
        WatcherEvent::Delta { ack, .. } => ack.unwrap().send(false).unwrap(),
        e => panic!("應先收到 Delta：{e:?}"),
    }
    tick(&rx);
    wait_duration(&waits, Duration::from_secs(1));
    clock.advance(Duration::from_secs(1));
    delta(&rx, Some(&file));
    handle.stop();
}

#[test]
fn j10_ancestor_move_and_recreation_rearms_before_final_scan() {
    let dir = tempfile::tempdir().unwrap();
    let serial = dir.path().join("serial");
    let byid = serial.join("by-id");
    std::fs::create_dir_all(&byid).unwrap();
    let file = dir.path().join("dut");
    std::fs::write(&file, "a").unwrap();
    symlink(&file, byid.join("old")).unwrap();
    let (tx, rx) = bounded(32);
    let handle = DeviceWatcher::start(Box::new(PosixDeviceSource::new(vec![byid.clone()], None)), Duration::from_secs(1), tx, FakeClock::at(0, 0));
    delta(&rx, Some(&file));
    std::fs::rename(&serial, dir.path().join("moved")).unwrap();
    delta(&rx, None);
    std::fs::create_dir_all(&byid).unwrap();
    symlink(&file, byid.join("new")).unwrap();
    delta(&rx, Some(&file));
    handle.stop();
}

#[test]
fn j10_fixed_symlink_target_creation_and_removal_wake_scan() {
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    std::fs::create_dir(&byid).unwrap();
    let target = dir.path().join("nodes").join("dut");
    symlink(&target, byid.join("link")).unwrap();
    let clock = FakeClock::at(0, 0);
    let (tx, rx) = bounded(32);
    let handle = DeviceWatcher::start(Box::new(PosixDeviceSource::new(vec![byid], None)), Duration::from_secs(1), tx, clock);
    tick(&rx);
    std::fs::create_dir(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "A").unwrap();
    delta(&rx, Some(&target));
    std::fs::remove_file(&target).unwrap();
    delta(&rx, None);
    handle.stop();
}

#[test]
fn j11_scan_panic_reports_failure_and_backs_off_past_expired_maintenance() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Panics(std::path::PathBuf, Arc<AtomicUsize>);
    impl DeviceSource for Panics {
        fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> { Some(vec![self.0.clone()]) }
        fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            panic!("測試掃描 panic")
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::at(1_000_000_000, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, rx) = bounded(32);
    let (_notify, changed) = bounded(1);
    let scans = Arc::new(AtomicUsize::new(0));
    let handle = DeviceWatcher::start_with_maintenance(Box::new(Panics(dir.path().to_path_buf(), scans.clone())), Duration::from_secs(1), tx, clock.clone(), vec![], Some((changed, Box::new(|_| Some(0)))));
    let event = rx.recv_timeout(Duration::from_secs(2));
    // 舊實作漏送失敗時先結束 watcher，忙迴圈也不留下執行緒。
    let wait = waits.recv_timeout(Duration::from_millis(100));
    if !matches!(event, Ok(WatcherEvent::ScanFailed(_))) {
        handle.stop();
        panic!("panic 必須結算掃描失敗：{event:?}");
    }
    assert_eq!(wait.unwrap().1, Some(Duration::from_secs(1)), "失敗時不可重用已過期維護期限");
    assert_eq!(scans.load(Ordering::SeqCst), 1, "假時鐘未前進不得再次掃描");
    clock.advance(Duration::from_secs(1));
    assert!(matches!(rx.recv_timeout(GUARD).unwrap(), WatcherEvent::ScanFailed(_)));
    wait_duration(&waits, Duration::from_secs(1));
    assert_eq!(scans.load(Ordering::SeqCst), 2, "連續 panic 仍須遵守下一秒期限");
    handle.stop();
}
