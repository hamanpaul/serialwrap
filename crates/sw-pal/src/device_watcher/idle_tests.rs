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
    symlink(&b, byid.join("next")).unwrap();
    std::fs::rename(byid.join("next"), byid.join("dut")).unwrap();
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
