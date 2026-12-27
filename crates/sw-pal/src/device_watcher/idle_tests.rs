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
    struct Panics(Arc<AtomicUsize>);
    impl DeviceSource for Panics {
        fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> { Some(vec![]) }
        fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            panic!("測試掃描 panic")
        }
    }
    let clock = FakeClock::at(1_000_000_000, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, rx) = bounded(32);
    let (_notify, changed) = bounded(1);
    let scans = Arc::new(AtomicUsize::new(0));
    let handle = DeviceWatcher::start_with_maintenance(Box::new(Panics(scans.clone())), Duration::from_secs(1), tx, clock.clone(), vec![], Some((changed, Box::new(|_, _| Some(0)))));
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


/// J14～J16：以正式掃描器觀察事件，不讓假時鐘推進到保底。
fn j14_change(dirs: Vec<std::path::PathBuf>, change: impl FnOnce(), expected: &Path) {
    let (tx, rx) = bounded(32);
    let handle = DeviceWatcher::start(Box::new(PosixDeviceSource::new(dirs, None)), Duration::from_secs(1), tx, FakeClock::at(0, 0));
    tick(&rx);
    change();
    let limit = std::time::Instant::now() + Duration::from_secs(2);
    let found = loop {
        match rx.recv_timeout(limit.saturating_duration_since(std::time::Instant::now())) {
            Ok(WatcherEvent::Delta { snapshot, ack, .. }) => {
                ack.unwrap().send(true).unwrap();
                if snapshot.iter().any(|(_, d)| Path::new(&d.real_path) == expected) { break true; }
            }
            Ok(_) => {},
            Err(_) => break false,
        }
    };
    handle.stop();
    assert!(found, "J14：不得等保底才發現 {expected:?}");
}

#[test]
fn j14_relative_directory_observes_new_device() {
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    std::fs::create_dir(&byid).unwrap();
    let node = dir.path().join("node");
    std::fs::write(&node, "a").unwrap();
    let cwd = std::env::current_dir().unwrap();
    let mut relative = std::path::PathBuf::new();
    for _ in cwd.ancestors().skip(1) { relative.push(".."); }
    relative.push(byid.strip_prefix("/").unwrap());
    j14_change(vec![relative], || symlink(&node, byid.join("dut")).unwrap(), &node);
}

#[test]
fn j15_kernel_resolves_parent_after_directory_symlink_before_dotdot() {
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    let boards = dir.path().join("boards");
    std::fs::create_dir(&byid).unwrap();
    std::fs::create_dir_all(boards.join("sub")).unwrap();
    symlink(boards.join("sub"), dir.path().join("hop")).unwrap();
    symlink(dir.path().join("hop/../node"), byid.join("dut")).unwrap();
    let node = boards.join("node");
    j14_change(vec![byid], || std::fs::write(&node, "a").unwrap(), &node);
}

#[test]
fn j14_directory_alias_never_filters_other_names() {
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    let alias = dir.path().join("alias");
    std::fs::create_dir(&byid).unwrap();
    symlink(&byid, &alias).unwrap();
    symlink(alias.join("fixed"), byid.join("dut")).unwrap();
    let node = dir.path().join("node");
    std::fs::write(&node, "a").unwrap();
    j14_change(vec![byid.clone()], || symlink(&node, byid.join("other")).unwrap(), &node);
}

#[test]
fn j16_changing_directory_set_rescans_then_yields_after_five() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Growing { root: std::path::PathBuf, scans: Arc<AtomicUsize> }
    impl DeviceSource for Growing {
        fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> { Some(vec![self.root.join("a/b/c/d/e/f/g/h/by-id")]) }
        fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
            let count = self.scans.fetch_add(1, Ordering::SeqCst) + 1;
            let mut path = self.root.clone();
            for part in ["a", "b", "c", "d", "e", "f", "g", "h", "by-id"].iter().take(count) { path.push(part); }
            std::fs::create_dir_all(path).unwrap();
            Ok(vec![])
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let scans = Arc::new(AtomicUsize::new(0));
    let clock = FakeClock::at(0, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, _rx) = bounded(64);
    let handle = DeviceWatcher::start(Box::new(Growing { root: dir.path().into(), scans: scans.clone() }), Duration::from_secs(1), tx, clock);
    let wait = waits.recv_timeout(Duration::from_secs(2)).unwrap();
    let count = scans.load(Ordering::SeqCst);
    handle.stop();
    assert_eq!(count, 5, "J16：目錄集合改變後必須重掃，連續最多五次");
    assert_eq!(wait, ("device-watcher", Some(Duration::from_millis(50))), "J16：持續變動時須讓出合併間隔");
}

#[test]
fn j17_scan_failure_at_2800ms_preserves_3000ms_deadline() {
    struct Fails;
    impl DeviceSource for Fails {
        fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> { Some(vec![]) }
        fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> { Err(crate::traits::PalError::from_errno(5)) }
    }
    let clock = FakeClock::at(2_800_000_000, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, rx) = bounded(32);
    let (_notify, changed) = bounded(1);
    let handle = DeviceWatcher::start_with_maintenance(Box::new(Fails), Duration::from_secs(1), tx, clock.clone(), vec![], Some((changed, Box::new(|_, _| Some(3_000_000_000)))));
    assert!(matches!(rx.recv_timeout(GUARD).unwrap(), WatcherEvent::ScanFailed(_)));
    let first = waits.recv_timeout(GUARD).unwrap();
    if first.1 != Some(Duration::from_millis(200)) { handle.stop(); panic!("J17：應保留 3.0 秒期限：{first:?}"); }
    clock.advance(Duration::from_millis(200));
    assert!(matches!(rx.recv_timeout(GUARD).unwrap(), WatcherEvent::ScanFailed(_)));
    wait_duration(&waits, Duration::from_secs(1));
    assert!(rx.try_recv().is_err(), "已過期的期限不能忙迴圈");
    handle.stop();
}


#[test]
fn j32_ancestor_unrelated_names_do_not_wake() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    std::fs::create_dir(&byid).unwrap();
    let watch = inotify::Watch::new(vec![byid.clone()]).unwrap();
    // J32 明示取代舊 J14 的全收規則：只忽略上層無關名稱。
    let unrelated = dir.path().join("unrelated");
    std::fs::write(&unrelated, "a").unwrap();
    let created = watch.events.recv_timeout(Duration::from_secs(1));
    std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o600)).unwrap();
    let attributed = watch.events.recv_timeout(Duration::from_secs(1));
    assert!(created.is_err(), "J32：上層無關新增不喚醒");
    assert!(attributed.is_err(), "J32：上層無關屬性不喚醒");
    // 過濾之後監看仍在運作，不是因為停擺才沒有事件。
    std::fs::write(byid.join("dut"), "a").unwrap();
    watch.events.recv_timeout(GUARD).expect("裝置目錄的事件仍需通知");
    drop(watch);
}


/// J14 在 J32 之後仍有效的部分：裝置節點的父目錄（by-id）不依名稱過濾，新增與屬性都要通知。
#[test]
fn j14_parent_unrelated_name_and_attributes_are_events() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    std::fs::create_dir(&byid).unwrap();
    let watch = inotify::Watch::new(vec![byid.clone()]).unwrap();
    let unrelated = byid.join("unrelated");
    std::fs::write(&unrelated, "a").unwrap();
    watch.events.recv_timeout(GUARD).expect("J14：新增事件不依名稱過濾");
    // 寫檔會連帶產生多個事件；收到靜止後才改屬性，避免把前一步的事件當成屬性事件。
    while watch.events.recv_timeout(Duration::from_millis(200)).is_ok() {}
    std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o600)).unwrap();
    watch.events.recv_timeout(GUARD).expect("J14：屬性事件不依名稱過濾");
    drop(watch);
}


#[test]
fn j15_outer_ancestor_replaced_while_parked_observes_new_tree() {
    let dir = tempfile::tempdir().unwrap();
    let dev = dir.path().join("dev");
    let byid = dev.join("serial/by-id");
    std::fs::create_dir_all(&byid).unwrap();
    let node = dir.path().join("node");
    std::fs::write(&node, "a").unwrap();
    let clock = FakeClock::at(0, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, rx) = bounded(32);
    let handle = DeviceWatcher::start(Box::new(PosixDeviceSource::new(vec![byid.clone()], None)), Duration::from_secs(1), tx, clock);
    tick(&rx);
    wait_duration(&waits, Duration::from_secs(30));
    // 搬的是受監看 serial、by-id 的祖先，不會產生它們自身的 MOVE_SELF。
    std::fs::rename(&dev, dir.path().join("dev.old")).unwrap();
    std::fs::create_dir_all(&byid).unwrap();
    symlink(&node, byid.join("dut")).unwrap();
    let limit = std::time::Instant::now() + Duration::from_secs(2);
    let found = loop {
        match rx.recv_timeout(limit.saturating_duration_since(std::time::Instant::now())) {
            Ok(WatcherEvent::Delta { snapshot, ack, .. }) => {
                ack.unwrap().send(true).unwrap();
                if snapshot.iter().any(|(_, d)| Path::new(&d.real_path) == node) { break true; }
            }
            Ok(_) => {},
            Err(_) => break false,
        }
    };
    handle.stop();
    assert!(found, "J15：一般沙箱祖先換名後，新樹插入不得依賴保底");
}

struct J17Fails(std::path::PathBuf, Option<Sender<(u64, Duration)>>);
impl DeviceSource for J17Fails {
    fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> {
        COALESCE_WAIT.with(|observer| *observer.borrow_mut() = self.1.clone());
        Some(vec![self.0.clone()])
    }
    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> { Err(crate::traits::PalError::from_errno(5)) }
}

#[test]
fn j17_file_event_at_2990ms_keeps_3000ms_deadline() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    std::fs::create_dir(&byid).unwrap();
    let unrelated = byid.join("unrelated");
    std::fs::write(&unrelated, "a").unwrap();
    let clock = FakeClock::at(2_800_000_000, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, rx) = bounded(32);
    let (_notify, changed) = bounded(1);
    let (observe, coalescing) = crossbeam_channel::unbounded();
    let handle = DeviceWatcher::start_with_maintenance(Box::new(J17Fails(byid, Some(observe))), Duration::from_secs(1), tx, clock.clone(), vec![], Some((changed, Box::new(|_, _| Some(3_000_000_000)))));
    assert!(matches!(rx.recv_timeout(GUARD).unwrap(), WatcherEvent::ScanFailed(_)));
    wait_duration(&waits, Duration::from_millis(200));
    clock.advance(Duration::from_millis(190));
    std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o600)).unwrap();
    // 祖先也收全名稱事件，其他平行案例可能已在 2.8 秒送出合併觀察。
    // 只以工作執行緒在 2.990 秒後真正進入合併的取樣驗證 10 ms。
    let wait = loop {
        let observed = coalescing.recv_timeout(GUARD).unwrap();
        if observed.0 >= 2_990_000_000 { break observed; }
    };
    if wait.1 != Duration::from_millis(10) {
        handle.stop();
        panic!("J17：事件合併不得延後剩餘 10 ms 的維護期限：{wait:?}");
    }
    assert!(rx.try_recv().is_err(), "尚未到期限且仍在合併，不得提前掃描");
    clock.advance(Duration::from_millis(10));
    assert!(matches!(rx.recv_timeout(GUARD).unwrap(), WatcherEvent::ScanFailed(_)));
    loop {
        let (_, duration) = waits.recv_timeout(GUARD).unwrap();
        if duration == Some(Duration::from_secs(1)) { break; }
    }
    handle.stop();
}

#[test]
fn j17_maintenance_notification_shortens_active_coalesce() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let byid = dir.path().join("by-id");
    std::fs::create_dir(&byid).unwrap();
    let unrelated = byid.join("unrelated");
    std::fs::write(&unrelated, "a").unwrap();
    let clock = FakeClock::at(2_990_000_000, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, rx) = bounded(32);
    let (notify, changed) = bounded(1);
    let due = Arc::new(AtomicU64::new(u64::MAX));
    let next = due.clone();
    let handle = DeviceWatcher::start_with_maintenance(Box::new(J17Fails(byid, None)), Duration::from_secs(1), tx, clock.clone(), vec![], Some((changed, Box::new(move |_, _| {
        let at = next.load(Ordering::SeqCst);
        (at != u64::MAX).then_some(at)
    }))));
    assert!(matches!(rx.recv_timeout(GUARD).unwrap(), WatcherEvent::ScanFailed(_)));
    wait_duration(&waits, Duration::from_secs(1));
    std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o600)).unwrap();
    wait_duration(&waits, Duration::from_millis(50));
    due.store(3_000_000_000, Ordering::SeqCst);
    notify.send(()).unwrap();
    let wait = waits.recv_timeout(GUARD);
    if !matches!(wait, Ok(("device-watcher", Some(left))) if left == Duration::from_millis(10)) {
        handle.stop();
        panic!("J17：維護通知必須中斷合併並改用較早期限：{wait:?}");
    }
    assert!(rx.try_recv().is_err(), "J17：維護通知應重算等待，不能先完成整段合併及掃描");
    clock.advance(Duration::from_millis(10));
    assert!(matches!(rx.recv_timeout(GUARD).unwrap(), WatcherEvent::ScanFailed(_)));
    wait_duration(&waits, Duration::from_secs(1));
    handle.stop();
}

#[test]
fn j16_changing_set_after_expired_poll_deadline_still_yields() {
    struct Moving {
        root: std::path::PathBuf,
        count: usize,
        runaway: Sender<()>,
    }
    impl DeviceSource for Moving {
        fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> { Some(vec![self.root.join("by-id")]) }
        fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
            self.count += 1;
            if self.count > 1 {
                let link = self.root.join("by-id/dut");
                if link.symlink_metadata().is_ok() { std::fs::remove_file(&link).unwrap(); }
                symlink(self.root.join(if self.count % 2 == 0 { "a/node" } else { "b/node" }), link).unwrap();
            }
            if self.count == 7 { self.runaway.send(()).unwrap(); }
            Ok(vec![])
        }
    }
    let dir = tempfile::tempdir().unwrap();
    for name in ["by-id", "a", "b"] { std::fs::create_dir(dir.path().join(name)).unwrap(); }
    let clock = FakeClock::at(0, 0);
    let waits = clock.subscribe_idle_waits();
    let (tx, _rx) = crossbeam_channel::unbounded();
    let (runaway, seventh) = bounded(1);
    let handle = DeviceWatcher::start(Box::new(Moving { root: dir.path().into(), count: 0, runaway }), Duration::from_secs(1), tx, clock.clone());
    wait_duration(&waits, Duration::from_secs(30));
    clock.advance(Duration::from_secs(30));
    let wait = select! {
        recv(waits) -> wait => wait.ok(),
        recv(seventh) -> _ => None,
        default(GUARD) => None,
    };
    handle.stop();
    assert_eq!(wait, Some(("device-watcher", Some(Duration::from_millis(50)))),
        "J16：五次重掃已結算舊期限，持續變動仍須等待，不得沿用到期的保底忙迴圈");
}
