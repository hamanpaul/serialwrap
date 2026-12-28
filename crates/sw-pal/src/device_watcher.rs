//! DeviceWatcher（arch §4.3，P5-T5）。thread 名 `serialwrap-device-watcher`。
use std::any::Any;
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{bounded, select, Receiver, RecvTimeoutError, Sender};

use crate::traits::{Clock, DeviceInfo, DeviceSource, PalResult, WatcherEvent};

/// 裝置輪詢 watcher（arch §4.3）。
pub struct DeviceWatcher;

/// watcher thread 的控制柄。
pub struct WatcherHandle {
    stop_tx: Sender<()>,
    done_rx: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
#[path = "device_watcher/inotify.rs"]
mod inotify;

/// J11：消費者真正有待辦時才給下一個掃描期限；通知用於新增待辦。
/// J20：查詢的第二參數是固定實時截止；到期或收到停止／變動通知即返回。
pub type Maintenance = (Receiver<()>, Box<dyn Fn(&Receiver<()>, Option<std::time::Instant>) -> Option<u64> + Send>);

const STOP_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(all(test, target_os = "linux", feature = "test-fakes"))]
thread_local! {
    // 回歸在合併入口取樣，避免把較早的普通等待誤認為檔案事件後的等待。
    static COALESCE_WAIT: std::cell::RefCell<Option<Sender<(u64, Duration)>>> = const { std::cell::RefCell::new(None) };
}

impl DeviceWatcher {
    /// 未提供既有快照時，以空集合為基線啟動 watcher。
    pub fn start(
        src: Box<dyn DeviceSource>,
        poll: Duration,
        tx: Sender<WatcherEvent>,
        clock: Arc<dyn Clock>,
    ) -> WatcherHandle {
        Self::start_with_baseline(src, poll, tx, clock, Vec::new())
    }

    /// 以呼叫端已完成 rank 的初始掃描快照作為基線（DF-14）。
    pub fn start_with_baseline(
        src: Box<dyn DeviceSource>,
        poll: Duration,
        tx: Sender<WatcherEvent>,
        clock: Arc<dyn Clock>,
        baseline: Vec<(String, DeviceInfo)>,
    ) -> WatcherHandle {
        Self::start_with_maintenance(src, poll, tx, clock, baseline, None)
    }

    pub fn start_with_maintenance(
        mut src: Box<dyn DeviceSource>, poll: Duration, tx: Sender<WatcherEvent>,
        clock: Arc<dyn Clock>, baseline: Vec<(String, DeviceInfo)>, maintenance: Option<Maintenance>,
    ) -> WatcherHandle {
        let (stop_tx, stop_rx) = bounded(1);
        let (done_tx, done_rx) = bounded(1);
        let thread = thread::Builder::new()
            .name("serialwrap-device-watcher".into())
            .spawn(move || {
                // 先訂閱時鐘及掛監看，之後才掃描。掛載空窗中的事件一定由後續掃描收進來。
                let changed = clock.subscribe_changes();
                let maintenance_rx = maintenance.as_ref().map(|m| m.0.clone()).unwrap_or_else(crossbeam_channel::never);
                #[cfg(target_os = "linux")]
                let mut watch = src.watch_dirs().and_then(|dirs| match inotify::Watch::new(dirs) {
                    Ok(watch) => Some(watch),
                    Err(error) => { watch_warning(&error); None }
                });
                let mut previous = baseline;
                let poll_stop_rx = stop_rx.clone();
                let mut coalesce = false;
                let mut coalesce_until = None;
                let mut coalesce_after_scan = false;
                let mut deadline = u64::MAX;
                let mut failed_at = None;
                'watcher: loop {
                    if coalesce {
                        // J17：合併沿用絕對掃描期限；通知可提早期限，但不延長合併窗口。
                        let window = Duration::from_millis(50);
                        #[cfg(target_os = "linux")]
                        let ignore_through = if coalesce_after_scan { Some(clock.mono_ns()) } else { failed_at };
                        let until = coalesce_until.take().unwrap_or_else(|| std::time::Instant::now() + window);
                        let mut remaining = window;
                        loop {
                            #[cfg(target_os = "linux")]
                            if watch.is_some() {
                                // 查詢與實際等待共用固定截止；較早的維護期限也限制查詢。
                                let query_until = until.min(std::time::Instant::now() + Duration::from_nanos(deadline.saturating_sub(clock.mono_ns())));
                                if let Some(at) = maintenance.as_ref().and_then(|m| (m.1)(&poll_stop_rx, Some(query_until))) {
                                    if ignore_through.is_none_or(|done| at > done) { deadline = deadline.min(at); }
                                }
                            }
                            if std::time::Instant::now() >= until { break; }
                            let left = remaining.min(Duration::from_nanos(deadline.saturating_sub(clock.mono_ns())));
                            if left.is_zero() { break; }
                            #[cfg(feature = "test-fakes")]
                            clock.observe_idle_wait("device-watcher", Some(left));
                            #[cfg(all(test, target_os = "linux", feature = "test-fakes"))]
                            COALESCE_WAIT.with(|observer| {
                                if let Some(tx) = observer.borrow().as_ref() { let _ = tx.send((clock.mono_ns(), left)); }
                            });
                            select! {
                                recv(poll_stop_rx) -> _ => break 'watcher,
                                recv(maintenance_rx) -> _ => {},
                                recv(changed) -> _ => {},
                                default(left.min(until.saturating_duration_since(std::time::Instant::now()))) => break,
                            }
                            remaining = until.saturating_duration_since(std::time::Instant::now());
                        }
                        #[cfg(target_os = "linux")]
                        if let Some(active) = &watch { let _ = active.events.try_recv(); }
                    }
                    coalesce = false;
                    coalesce_after_scan = false;
                    let mut retry = false;
                    failed_at = None;
                    // J16：每掃之後重算監看集合；更新後再掃，連續最多五次。
                    for pass in 0..5 {
                        if !poll_stop_rx.is_empty() { break 'watcher; }
                        let result = catch_unwind(AssertUnwindSafe(|| {
                            Self::poll_once(src.as_mut(), &mut previous, &tx, &poll_stop_rx, &mut retry)
                        }));
                        match result {
                            Ok(true) => {}
                            Ok(false) => break 'watcher,
                            Err(error) => {
                                retry = true;
                                crate::diag::warn_line_with_file_text(
                                    &format!("WARNING device watcher tick 例外，略過本輪：{}", panic_message(error.as_ref())),
                                    "WARNING device watcher tick 例外，略過本輪",
                                );
                                if !send_or_stop(&tx, &poll_stop_rx, WatcherEvent::ScanFailed(crate::traits::PalError::from_errno(5))) { break 'watcher; }
                            }
                        }
                        if retry { failed_at = Some(clock.mono_ns()); }
                        #[cfg(target_os = "linux")]
                        if let Some(active) = watch.as_mut() {
                            match active.refresh() {
                                Ok(true) if !retry => { coalesce = pass == 4; continue; },
                                Ok(_) => {},
                                Err(error) => { watch_warning(&error); watch = None; },
                            }
                        }
                        break;
                    }
                    if coalesce {
                        // J16：本輪五次掃描已處理舊期限，讓出窗口後才繼續收斂。
                        deadline = u64::MAX;
                        coalesce_after_scan = true;
                        continue;
                    }

                    #[cfg(target_os = "linux")]
                    let event_rx = watch.as_ref().map(|w| w.events.clone()).unwrap_or_else(crossbeam_channel::never);
                    #[cfg(not(target_os = "linux"))]
                    let event_rx: Receiver<()> = crossbeam_channel::never();
                    #[cfg(target_os = "linux")]
                    let event_driven = watch.is_some();
                    #[cfg(not(target_os = "linux"))]
                    let event_driven = false;
                    let interval = if event_driven && !retry { Duration::from_secs(30) } else { poll };
                    deadline = failed_at.unwrap_or_else(|| clock.mono_ns()).saturating_add(interval.as_nanos().min(u64::MAX as u128) as u64);
                    loop {
                        if event_driven {
                            if let Some(at) = maintenance.as_ref().and_then(|m| (m.1)(&poll_stop_rx, None)) {
                                // J17：只忽略失敗當下已過期的工作，未來期限仍可提早重試。
                                if failed_at.is_none_or(|failed| at > failed) { deadline = deadline.min(at); }
                            }
                        }
                        if !poll_stop_rx.is_empty() { let _ = done_tx.send(()); return; }
                        let now = clock.mono_ns();
                        if now >= deadline { break; }
                        let left = Duration::from_nanos(deadline - now);
                        #[cfg(feature = "test-fakes")]
                        clock.observe_idle_wait("device-watcher", Some(left));
                        select! {
                            recv(poll_stop_rx) -> _ => { let _ = done_tx.send(()); return; },
                            recv(event_rx) -> event => {
                                if event.is_err() {
                                    #[cfg(target_os = "linux")]
                                    { watch_warning(&crate::traits::PalError::from_errno(5)); watch = None; }
                                }
                                coalesce = event.is_ok();
                                // J20：收到第一個事件便固定截止，不把 manager 查詢時間加回窗口。
                                coalesce_until = coalesce.then(|| std::time::Instant::now() + Duration::from_millis(50));
                                break;
                            },
                            recv(maintenance_rx) -> _ => {},
                            recv(changed) -> _ => {},
                            default(left) => {},
                        }
                    }
                }
                let _ = done_tx.send(());
            })
            .expect("無法建立 serialwrap-device-watcher thread");

        WatcherHandle {
            stop_tx,
            done_rx,
            thread: Some(thread),
        }
    }

    pub fn initial_scan(src: &mut dyn DeviceSource) -> PalResult<Vec<(String, DeviceInfo)>> {
        src.scan()
    }

    /// 差異演算法照 07 §1.4：`added` 先 sorted(cur−prev)、`changed` 的 cur 接在後；`removed` 先 sorted(prev−cur)、`changed` 的 prev 接在後。
    /// `changed`＝同一 by_id 的 `real_path` 或 `aliases` 不同（rulings v053 Y12：udev 常先建 by-id、稍後才建 by-path，
    /// 別名出現或消失也要送 Delta，manager 才能把同一塊板對回宣告它的 target）。
    pub fn diff(
        prev: &[(String, DeviceInfo)],
        cur: &[(String, DeviceInfo)],
    ) -> (Vec<DeviceInfo>, Vec<DeviceInfo>) {
        let prev_by_id = snapshot_by_id(prev);
        let cur_by_id = snapshot_by_id(cur);

        let mut added = Vec::new();
        let mut changed_added = Vec::new();
        for (by_id, info) in &cur_by_id {
            match prev_by_id.get(*by_id) {
                None => added.push((*info).clone()),
                Some(old) if device_changed(old, info) => changed_added.push((*info).clone()),
                Some(_) => {}
            }
        }

        let mut removed = Vec::new();
        let mut changed_removed = Vec::new();
        for (by_id, info) in &prev_by_id {
            match cur_by_id.get(*by_id) {
                None => removed.push((*info).clone()),
                Some(new) if device_changed(info, new) => changed_removed.push((*info).clone()),
                Some(_) => {}
            }
        }

        added.extend(changed_added);
        removed.extend(changed_removed);
        (added, removed)
    }

    fn poll_once(
        src: &mut dyn DeviceSource,
        previous: &mut Vec<(String, DeviceInfo)>,
        tx: &Sender<WatcherEvent>,
        stop_rx: &Receiver<()>,
        retry: &mut bool,
    ) -> bool {
        let current = match src.scan() {
            Ok(current) => current,
            Err(error) => {
                *retry = true;
                crate::diag::warn_line(&format!(
                    "WARNING device watcher tick 失敗，略過本輪：{}",
                    error.py_message
                ));
                return send_or_stop(tx, stop_rx, WatcherEvent::ScanFailed(error));
            }
        };

        let (added, removed) = Self::diff(previous, &current);
        if added.is_empty() && removed.is_empty() {
            *previous = current;
        } else {
            let (ack_tx, ack_rx) = bounded(1);
            if !send_or_stop(
                tx,
                stop_rx,
                WatcherEvent::Delta {
                    added,
                    removed,
                    snapshot: current.clone(),
                    ack: Some(ack_tx),
                },
            ) {
                return false;
            }
            let accepted = select! {
                recv(stop_rx) -> _ => return false,
                recv(ack_rx) -> result => result.unwrap_or(false),
            };
            if accepted {
                *previous = current;
            } else {
                *retry = true;
            }
        }
        send_or_stop(tx, stop_rx, WatcherEvent::Tick)
    }
}

// 逐筆插入保持鍵序與重複 by_id 後者勝，避免兩份收集器各產生泛型穩定排序。
fn snapshot_by_id(rows: &[(String, DeviceInfo)]) -> BTreeMap<&str, &DeviceInfo> {
    let mut by_id = BTreeMap::new();
    for (id, info) in rows {
        by_id.insert(id.as_str(), info);
    }
    by_id
}

/// 同一 by_id 的前後兩次掃描是否不同：實體路徑改指，或別名集合不同（順序不計）。
fn device_changed(old: &DeviceInfo, new: &DeviceInfo) -> bool {
    if old.real_path != new.real_path {
        return true;
    }
    let mut a: Vec<&String> = old.aliases.iter().collect();
    let mut b: Vec<&String> = new.aliases.iter().collect();
    crate::ordered::stable_sort(&mut a);
    crate::ordered::stable_sort(&mut b);
    a != b
}

fn panic_message(error: &(dyn Any + Send)) -> &str {
    if let Some(message) = error.downcast_ref::<&str>() {
        message
    } else if let Some(message) = error.downcast_ref::<String>() {
        message
    } else {
        "非字串 panic payload"
    }
}

fn send_or_stop(tx: &Sender<WatcherEvent>, stop_rx: &Receiver<()>, event: WatcherEvent) -> bool {
    select! {
        recv(stop_rx) -> _ => false,
        send(tx, event) -> result => result.is_ok(),
    }
}

impl WatcherHandle {
    pub fn stop(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        let _ = self.stop_tx.try_send(());
        if let Some(thread) = self.thread.take() {
            match self.done_rx.recv_timeout(STOP_TIMEOUT) {
                Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                    let _ = thread.join();
                }
                Err(RecvTimeoutError::Timeout) => {
                    crate::diag::warn_line("WARNING device watcher 未於 2s 內結束");
                    drop(thread);
                }
            }
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_index_keeps_sorted_ids_and_last_duplicate() {
        for ids in [vec![], vec!["a"], vec!["a", "b"], vec!["b", "a"], vec!["b", "a", "b"]] {
            let rows: Vec<_> = ids.iter().enumerate().map(|(i, id)| {
                ((*id).to_string(), DeviceInfo::new(*id, format!("fake-{i}")))
            }).collect();
            let expected: BTreeMap<_, _> = rows.iter().map(|(id, info)| (id.as_str(), info)).collect();
            assert_eq!(snapshot_by_id(&rows), expected);
            let (added, removed) = DeviceWatcher::diff(&[], &rows);
            assert_eq!(added, expected.values().map(|info| (*info).clone()).collect::<Vec<_>>());
            assert!(removed.is_empty());
            let (added, removed) = DeviceWatcher::diff(&rows, &[]);
            assert!(added.is_empty());
            assert_eq!(removed, expected.values().map(|info| (*info).clone()).collect::<Vec<_>>());
        }
        let prev = vec![
            ("b".into(), DeviceInfo::new("b", "old-b")),
            ("a".into(), DeviceInfo::new("a", "old-a")),
            ("b".into(), DeviceInfo::new("b", "last-b")),
        ];
        let cur = vec![
            ("b".into(), DeviceInfo::new("b", "discarded-b")),
            ("c".into(), DeviceInfo::new("c", "new-c")),
            ("b".into(), DeviceInfo::new("b", "new-b")),
        ];
        let (added, removed) = DeviceWatcher::diff(&prev, &cur);
        assert_eq!(added, vec![cur[1].1.clone(), cur[2].1.clone()]);
        assert_eq!(removed, vec![prev[1].1.clone(), prev[2].1.clone()]);
    }

    #[test]
    fn panic_message_handles_str_string_and_non_string_payloads() {
        let s: Box<dyn Any + Send> = Box::new("boom-str");
        assert_eq!(panic_message(s.as_ref()), "boom-str");
        let owned: Box<dyn Any + Send> = Box::new(String::from("boom-string"));
        assert_eq!(panic_message(owned.as_ref()), "boom-string");
        let num: Box<dyn Any + Send> = Box::new(42_u32);
        assert_eq!(panic_message(num.as_ref()), "非字串 panic payload");
    }
}

#[cfg(all(test, target_os = "linux", feature = "test-fakes"))]
#[path = "device_watcher/idle_tests.rs"]
mod idle_tests;

#[cfg(target_os = "linux")]
fn watch_warning(error: &crate::traits::PalError) {
    crate::diag::warn_line(&format!("WARNING 裝置 inotify 監看失敗，退回每秒掃描：{}", error.py_message));
}
