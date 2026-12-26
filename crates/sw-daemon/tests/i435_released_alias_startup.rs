//! issue 435：E1～E4。以正式啟動流程、真 state.json 與純記憶體 UART 驗證；不開實體裝置。
#![cfg(feature = "test-fakes")]

mod support;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use support::*;
use sw_core::session_manager::SessionManager;
use sw_core::state_store::{load_state, serialize_state, LoadedState, ReleasedRow};
use sw_pal::traits::{DeviceInfo, DeviceSource, PalError, PalResult, SockTimeout, WatcherEvent};
use sw_proto::pyjson::{loads, PyDict, PyValue};

const OLD: &str = "old:COM0";
const NEW: &str = "new:COM0";
const REAL: &str = "/dev/sw-435-a";
const GUARD: Duration = Duration::from_secs(30);

/// 收到 EndpointWritten 事件後才連線，30 秒只保護失敗，不用輪詢等待啟動。
fn stop(socket: &Path) {
    let mut stream = sw_pal::native().rpc.connect(&endpoint_spec(socket), SockTimeout::Blocking(GUARD)).unwrap();
    stream.send_all(format!("{STOP}\n").as_bytes()).unwrap();
    let mut reply = Vec::new();
    let mut buf = [0u8; 1024];
    while !reply.contains(&b'\n') {
        let n = stream.recv(&mut buf).unwrap();
        assert!(n > 0, "停機 RPC 應有完整回應");
        reply.extend_from_slice(&buf[..n]);
    }
}

fn row(name: &str) -> ReleasedRow {
    ReleasedRow {
        by_id: name.into(),
        released_by: "agent:flash".into(),
        released_at: "2026-12-26T00:00:00Z".into(),
        reason: "flash".into(),
    }
}

fn seed(env: &IsolatedEnv, name: &str) {
    let mut state = LoadedState::default();
    state.released.insert(OLD.into(), row(name));
    state.bindings.insert(OLD.into(), name.into());
    fs::write(env.state_dir.join("state.json"), serialize_state(&state)).unwrap();
}

fn board(id: &str, alias: &str, real: &str) -> (String, DeviceInfo) {
    (id.into(), DeviceInfo { usb: None, by_id: id.into(), real_path: real.into(), aliases: vec![alias.into()] })
}

/// 計數的是 DeviceSource::scan 本身；第一次可注入錯誤，其後回傳同一快照。
struct Source {
    devices: Vec<(String, DeviceInfo)>,
    scans: Arc<AtomicUsize>,
    fail_first: bool,
}

impl DeviceSource for Source {
    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
        let n = self.scans.fetch_add(1, Ordering::SeqCst);
        if n == 0 && self.fail_first {
            return Err(PalError::io(5, "issue 435 掃描失敗"));
        }
        Ok(self.devices.clone())
    }
}

/// 每次由測試提供一輪掃描；無新快照時的有界等待只供 watcher 停止，不以時間判定成功。
struct WatchSource(crossbeam_channel::Receiver<Vec<(String, DeviceInfo)>>);

impl DeviceSource for WatchSource {
    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
        self.0.recv_timeout(Duration::from_millis(100))
            .map_err(|_| PalError::io(5, "測試掃描來源沒有下一輪"))
    }
}

/// 正式 watcher 完成一輪 Delta（含 ack）→ Tick；處理完才觀察開埠與 session。
fn watch_scan(m: &SessionManager, baseline: Vec<(String, DeviceInfo)>, snapshot: &[(String, DeviceInfo)])
    -> Vec<PyDict>
{
    watch_scan_with(m, baseline, snapshot, |delta| {
        m.watcher_sender().send(delta).unwrap();
    }, |_| {})
}

/// 消費端與首次取樣回呼只供本檔回歸注入拒收、開埠延遲；一般案例仍走正式 manager。
fn watch_scan_with(
    m: &SessionManager,
    baseline: Vec<(String, DeviceInfo)>,
    snapshot: &[(String, DeviceInfo)],
    consume: impl FnOnce(WatcherEvent),
    sampled: impl FnOnce(&[PyDict]),
) -> Vec<PyDict>
{
    let (source_tx, source_rx) = crossbeam_channel::unbounded();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    source_tx.send(snapshot.to_vec()).unwrap();
    let (added, removed) = sw_pal::device_watcher::DeviceWatcher::diff(&baseline, snapshot);
    // 每次只觀察一輪；下一輪輪詢前由 stop 取消長等待，沒有掃描來源逾時或額外 Tick。
    let watcher = sw_pal::device_watcher::DeviceWatcher::start_with_baseline(
        Box::new(WatchSource(source_rx)), Duration::from_secs(3600), event_tx, sw_pal::native().clock, baseline,
    );
    let mut accepted = true;
    if !added.is_empty() || !removed.is_empty() {
        let delta = event_rx.recv_timeout(GUARD).unwrap();
        let WatcherEvent::Delta { added, removed, snapshot, ack: Some(watcher_ack) } = delta
            else { panic!("掃描變更應先送帶 ack 的 Delta"); };
        // 代理 ack：先觀察 manager 的實際回覆，再原值轉交 watcher；false 時 watcher 仍會送 Tick。
        let (manager_ack, manager_reply) = crossbeam_channel::bounded(1);
        consume(WatcherEvent::Delta { added, removed, snapshot, ack: Some(manager_ack) });
        m.on_tick();
        accepted = manager_reply.recv_timeout(GUARD).expect("manager 必須回覆 Delta ack");
        watcher_ack.send(accepted).unwrap();
    }
    let tick = event_rx.recv_timeout(GUARD).unwrap();
    assert!(matches!(tick, WatcherEvent::Tick), "每輪掃描最後必須送 Tick");
    m.watcher_sender().send(tick).unwrap();
    m.on_tick();
    watcher.stop();
    assert!(accepted, "Delta 未被 manager 接受，不得前移 baseline 或取樣上線結果");
    let mut expected: Vec<_> = snapshot.iter().map(|(_, d)| (d.by_id.clone(), d.real_path.clone())).collect();
    expected.sort();
    expected.dedup();
    let visible: Vec<_> = m.list_devices().iter().map(|d| (
        d.get("by_id").and_then(PyValue::as_str).unwrap().to_string(),
        d.get("real_path").and_then(PyValue::as_str).unwrap().to_string(),
    )).collect();
    assert_eq!(visible, expected, "manager 必須已看見本輪裝置，零開埠才有意義");
    for (name, info) in snapshot {
        for key in std::iter::once(name).chain(info.aliases.iter()) {
            assert!(m.wait_attach_idle_for_test(key, GUARD), "掃描後開埠作業必須結算：{key}");
        }
    }
    let mut states = m.list_sessions();
    sampled(&states);
    // GetState 是每個 actor 的 control lane 屏障，但不等待其背景開埠。兩者都結算後才能回傳本輪樣本。
    // ATTACHING 會持續到 BridgeOpened 被 actor 消費；不能只看 inflight 表或 worker 已返回。
    let deadline = Instant::now() + GUARD;
    loop {
        states = m.list_sessions();
        let transitioning = states.iter().any(|r| matches!(
            r.get("state").and_then(PyValue::as_str), Some("ATTACHING" | "RECOVERING")
        ));
        if m.background_idle_for_test() && !transitioning {
            return states;
        }
        assert!(Instant::now() < deadline, "本輪 actor 與背景開埠未結算：{states:?}，工作數 {}", m.background_jobs_for_test());
        std::thread::yield_now();
    }
}

struct Run {
    sessions: Vec<PyDict>,
    late_sessions: Vec<PyDict>,
    stale_sessions: Vec<PyDict>,
    state: LoadedState,
    bytes: Vec<u8>,
    scans_before_watcher: usize,
    opens: Vec<usize>,
    tx: Vec<usize>,
    reclaim: Option<PyDict>,
    late_opens: Vec<Vec<usize>>,
    late_states: Vec<Vec<PyDict>>,
}

/// 在 WatcherStart 明確事件取樣（尚未啟動 watcher）；EndpointWritten 事件通知 client 停機。
/// late 透過正式 watcher 產生 Delta（含 ack）→ Tick，不額外呼叫 bootstrap_attach。
fn run(
    env: &IsolatedEnv,
    declared: &str,
    devices: Vec<(String, DeviceInfo)>,
    fail_first: bool,
    late: Option<Vec<(String, DeviceInfo)>>,
    extra_target: bool,
) -> Run {
    run_with_reclaim(env, declared, devices, fail_first, late, extra_target, false)
}

fn run_with_reclaim(
    env: &IsolatedEnv,
    declared: &str,
    devices: Vec<(String, DeviceInfo)>,
    fail_first: bool,
    late: Option<Vec<(String, DeviceInfo)>>,
    extra_target: bool,
    reclaim: bool,
) -> Run {
    scenario(env, declared, devices, fail_first, late.into_iter().collect(), extra_target, false, reclaim)
}

fn scenario(
    env: &IsolatedEnv,
    declared: &str,
    devices: Vec<(String, DeviceInfo)>,
    fail_first: bool,
    late: Vec<Vec<(String, DeviceInfo)>>,
    extra_target: bool,
    placeholder: bool,
    reclaim: bool,
) -> Run {
    scenario_with_scan(env, declared, devices, fail_first, late, extra_target, placeholder, reclaim,
        |m, baseline, snapshot| watch_scan(m, baseline, snapshot))
}

fn scenario_with_scan(
    env: &IsolatedEnv,
    declared: &str,
    devices: Vec<(String, DeviceInfo)>,
    fail_first: bool,
    late: Vec<Vec<(String, DeviceInfo)>>,
    extra_target: bool,
    placeholder: bool,
    reclaim: bool,
    scan: impl Fn(&Arc<SessionManager>, Vec<(String, DeviceInfo)>, &[(String, DeviceInfo)]) -> Vec<PyDict> + Send + Sync + 'static,
) -> Run {
    let (mut platform, mut handles) = in_process_platform_with_handles(&env.vars, devices.clone(), Fixture::None);
    // 初次離線的板也登錄可觀察的假裝置，避免「沒有受測 handle」使零開埠斷言空泛成立。
    let mut registered: Vec<String> = devices.iter().map(|(_, d)| d.real_path.clone()).collect();
    for snapshot in &late {
        for (_, info) in snapshot {
            if !registered.contains(&info.real_path) {
                handles.devices.push(handles.serial.add_device(&info.real_path));
                registered.push(info.real_path.clone());
            }
        }
    }
    // D4 固定牆鐘，讓既有 YAML alias 的 updated_at 不掩蓋 state.json 的逐位元組比較。
    platform.clock = sw_pal::fakes::FakeClock::at(0, 1_798_243_200_000_000);
    let extra = if extra_target {
        format!("  - {{com: COM1, profile: new, alias: second, device_by_id: {}}}\n", devices[0].0)
    } else if placeholder {
        "  - {com: COM1, profile: new, alias: second, device_by_id: placeholder}\n".into()
    } else { String::new() };
    fs::write(env.profile_dir.join("inproc.yaml"), format!(
        "profiles:\n  old:\n    platform: passthrough\n  new:\n    platform: passthrough\ntargets:\n  - {{com: COM0, profile: new, alias: lab, device_by_id: {declared}}}\n{extra}"
    )).unwrap();
    let scans = Arc::new(AtomicUsize::new(0));
    let count = scans.clone();
    let baseline = if fail_first { vec![] } else { devices.clone() };
    let reclaim_reply = Arc::new(Mutex::new(None));
    let reclaim_hook = reclaim_reply.clone();
    platform.devices = Box::new(move |_| Box::new(Source {
        devices: devices.clone(), scans: count.clone(), fail_first,
    }));
    let manager: Arc<Mutex<Option<Arc<SessionManager>>>> = Arc::new(Mutex::new(None));
    let slot = manager.clone();
    let probes = handles.devices.clone();
    let late_opens = Arc::new(Mutex::new(Vec::new()));
    let late_opens_hook = late_opens.clone();
    let late_states = Arc::new(Mutex::new(Vec::new()));
    let late_states_hook = late_states.clone();
    let observed = Arc::new(Mutex::new((Vec::new(), Vec::new(), 0)));
    let stale = Arc::new(Mutex::new(Vec::new()));
    let stale_hook = stale.clone();
    let observed_hook = observed.clone();
    let scans_hook = scans.clone();
    let (ready_tx, ready_rx) = mpsc::channel();
    let socket = env.socket.clone();
    let client = std::thread::spawn(move || {
        if ready_rx.recv_timeout(GUARD).is_ok() { stop(&socket); }
    });
    let code = run_with_hooks(vec!["serialwrapd".into()], platform, DaemonHooks {
        on_manager: Some(Box::new(move |m| { *slot.lock().unwrap() = Some(m); })),
        trace: Some(Box::new(move |event| {
            if event == TraceEvent::WatcherStart {
                let m = manager.lock().unwrap().as_ref().unwrap().clone();
                let mut result = observed_hook.lock().unwrap();
                result.0 = m.list_sessions();
                result.2 = scans_hook.load(Ordering::SeqCst);
                *stale_hook.lock().unwrap() = stale_released(&m, &result.0);
                if reclaim {
                    *reclaim_hook.lock().unwrap() = Some(m.route(NEW, sw_core::session_core::SessionRequest::DeviceAttach { force: false }, GUARD).unwrap());
                    result.1 = m.list_sessions();
                }
                // 每輪各啟動一次正式 watcher，以上一輪結果為 baseline；避免快照間有未結算工作。
                let mut previous = baseline.clone();
                for snapshot in &late {
                    result.1 = scan(&m, previous, snapshot);
                    late_states_hook.lock().unwrap().push(result.1.clone());
                    late_opens_hook.lock().unwrap().push(probes.iter().map(|d| d.open_attempts()).collect());
                    previous = snapshot.clone();
                }
            }
            if event == TraceEvent::EndpointWritten { ready_tx.send(()).unwrap(); }
        })),
        ..DaemonHooks::default()
    });
    client.join().unwrap();
    assert_eq!(code, 0, "隔離 daemon 必須正常結束");
    let (sessions, late_sessions, scans_before_watcher) = observed.lock().unwrap().clone();
    let bytes = fs::read(env.state_dir.join("state.json")).unwrap();
    let (state, _) = load_state(&env.state_dir.join("state.json"), &*sw_pal::native().fs).unwrap();
    let reclaim = reclaim_reply.lock().unwrap().clone();
    let late_opens = late_opens.lock().unwrap().clone();
    let late_states = late_states.lock().unwrap().clone();
    let stale_sessions = stale.lock().unwrap().clone();
    Run { sessions, late_sessions, stale_sessions, state, bytes, scans_before_watcher,
        opens: handles.devices.iter().map(|d| d.open_attempts()).collect(),
        tx: handles.devices.iter().map(|d| d.tx_len()).collect(),
        reclaim, late_opens, late_states }
}

fn state_of(rows: &[PyDict], sid: &str) -> Option<String> {
    rows.iter().find(|r| r.get("session_id").and_then(PyValue::as_str) == Some(sid))
        .and_then(|r| r.get("state")).and_then(PyValue::as_str).map(str::to_string)
}

/// 只扣住 RELEASED actor；所有測試仍經正式啟動與磁碟 state.json。
fn stale_released(m: &Arc<SessionManager>, rows: &[PyDict]) -> Vec<PyDict> {
    let mut paused = Vec::new();
    for row in rows.iter().filter(|r| r.get("state").and_then(PyValue::as_str) == Some("RELEASED")) {
        let sid = row.get("session_id").and_then(PyValue::as_str).unwrap().to_string();
        let (entered, resume) = m.pause_next_request_for_test(&sid).unwrap();
        let manager = m.clone();
        let query = std::thread::spawn(move || {
            manager.route(&sid, sw_core::session_core::SessionRequest::GetState, GUARD)
        });
        entered.recv_timeout(GUARD).unwrap();
        paused.push((resume, query));
    }
    m.set_query_timeout_for_test(Duration::from_millis(10));
    let result = m.list_sessions();
    for (resume, query) in paused { resume.send(()).unwrap(); query.join().unwrap().unwrap(); }
    m.set_query_timeout_for_test(Duration::from_secs(5));
    result
}

fn assert_release_fields(normal: &PyDict, stale: &PyDict) {
    assert_eq!(stale.get("stale"), Some(&PyValue::Bool(true)));
    for key in ["released_by", "released_at", "released_reason"] {
        assert_eq!(stale.get(key), normal.get(key), "正常與 stale release 欄位必須相同：{key}");
    }
}

fn assert_moved(r: &Run, name: &str) {
    assert_eq!(state_of(&r.sessions, NEW).as_deref(), Some("RELEASED"), "{:?}", r.sessions);
    assert_eq!(state_of(&r.sessions, OLD), None, "舊 session 不得重建");
    assert_eq!(r.sessions.len(), 1, "同板只有一個 session");
    assert_eq!(r.sessions[0].get("last_error"), Some(&PyValue::Null), "在線板應仍可由 target 收回，不得誤報離線");
    assert_release_fields(&r.sessions[0], &r.stale_sessions[0]);
    assert_eq!(r.state.released.get(NEW), Some(&row(name)), "保留原始 released 欄位與路徑");
    assert!(!r.state.released.contains_key(OLD));
    assert!(!r.state.bindings.contains_key(OLD));
    assert!(r.opens.iter().all(|n| *n == 0), "RELEASED 不得開埠：{:?}", r.opens);
    assert!(r.tx.iter().all(|n| *n == 0), "RELEASED 零 TX");
}

/// D1：by-id↔by-path、by-id↔實體路徑、by-path↔實體路徑，三組含反向。
#[test]
fn d1_all_six_alias_directions_keep_released_without_open() {
    for (a, b) in [(0, 1), (1, 0), (0, 2), (2, 0), (1, 2), (2, 1)] {
        let env = isolated_env();
        let id = env.by_id_dir.join("usb-A").display().to_string();
        let path = env.by_path_dir.join("port-A").display().to_string();
        let names = [id.as_str(), path.as_str(), REAL];
        seed(&env, names[a]);
        let r = run(&env, names[b], vec![board(&id, &path, REAL)], false, None, false);
        assert_moved(&r, names[a]);
        let wal = fs::read_to_string(env.wal_dir.join("raw.wal.ndjson")).unwrap();
        let metas: Vec<_> = wal.lines().map(|s| loads(s).unwrap())
            .filter(|r| r["meta"]["event"] == "released_row_migrated").collect();
        assert_eq!(metas.len(), 1, "同字串搬移的既有 META 只記一次");
        assert_eq!(metas[0]["meta"]["from_session_id"], OLD);
        assert_eq!(metas[0]["meta"]["to_session_id"], NEW);
        assert_eq!(metas[0]["meta"]["action"], "moved");
    }
}

/// D2：離線、初次掃描失敗、缺別名或缺實體路徑時不猜測；之後上線仍保留舊 RELEASED、不得自動開埠。
#[test]
fn d2_offline_or_failed_scan_never_migrates_on_later_online() {
    for case in ["offline", "scan_failed", "missing_alias", "missing_real"] {
        let env = isolated_env();
        let id = env.by_id_dir.join("usb-A").display().to_string();
        let path = env.by_path_dir.join("port-A").display().to_string();
        seed(&env, &id);
        let online = vec![board(&id, &path, REAL)];
        let mut initial = online.clone();
        match case {
            "offline" => initial.clear(),
            "missing_alias" => initial[0].1.aliases.clear(),
            "missing_real" => initial[0].1.real_path.clear(),
            _ => {}
        }
        let r = run(&env, &path, initial, case == "scan_failed", Some(online), false);
        assert_eq!(state_of(&r.sessions, OLD).as_deref(), Some("RELEASED"));
        assert_eq!(state_of(&r.late_sessions, OLD).as_deref(), Some("RELEASED"));
        assert_eq!(state_of(&r.late_sessions, NEW).as_deref(), Some("DETACHED"));
        assert!(r.state.released.contains_key(OLD));
        assert!(!r.state.released.contains_key(NEW));
        assert!(r.opens.iter().all(|n| *n == 0));
        assert!(r.tx.iter().all(|n| *n == 0));
    }
}

/// D3：另一塊板的名稱不得用來搬移。
#[test]
fn d3_different_boards_are_not_equivalent() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-B").display().to_string();
    seed(&env, &id);
    let r = run(&env, &path, vec![board(&id, "a", REAL), board("other", &path, "/dev/sw-435-b")], false, None, false);
    assert_eq!(state_of(&r.sessions, OLD).as_deref(), Some("RELEASED"));
    assert!(r.state.released.contains_key(OLD));
    assert!(!r.state.released.contains_key(NEW));
    assert_eq!(r.opens[0], 0);
}

/// D3：舊列或 target 名稱出現在多塊板的掃描集合時均不得搬移。
#[test]
fn d3_ambiguous_name_on_either_side_is_not_equivalent() {
    for ambiguous_old in [false, true] {
        let env = isolated_env();
        let id = env.by_id_dir.join("usb-A").display().to_string();
        let path = env.by_path_dir.join("port-A").display().to_string();
        seed(&env, &id);
        let shared = if ambiguous_old { &id } else { &path };
        let r = run(&env, &path, vec![board(&id, &path, REAL), board("other", shared, "/dev/sw-435-b")], false, None, false);
        assert_eq!(state_of(&r.sessions, OLD).as_deref(), Some("RELEASED"));
        assert!(r.state.released.contains_key(OLD));
        assert!(!r.state.released.contains_key(NEW));
    }
}

/// D4：同一份磁碟 state.json 接續三次完整重啟，位元組、歸屬與 RELEASED 保護不變。
#[test]
fn d4_real_state_file_survives_three_restarts_unchanged() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-A").display().to_string();
    seed(&env, &id);
    let first = run(&env, &path, vec![board(&id, &path, REAL)], false, None, false);
    assert_moved(&first, &id);
    for _ in 0..3 {
        let r = run(&env, &path, vec![board(&id, &path, REAL)], false, None, false);
        assert_moved(&r, &id);
        assert_eq!(r.bytes, first.bytes, "重啟不改 state.json 的格式或內容");
    }
}

/// D5：搬移與 rank／update 共用既有首次 scan；watcher 啟動前恰好掃一次。
#[test]
fn d5_migration_uses_exactly_one_startup_scan() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-A").display().to_string();
    seed(&env, &id);
    let r = run(&env, &path, vec![board(&id, &path, REAL)], false, None, false);
    assert_eq!(r.scans_before_watcher, 1);
    assert_moved(&r, &id);
}

/// D3／Y11：兩個 target 以不同別名宣告同板時，不自行選一個接手。
#[test]
fn d3_two_yaml_declarers_do_not_take_over_old_row() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-A").display().to_string();
    seed(&env, &id);
    let r = run(&env, &path, vec![board(&id, &path, REAL)], false, None, true);
    assert!(r.state.released.contains_key(OLD));
    assert!(!r.state.released.contains_key(NEW));
    assert!(r.opens.iter().all(|n| *n == 0));
}

/// D1／Y9：搬移後仍可明確用新 target 的 YAML profile 收回，啟動本身維持 RELEASED。
#[test]
fn d1_explicit_reclaim_uses_current_yaml_target() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-A").display().to_string();
    seed(&env, &id);
    let r = run_with_reclaim(&env, &path, vec![board(&id, &path, REAL)], false, None, false, true);
    assert_eq!(state_of(&r.sessions, NEW).as_deref(), Some("RELEASED"));
    assert_eq!(r.reclaim.as_ref().unwrap().get("ok"), Some(&PyValue::Bool(true)), "{:?}", r.reclaim);
    assert_eq!(r.opens, vec![1]);
}

/// E3：離線啟動，兩名同輪出現或未知名先到時，正式 watcher 與既有 Y12／H1 保持零開埠。
#[test]
fn e3_offline_then_watcher_names_keep_old_release() {
    for unknown_first in [false, true] {
        let env = isolated_env();
        let id = env.by_id_dir.join("usb-A").display().to_string();
        let path = env.by_path_dir.join("port-A").display().to_string();
        seed(&env, &path);
        let online = vec![board(&id, &path, REAL)];
        let mut rounds = Vec::new();
        if unknown_first { rounds.push(vec![board("temporary", "", REAL)]); }
        rounds.push(online.clone());
        rounds.push(online);
        let r = scenario(&env, &id, vec![], false, rounds, false, false, false);
        assert_eq!(r.late_opens, vec![vec![0]; if unknown_first { 3 } else { 2 }]);
        for states in &r.late_states {
            assert_eq!(state_of(states, OLD).as_deref(), Some("RELEASED"));
            assert_eq!(state_of(states, NEW).as_deref(), Some("DETACHED"));
        }
        assert!(r.state.released.contains_key(OLD));
        assert!(!r.state.released.contains_key(NEW));
        assert_eq!(r.tx, vec![0]);
    }
}

/// E3：宣告名先到時照 0.5.2 接上 target；舊名下一輪才出現，不自動搬移舊列。
#[test]
fn e3_declared_name_before_released_name_matches_baseline() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-A").display().to_string();
    seed(&env, &path);
    let r = scenario(&env, &id, vec![], false,
        vec![vec![board(&id, "", REAL)], vec![board(&id, &path, REAL)]], false, false, false);
    assert_eq!(r.late_opens, vec![vec![1], vec![1]]);
    for states in &r.late_states {
        assert_eq!(state_of(states, OLD).as_deref(), Some("RELEASED"));
        assert_eq!(state_of(states, NEW).as_deref(), Some("ATTACHED"));
    }
    assert!(r.state.released.contains_key(OLD));
    assert!(!r.state.released.contains_key(NEW));
    assert_eq!(r.tx, vec![0]);
}

/// finding V053-7943d40-1：首次查詢時開埠 worker 尚未開始，取樣必須等到 actor 收到成功結果。
#[test]
fn watcher_sample_waits_for_yaml_actor_open_completion() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-A").display().to_string();
    seed(&env, &path);
    let r = scenario_with_scan(&env, &id, vec![], false,
        vec![vec![board(&id, "", REAL)]], false, false, false, |m, baseline, snapshot| {
            let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
            let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
            m.set_open_bridge_pre_take_hook_for_test(Box::new(move || {
                entered_tx.send(()).unwrap();
                resume_rx.recv_timeout(GUARD).unwrap();
            }));
            watch_scan_with(m, baseline, snapshot, |delta| {
                m.watcher_sender().send(delta).unwrap();
            }, |states| {
                entered_rx.recv_timeout(GUARD).unwrap();
                assert_eq!(state_of(states, NEW).as_deref(), Some("ATTACHING"), "首次查詢必須發生於開埠完成之前");
                assert!(!m.background_idle_for_test(), "actor 開埠必須仍在背景執行");
                resume_tx.send(()).unwrap();
            })
        });
    assert_eq!(state_of(&r.late_states[0], NEW).as_deref(), Some("ATTACHED"));
    assert_eq!(r.late_opens, vec![vec![1]], "取樣必須等真正開埠後才完成");
}

/// finding V053-7943d40-2：消費端拒收仍有 Tick，helper 必須報錯，不得當成上線快照取樣。
#[test]
fn watcher_sample_rejects_unaccepted_delta() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-A").display().to_string();
    seed(&env, &path);
    let rejected = Arc::new(Mutex::new(None));
    let observed = rejected.clone();
    let r = scenario_with_scan(&env, &id, vec![], false,
        vec![vec![board(&id, &path, REAL)]], false, false, false, move |m, baseline, snapshot| {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                watch_scan_with(m, baseline, snapshot, |delta| {
                    let WatcherEvent::Delta { ack: Some(ack), .. } = delta else { panic!("必須收到 Delta"); };
                    // 模擬正式 manager 在 update_devices panic 時的回覆；不套用該快照。
                    ack.send(false).unwrap();
                }, |_| {});
            }));
            *observed.lock().unwrap() = Some(result.err().map(|e| {
                e.downcast_ref::<String>().cloned()
                    .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
            }));
            assert!(m.list_devices().is_empty(), "拒收時 manager 尚未看見上線裝置");
            m.list_sessions()
        });
    assert!(rejected.lock().unwrap().as_ref().unwrap().as_ref()
        .is_some_and(|message| message.contains("Delta 未被 manager 接受")), "拒收必須由 helper 明確報錯");
    assert_eq!(r.opens, vec![0]);
}

/// D3／finding 2：即使字串相等，首掃已知多板共名也不得搬移。
#[test]
fn d3_equal_but_ambiguous_name_keeps_old_row() {
    let env = isolated_env();
    let path = env.by_path_dir.join("shared").display().to_string();
    seed(&env, &path);
    let r = run(&env, &path, vec![board("a", &path, REAL), board("b", &path, "/dev/sw-435-b")], false, None, false);
    assert!(r.state.released.contains_key(OLD));
    assert!(!r.state.released.contains_key(NEW));
    assert!(r.opens.iter().all(|n| *n == 0));
    let wal = match fs::read_to_string(env.wal_dir.join("raw.wal.ndjson")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => panic!("讀取 WAL 失敗：{error}"),
    };
    assert!(!wal.contains("released_row_migrated"));
}

/// E4：搬移後兩名改指不同板，明確 device attach 仍開 target 目前宣告的板，成功即結束整個釋出狀態。
#[test]
fn e4_explicit_attach_opens_current_target_and_ends_release() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-A").display().to_string();
    seed(&env, &id);
    assert_moved(&run(&env, &path, vec![board(&id, &path, REAL)], false, None, false), &id);
    let r = run_with_reclaim(&env, &path,
        vec![board(&id, "moved-slot", REAL), board("b", &path, "/dev/sw-435-b")], false, None, false, true);
    assert_eq!(r.reclaim.as_ref().unwrap().get("ok"), Some(&PyValue::Bool(true)), "{:?}", r.reclaim);
    assert_eq!(r.opens, vec![0, 1], "明確開啟目前宣告的 B");
    assert_eq!(state_of(&r.late_sessions, NEW).as_deref(), Some("ATTACHED"));
    assert!(r.state.released.is_empty(), "成功收回應清除整個 released 列");
}

/// D1／單板歸屬／finding 4：其他 target 的 binding 不得冒充 released 列的 sid 擁有者。
#[test]
fn d1_released_sid_wins_over_placeholder_binding() {
    let env = isolated_env();
    let id = env.by_id_dir.join("usb-A").display().to_string();
    let path = env.by_path_dir.join("port-A").display().to_string();
    seed(&env, &id);
    let file = env.state_dir.join("state.json");
    let (mut state, _) = load_state(&file, &*sw_pal::native().fs).unwrap();
    state.bindings.insert("new:COM1".into(), id.clone());
    fs::write(&file, serialize_state(&state)).unwrap();
    let r = scenario(&env, &path, vec![board(&id, &path, REAL)], false, vec![], false, true, true);
    assert_eq!(state_of(&r.sessions, NEW).as_deref(), Some("RELEASED"));
    assert_eq!(state_of(&r.sessions, "new:COM1").as_deref(), Some("DETACHED"));
    assert_eq!(r.reclaim.as_ref().unwrap().get("ok"), Some(&PyValue::Bool(true)), "{:?}", r.reclaim);
    assert_eq!(state_of(&r.late_sessions, "new:COM1").as_deref(), Some("DETACHED"));
    assert_eq!(state_of(&r.late_sessions, NEW).as_deref(), Some("ATTACHED"));
    assert_eq!(r.opens, vec![1], "唯一開埠來自 COM0 明確收回");
}

/// D5／finding 5：提前沿用掃描不得增加原本 RPC 後端啟動失敗的完整 stderr。
#[test]
fn d5_rpc_backend_failure_has_no_early_console_warning() {
    if sw_pal::native().caps.com0com_console { return; }
    let env = isolated_env();
    fs::write(env.profile_dir.join("valid.yaml"), "profiles:\n  generic:\n    platform: passthrough\n").unwrap();
    let config = env.config_dir.join("config.yaml");
    fs::write(&config, "windows:\n  serial_console: {}\n").unwrap();
    let mut vars = env.vars.clone();
    vars.insert("SERIALWRAP_CONFIG".into(), config.display().to_string());
    vars.insert("SERIALWRAP_RPC_BACKEND".into(), "bogus".into());
    let out = run_to_exit(&env, &vars, &[]);
    assert_eq!(out.code, Some(1));
    assert_eq!(out.stderr, "serialwrapd: unsupported backend: 'bogus'\n");
}

/// L8：loader 接受的非字串值，正常與 stale 必須經過同一公開轉換。
#[test]
fn bc50_persisted_release_types_match_stale_after_startup() {
    for (by, at, reason) in [
        (PyValue::from(7), PyValue::from("2026-12-26T00:00:00Z"), PyValue::from(9)),
        (PyValue::Bool(true), PyValue::from(12), sw_proto::pydict! { "tool" => "flash" }.into()),
        (PyValue::Null, PyValue::Null, PyValue::List(vec!["flash".into()])),
    ] {
        let env = isolated_env();
        let id = env.by_id_dir.join("usb-A").display().to_string();
        let mut state = LoadedState::default();
        state.released.insert(NEW.into(), ReleasedRow {
            by_id: id.clone().into(), released_by: by, released_at: at, reason,
        });
        fs::write(env.state_dir.join("state.json"), serialize_state(&state)).unwrap();
        let r = run(&env, &id, vec![board(&id, "port-A", REAL)], false, None, false);
        assert_eq!(state_of(&r.sessions, NEW).as_deref(), Some("RELEASED"));
        assert_release_fields(&r.sessions[0], &r.stale_sessions[0]);
        for key in ["released_by", "released_at"] {
            assert!(matches!(r.stale_sessions[0].get(key), Some(PyValue::Str(_) | PyValue::Null)));
        }
    }
}

/// L9：搬移後的快照不再能確認同板（不同板／任一側名稱有歧義），stale 不得帶出舊 release。
#[test]
fn bc50_stale_release_rejects_different_or_ambiguous_snapshot() {
    for case in ["different", "ambiguous_old", "ambiguous_target"] {
        let env = isolated_env();
        let id = env.by_id_dir.join("usb-A").display().to_string();
        let path = env.by_path_dir.join("port-A").display().to_string();
        seed(&env, &id);
        let initial = vec![board(&id, &path, REAL)];
        let mut changed = initial.clone();
        match case {
            "different" => {
                changed[0].1.aliases.clear();
                changed.push(board("other", &path, "/dev/sw-435-b"));
            }
            "ambiguous_old" => changed.push(board("other", &id, "/dev/sw-435-b")),
            _ => changed.push(board("other", &path, "/dev/sw-435-b")),
        }
        let r = scenario_with_scan(&env, &path, initial, false, vec![changed], false, false, false,
            |m, _, snapshot| {
                m.update_devices(snapshot);
                stale_released(m, &m.list_sessions())
            });
        assert_moved(&r, &id);
        let stale = r.late_sessions.iter().find(|r| r.get("session_id").and_then(PyValue::as_str) == Some(NEW)).unwrap();
        assert_eq!(stale.get("stale"), Some(&PyValue::Bool(true)));
        for key in ["released_by", "released_at", "released_reason"] {
            assert_eq!(stale.get(key), Some(&PyValue::Null), "不可證明同板時不帶 release：{case}/{key}");
        }
    }
}
