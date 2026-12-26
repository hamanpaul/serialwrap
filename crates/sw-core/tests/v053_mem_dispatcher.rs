//! v053 記憶體第一段 M4：事件處理執行緒按需建立。
//!
//! 規則（brief D1 M4）：worker 執行緒按需建立，上限仍為 `per_daemon_max`（預設 8）；沒有事件規則時一條也不建。
//! 第一個事件的額外延遲與丟棄（`per_rule_busy`／`per_daemon_saturated`）不變；閒置的 worker 經一段期限後收回。
//! 執行緒建立失敗比照 Python `ThreadPoolExecutor.submit` 例外：釋放名額並寫 `fire_failed`（`reason`＝`str(exc)`，
//! 即 `can't start new thread`）。
//!
//! 觀察點：`Dispatcher::worker_probe_for_test()` 回報已進入執行緒主體、尚未結束的 worker 數與峰值；
//! dispatcher 停止後仍可讀，用來確認卡住或關機後的 worker 最終都會結束。
#![cfg(feature = "test-fakes")]
mod common;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::p7::rule_json;
use sw_core::event_engine::counter::CounterStore;
use sw_core::event_engine::dispatcher::{Dispatcher, DispatcherStopReport, WorkerProbe};
use sw_core::event_engine::matcher::{MatchResult, MatcherFire};
use sw_core::event_engine::schema::validate_rule_dict;
use sw_core::event_engine::{BridgeQueries, EngineDeps, EventEngine};
use sw_pal::fakes::{FakeClock, FakeEnv, FakeHandlerSpawner};
use sw_pal::traits::{
    Clock, HandlerAbort, HandlerOutcome, HandlerSpawner, HandlerSpec, SysEnv,
};
use sw_proto::pyjson::{self, PyDict, PyValue};

/// 計時敏感的案例（冷啟動延遲、收回與新事件競爭）互斥執行，避免同一 test binary 內互相拉長時間。
static TIMING: Mutex<()> = Mutex::new(());

fn timing() -> std::sync::MutexGuard<'static, ()> {
    TIMING.lock().unwrap_or_else(|e| e.into_inner())
}

fn fire(rule: &str, selector: &str, seq: u64) -> MatcherFire {
    let (owner, name) = rule.split_once('.').unwrap();
    let rule = validate_rule_dict(&rule_json(&format!(
        r#"{{"owner":"{owner}","name":"{name}"}}"#
    )))
    .unwrap();
    MatcherFire {
        rule: Arc::new(rule),
        selector: selector.into(),
        m: MatchResult {
            matched_text: "x".into(),
            groups: vec![],
        },
        wal_seq: seq,
        matched_at: 1_700_000_000_000,
        active_cmd_id: None,
    }
}

fn ok() -> HandlerOutcome {
    HandlerOutcome::Completed {
        exit_code: 0,
        stdout_tail: b"ok".to_vec(),
        stderr_tail: vec![],
    }
}

fn dumps_default(v: &PyValue) -> String {
    pyjson::dumps(
        v,
        &pyjson::DumpOpts {
            sep: pyjson::Sep::Default,
            ensure_ascii: false,
            sort_keys: false,
            allow_nan: true,
        },
    )
}

#[derive(Clone, Default)]
struct RecordingEmit(Arc<(Mutex<Vec<PyDict>>, Condvar)>);

impl RecordingEmit {
    fn as_fn(&self) -> Arc<dyn Fn(PyDict) + Send + Sync> {
        let me = self.clone();
        Arc::new(move |ev| {
            let (events, changed) = &*me.0;
            events.lock().unwrap().push(ev);
            changed.notify_all();
        })
    }
    fn all(&self) -> Vec<PyDict> {
        self.0.0.lock().unwrap().clone()
    }
    fn of_type(&self, t: &str) -> Vec<PyDict> {
        self.all()
            .into_iter()
            .filter(|e| e.get("type").and_then(PyValue::as_str) == Some(t))
            .collect()
    }
    fn count(&self, t: &str, reason: Option<&str>) -> usize {
        self.of_type(t)
            .iter()
            .filter(|e| reason.is_none() || e.get("reason").and_then(PyValue::as_str) == reason)
            .count()
    }
    fn wait_for(&self, t: &str, n: usize) {
        let end = Instant::now() + Duration::from_secs(30);
        let (events, changed) = &*self.0;
        let mut events = events.lock().unwrap();
        while events.iter().filter(|e| e.get("type").and_then(PyValue::as_str) == Some(t)).count() < n {
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "逾時等待 {n} 筆 {t}：{events:?}");
            events = changed.wait_timeout(events, left).unwrap().0;
        }
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    counters: Arc<CounterStore>,
    clock: Arc<FakeClock>,
    env: Arc<FakeEnv>,
    emit: RecordingEmit,
}

fn rig() -> Rig { rig_with_clock(FakeClock::new()) }

fn rig_with_clock(clock: Arc<FakeClock>) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let counters = Arc::new(CounterStore::new(dir.path().into(), sw_pal::native().fs).unwrap());
    clock.set_wall_us(1_000_000_000);
    let env = Arc::new(FakeEnv::default());
    env.vars
        .lock()
        .unwrap()
        .insert("PATH".into(), "/usr/bin:/bin".into());
    Rig {
        _dir: dir,
        counters,
        clock,
        env,
        emit: RecordingEmit::default(),
    }
}

impl Rig {
    fn start(&self, max: usize, sp: Arc<dyn HandlerSpawner>) -> Dispatcher {
        let clock: Arc<dyn Clock> = self.clock.clone();
        let env: Arc<dyn SysEnv> = self.env.clone();
        Dispatcher::start(
            max,
            sp,
            self.counters.clone(),
            self.emit.as_fn(),
            env,
            clock,
        )
    }

    fn start_ttl(&self, max: usize, sp: Arc<dyn HandlerSpawner>, ttl: Duration) -> Dispatcher {
        let clock: Arc<dyn Clock> = self.clock.clone();
        let env: Arc<dyn SysEnv> = self.env.clone();
        Dispatcher::start_with_idle_ttl_for_test(
            max,
            sp,
            self.counters.clone(),
            self.emit.as_fn(),
            env,
            clock,
            ttl,
        )
    }
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

/// 等到存活 worker 數符合 `want`（執行緒進入／離開主體是非同步的）。
fn wait_live(probe: &WorkerProbe, want: usize, what: &str) {
    let end = Instant::now() + Duration::from_secs(30);
    while probe.live() != want {
        assert!(
            Instant::now() < end,
            "{what}：存活 worker 應為 {want}，實際 {}（峰值 {}）",
            probe.live(),
            probe.peak()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// 確認存活 worker 數在 `hold` 期間一直維持 `want`（排除「稍後才建好」的情況）。
fn hold_live(probe: &WorkerProbe, want: usize, hold: Duration, what: &str) {
    let end = Instant::now() + hold;
    loop {
        assert_eq!(probe.live(), want, "{what}：存活 worker 數");
        if Instant::now() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// 等到在途 job 數降到 `want`：`fire_completed` 寫在 handler 收尾釋放名額之前（Python 亦同：worker 跑完
/// `_run_handler` 才標為閒置），要確認上一條 worker 已閒置須等名額歸還，不能只等 fire_completed。
fn wait_inflight(d: &Dispatcher, want: usize) {
    let end = Instant::now() + Duration::from_secs(30);
    while d.inflight_for_test() != want {
        assert!(
            Instant::now() < end,
            "逾時等待在途 job 降到 {want}：{}",
            d.inflight_for_test()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_spawn_count(sp: &FakeHandlerSpawner, n: usize) {
    let end = Instant::now() + Duration::from_secs(30);
    while sp.spawn_count() < n {
        assert!(Instant::now() < end, "逾時等待 {n} 次 run：{}", sp.spawn_count());
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// 等到 stop 進入假時鐘等待，再精確推進期限；實時 30 秒只防測試掛住。
/// 回傳報告與 `stop()` **返回當下**的 `fire_timeout` 筆數：在呼叫 stop 的執行緒內立即取樣，之後才補發的不算。
/// 停止期限給一小時：只有推進假時鐘才會到期，執行緒被排程延後時第一段等待也不會先過期。
fn controlled_stop(d: Dispatcher, r: &Rig, expire_grace: bool) -> (DispatcherStopReport, usize) {
    let (done, result) = crossbeam_channel::bounded(1);
    let emit = r.emit.clone();
    let clock = &r.clock;
    let stopped = std::thread::spawn(move || {
        let report = d.stop(Instant::now() + Duration::from_secs(3600));
        done.send((report, emit.count("fire_timeout", None))).unwrap();
    });
    for count in 1..=if expire_grace { 2 } else { 1 } {
        let guard = Instant::now() + Duration::from_secs(30);
        let wait = loop {
            let sleeps = clock.sleeps.lock().unwrap();
            if sleeps.len() >= count { break sleeps[count - 1]; }
            drop(sleeps);
            assert!(result.is_empty(), "stop 不得在期限前返回");
            assert!(Instant::now() < guard, "stop 未進入第 {count} 次時鐘等待");
            std::thread::yield_now();
        };
        clock.advance(wait);
    }
    let out = result.recv_timeout(Duration::from_secs(30)).expect("期限後 stop 必須返回");
    stopped.join().unwrap();
    out
}

/// M4「無規則」：沒有事件規則的 engine 啟動後不建立任何 dispatcher worker。
#[test]
fn m4_engine_without_rules_spawns_no_dispatch_worker() {
    #[derive(Default)]
    struct StubBridge;
    impl BridgeQueries for StubBridge {
        fn active_cmd_id_for(&self, _com: &str) -> Option<String> {
            None
        }
        fn profile_for(&self, _com: &str) -> Option<String> {
            None
        }
        fn known_coms(&self) -> Vec<String> {
            vec!["COM0".into()]
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let events_dir = dir.path().join("events.d");
    std::fs::create_dir_all(&events_dir).unwrap();
    let clock = FakeClock::new();
    clock.set_wall_us(1_700_000_000_000_000);
    let clock: Arc<dyn Clock> = clock;
    let env: Arc<dyn SysEnv> = Arc::new(FakeEnv::default());
    let handlers: Arc<dyn HandlerSpawner> = FakeHandlerSpawner::scripted(vec![]);
    let platform = sw_pal::fakes::platform()
        .fs(sw_pal::native().fs)
        .clock(clock)
        .env(env)
        .handlers(handlers)
        .build();
    let engine = EventEngine::new(EngineDeps {
        events_dir,
        runtime_dir: dir.path().join("rt"),
        log_path: dir.path().join("events.ndjson"),
        bridge: Arc::new(StubBridge),
        queue_max: 1024,
        per_daemon_max: 8,
        platform: Arc::new(platform),
        warn: Arc::new(|_| {}),
    })
    .unwrap();
    engine.start().unwrap();
    let probe = engine
        .dispatcher_worker_probe_for_test()
        .expect("start 後 dispatcher 存在");
    engine.feed_rx("COM0", b"no rule matches this\n", 1);
    hold_live(&probe, 0, Duration::from_millis(200), "無規則");
    assert_eq!(probe.peak(), 0, "無規則時不得建立任何 worker");
    assert_eq!(engine.stop(soon()), DispatcherStopReport::default());
    assert_eq!(probe.live(), 0);
}

/// M4「第一個事件」：dispatcher 建立時沒有 worker；第一個事件建一條，跑完後同一條留著接下一個事件。
#[test]
fn m4_first_event_spawns_exactly_one_worker() {
    let r = rig();
    let sp = FakeHandlerSpawner::scripted(vec![]);
    let d = r.start(8, sp.clone());
    let probe = d.worker_probe_for_test();
    hold_live(&probe, 0, Duration::from_millis(100), "尚無事件");
    d.dispatch(fire("o.a", "COM0", 1), "x".into());
    r.emit.wait_for("fire_completed", 1);
    wait_inflight(&d, 0);
    wait_live(&probe, 1, "第一個事件之後");
    // 依序來的事件（上一個已收尾）重用閒置的 worker，不另建。
    for seq in 2..=5 {
        d.dispatch(fire(&format!("o.s{seq}"), "COM0", seq), "x".into());
        r.emit.wait_for("fire_completed", seq as usize);
        wait_inflight(&d, 0);
    }
    hold_live(&probe, 1, Duration::from_millis(50), "依序事件");
    assert_eq!(probe.peak(), 1, "依序事件只需要一條 worker");
    wait_inflight(&d, 0);
    assert_eq!(d.stop(soon()), DispatcherStopReport::default());
    wait_live(&probe, 0, "stop 之後");
}

/// M4「第一個事件的額外延遲」：第一個事件的額外成本只有建立一條執行緒——不等輪詢或下一個事件就處理完，第二個事件沿用
/// 同一條。以事件順序判定；冷啟動與暖機的實時中位數只印出供參考，不作判定（負載高時不穩定）。
#[test]
fn m4_first_event_handled_by_one_new_worker() {
    let _t = timing();
    let mut cold = Vec::new();
    let mut warm = Vec::new();
    for _ in 0..20 {
        let r = rig();
        let sp = FakeHandlerSpawner::scripted(vec![]);
        let started: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let s = started.clone();
        sp.set_hook(Arc::new(move |_spec: &HandlerSpec| {
            *s.lock().unwrap() = Some(Instant::now());
        }));
        let d = r.start(8, sp.clone());
        let t0 = Instant::now();
        assert_eq!(d.worker_probe_for_test().peak(), 0, "沒有事件之前不建執行緒");
        d.dispatch(fire("o.a", "COM0", 1), "x".into());
        r.emit.wait_for("fire_completed", 1);
        assert_eq!(
            d.worker_probe_for_test().peak(),
            1,
            "只靠第一個事件就建立一條並處理完"
        );
        cold.push(started.lock().unwrap().take().unwrap() - t0);
        wait_inflight(&d, 0);
        wait_live(&d.worker_probe_for_test(), 1, "冷啟動之後");
        let t1 = Instant::now();
        d.dispatch(fire("o.b", "COM0", 2), "x".into());
        r.emit.wait_for("fire_completed", 2);
        warm.push(started.lock().unwrap().take().unwrap() - t1);
        assert_eq!(d.worker_probe_for_test().peak(), 1, "第二個事件沿用同一條");
        wait_inflight(&d, 0);
        d.stop(soon());
    }
    cold.sort();
    warm.sort();
    let (cold_med, warm_med) = (cold[cold.len() / 2], warm[warm.len() / 2]);
    eprintln!(
        "M4 第一個事件延遲：冷啟動中位數 {cold_med:?}（最大 {:?}），暖機中位數 {warm_med:?}（最大 {:?}）",
        cold[cold.len() - 1],
        warm[warm.len() - 1]
    );
}

/// M4「同時 9 個事件」：上限 8 條同時執行，第 9 個以 `per_daemon_saturated` 丟棄（與修正前逐項相同），
/// 存活 worker 峰值不超過 8。
#[test]
fn m4_nine_simultaneous_events_cap_at_eight_workers() {
    let r = rig();
    let sp = FakeHandlerSpawner::blocking();
    let d = r.start(8, sp.clone());
    let probe = d.worker_probe_for_test();
    for i in 0..9u64 {
        d.dispatch(fire(&format!("o.r{i}"), "COM0", i), "x".into());
    }
    wait_spawn_count(&sp, 8);
    let dropped = r.emit.of_type("event_dropped");
    assert_eq!(dropped.len(), 1, "{:?}", r.emit.all());
    assert_eq!(
        dumps_default(&PyValue::Dict(dropped[0].clone())),
        r#"{"type": "event_dropped", "reason": "per_daemon_saturated", "rule_id": "o.r8", "selector": "COM0"}"#
    );
    // 同一 rule 忙碌中再來：per_rule_busy（先於飽和判定，與修正前相同）。
    d.dispatch(fire("o.r0", "COM1", 20), "x".into());
    assert_eq!(r.emit.count("event_dropped", Some("per_rule_busy")), 1);
    wait_live(&probe, 8, "8 個 handler 同時執行");
    sp.release_all(ok());
    r.emit.wait_for("fire_completed", 8);
    wait_inflight(&d, 0);
    assert_eq!(d.stop(soon()), DispatcherStopReport::default());
    assert_eq!(sp.spawn_count(), 8);
    assert!(probe.peak() <= 8, "峰值 {} 超過上限 8", probe.peak());
    wait_live(&probe, 0, "stop 之後");
}

/// 只讓指定 rule 卡住的 spawner：`stuck` 的 run 阻塞到 `unstick()`（或 abort），其餘立即完成。
struct StuckSpawner {
    stuck: String,
    released: Mutex<bool>,
    cv: Condvar,
    calls: Mutex<Vec<String>>,
}

impl StuckSpawner {
    fn new(stuck: &str) -> Arc<Self> {
        Arc::new(Self {
            stuck: stuck.into(),
            released: Mutex::new(false),
            cv: Condvar::new(),
            calls: Mutex::new(Vec::new()),
        })
    }
    fn unstick(&self) {
        *self.released.lock().unwrap() = true;
        self.cv.notify_all();
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

fn rule_of(spec: &HandlerSpec) -> String {
    spec.env
        .iter()
        .find(|(k, _)| k == "SERIALWRAP_EVENT_RULE_ID")
        .map(|(_, v)| v.clone())
        .unwrap()
}

impl HandlerSpawner for StuckSpawner {
    fn shell_argv(&self, shell: &str) -> Vec<String> {
        vec!["fake-sh".into(), "-c".into(), shell.into()]
    }
    fn inherited_env_keys(&self) -> &'static [&'static str] {
        &["PATH"]
    }
    fn run(&self, spec: &HandlerSpec, abort: &HandlerAbort) -> HandlerOutcome {
        let rule = rule_of(spec);
        self.calls.lock().unwrap().push(rule.clone());
        if rule != self.stuck {
            return ok();
        }
        let mut g = self.released.lock().unwrap();
        while !*g {
            if abort.is_triggered() {
                return HandlerOutcome::TimedOut;
            }
            g = self.cv.wait_timeout(g, Duration::from_millis(5)).unwrap().0;
        }
        ok()
    }
}

/// M4「handler 卡住」：卡住的 handler 佔一條 worker；其他 rule 的事件照常完成並重用另一條閒置 worker；
/// 卡住的 rule 再來時照舊 `per_rule_busy`。
#[test]
fn m4_stuck_handler_holds_one_worker_others_proceed() {
    let r = rig();
    let sp = StuckSpawner::new("o.stuck");
    let d = r.start(8, sp.clone());
    let probe = d.worker_probe_for_test();
    d.dispatch(fire("o.stuck", "COM0", 1), "x".into());
    let end = Instant::now() + Duration::from_secs(30);
    while sp.calls().is_empty() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    for seq in 2..=6u64 {
        d.dispatch(fire(&format!("o.n{seq}"), "COM0", seq), "x".into());
        r.emit.wait_for("fire_completed", (seq - 1) as usize);
        wait_inflight(&d, 1);
    }
    d.dispatch(fire("o.stuck", "COM1", 7), "x".into());
    assert_eq!(r.emit.count("event_dropped", Some("per_rule_busy")), 1);
    assert_eq!(r.emit.count("event_dropped", None), 1);
    hold_live(&probe, 2, Duration::from_millis(50), "一條卡住＋一條重用");
    assert_eq!(probe.peak(), 2);
    sp.unstick();
    r.emit.wait_for("fire_completed", 6);
    wait_inflight(&d, 0);
    assert_eq!(d.stop(soon()), DispatcherStopReport::default());
    wait_live(&probe, 0, "stop 之後");
}

/// M4「關機時仍有 handler 在跑」：stop 期限到時 abort 仍在跑者（報告與修正前相同），worker 在 handler 返回後結束。
#[test]
fn m4_stop_with_running_handler_aborts_and_worker_exits() {
    let clock = FakeClock::at(0, 1_000_000_000);
    let r = rig_with_clock(clock.clone());
    let sp = FakeHandlerSpawner::blocking();
    let d = r.start(8, sp.clone());
    let probe = d.worker_probe_for_test();
    d.dispatch(fire("o.a", "COM0", 1), "x".into());
    d.dispatch(fire("o.b", "COM0", 2), "x".into());
    wait_spawn_count(&sp, 2);
    let (rep, timeouts) = controlled_stop(d, &r, false);
    assert_eq!(rep.aborted, 2);
    assert!(rep.unreaped.is_empty(), "{rep:?}");
    assert_eq!(timeouts, 2, "stop 返回時兩筆 fire_timeout 都必須已發布");
    assert_eq!(r.emit.count("fire_timeout", None), 2);
    wait_live(&probe, 0, "abort 之後");
}

/// M4「關機時仍有 handler 在跑」（handler 不理 abort）：stop 回報 unreaped；handler 之後返回時 worker 結束，不再接新工作。
#[test]
fn m4_stop_with_ignoring_handler_reports_unreaped_then_worker_exits() {
    let clock = FakeClock::at(0, 1_000_000_000);
    let r = rig_with_clock(clock.clone());
    let sp = FakeHandlerSpawner::ignore_abort();
    let d = r.start(8, sp.clone());
    let probe = d.worker_probe_for_test();
    d.dispatch(fire("o.a", "COM0", 1), "x".into());
    wait_spawn_count(&sp, 1);
    let (rep, _) = controlled_stop(d, &r, true);
    assert_eq!(rep.aborted, 1);
    assert_eq!(rep.unreaped, vec!["o.a".to_string()]);
    assert_eq!(probe.live(), 1, "handler 未返回前 worker 仍在");
    sp.release_all(ok());
    wait_live(&probe, 0, "handler 返回之後");
    assert_eq!(r.emit.count("fire_completed", None), 1);
}

/// M4「閒置收回」：閒置超過期限的 worker 結束；之後的新事件重新建立 worker 並照常完成（fire_count 延續）。
#[test]
fn m4_idle_worker_reclaimed_after_ttl_and_respawned_on_next_event() {
    let _t = timing();
    let r = rig();
    let sp = FakeHandlerSpawner::scripted(vec![]);
    let d = r.start_ttl(8, sp.clone(), Duration::from_millis(30));
    let probe = d.worker_probe_for_test();
    d.dispatch(fire("o.a", "COM0", 1), "x".into());
    r.emit.wait_for("fire_completed", 1);
    wait_live(&probe, 0, "閒置期限之後");
    // counter 寫回在 fire_completed 之後；等 worker 收回即代表已寫回（收回前必先跑完 handler 收尾）。
    d.dispatch(fire("o.a", "COM0", 2), "x".into());
    r.emit.wait_for("fire_completed", 2);
    let ev = &r.emit.of_type("fire_completed")[1];
    assert_eq!(ev.get("fire_count").and_then(PyValue::as_i64), Some(2));
    wait_live(&probe, 0, "第二次閒置期限之後");
    wait_inflight(&d, 0);
    assert_eq!(d.stop(soon()), DispatcherStopReport::default());
    assert_eq!(probe.peak(), 1);
}

/// M4「收回與新事件競爭」：閒置期限 1 ms，4 條執行緒各以不同 rule 連續送出事件、間隔 0～2 ms；
/// 每個事件恰好得到一筆 fire_completed 或 event_dropped（不會遺失、不會卡住），峰值不超過上限。
#[test]
fn m4_reclaim_races_new_events_without_losing_jobs() {
    let _t = timing();
    let r = rig();
    let sp = FakeHandlerSpawner::scripted(vec![]);
    let d = Arc::new(r.start_ttl(3, sp.clone(), Duration::from_millis(1)));
    let probe = d.worker_probe_for_test();
    let per_thread = 60u64;
    let threads: Vec<_> = (0..4u64)
        .map(|t| {
            let d = d.clone();
            std::thread::spawn(move || {
                for i in 0..per_thread {
                    d.dispatch(fire(&format!("o.t{t}x{i}"), "COM0", t * 1000 + i), "x".into());
                    std::thread::sleep(Duration::from_micros((t * 7 + i * 13) % 2000));
                }
            })
        })
        .collect();
    for th in threads {
        th.join().unwrap();
    }
    let total = (4 * per_thread) as usize;
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let done = r.emit.count("fire_completed", None) + r.emit.count("event_dropped", None);
        if done == total {
            break;
        }
        assert!(Instant::now() < end, "事件遺失：{done}/{total}");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(r.emit.count("event_dropped", Some("per_rule_busy")), 0);
    assert_eq!(r.emit.count("fire_failed", None), 0);
    assert_eq!(sp.spawn_count(), r.emit.count("fire_completed", None));
    assert!(probe.peak() <= 3, "峰值 {} 超過上限 3", probe.peak());
    let d = Arc::try_unwrap(d).ok().expect("dispatcher 只剩一個持有者");
    wait_inflight(&d, 0);
    assert_eq!(d.stop(soon()), DispatcherStopReport::default());
    wait_live(&probe, 0, "stop 之後");
}

/// M4「關機與最後一個事件同時發生」：engine 以 `Mutex<Option<Dispatcher>>` 序列化 dispatch 與 stop；
/// stop 取走 dispatcher 前送出的每個事件都在 stop 返回前完成（或被丟棄），之後的事件不再派送。
#[test]
fn m4_stop_racing_last_event_completes_every_accepted_event() {
    let _t = timing();
    for round in 0..20u64 {
        let r = rig();
        let sp = FakeHandlerSpawner::scripted(vec![]);
        let slot = Arc::new(Mutex::new(Some(r.start_ttl(
            8,
            sp.clone(),
            Duration::from_millis(1),
        ))));
        let probe = slot.lock().unwrap().as_ref().unwrap().worker_probe_for_test();
        let s = slot.clone();
        let sender = std::thread::spawn(move || {
            let mut accepted = 0usize;
            for i in 0..200u64 {
                let guard = s.lock().unwrap();
                let Some(d) = guard.as_ref() else {
                    break;
                };
                d.dispatch(fire(&format!("o.r{i}"), "COM0", i), "x".into());
                accepted += 1;
                drop(guard);
                if i % 16 == 0 {
                    std::thread::sleep(Duration::from_micros(200));
                }
            }
            accepted
        });
        std::thread::sleep(Duration::from_micros(500 + round * 150));
        let d = slot.lock().unwrap().take().unwrap();
        let rep = d.stop(soon());
        assert_eq!(rep, DispatcherStopReport::default(), "round {round}");
        let completed_at_stop = r.emit.count("fire_completed", None);
        let accepted = sender.join().unwrap();
        let dropped = r.emit.count("event_dropped", Some("per_daemon_saturated"));
        assert_eq!(
            completed_at_stop + dropped,
            accepted,
            "round {round}：stop 返回時仍有事件未完成"
        );
        assert_eq!(r.emit.count("fire_completed", None), completed_at_stop);
        wait_live(&probe, 0, "stop 之後");
    }
}

/// M4「執行緒建立失敗」：比照 Python `ThreadPoolExecutor.submit` 例外，釋放 busy 與 inflight 名額並寫
/// `fire_failed`（`reason`＝`can't start new thread`）；不跑 handler、不動 counter；下一個事件照常建立 worker。
#[test]
fn m4_worker_spawn_failure_emits_fire_failed_and_releases_slot() {
    let r = rig();
    let sp = FakeHandlerSpawner::scripted(vec![]);
    let d = r.start(1, sp.clone());
    let probe = d.worker_probe_for_test();
    d.fail_next_worker_spawn_for_test();
    d.dispatch(fire("o.a", "COM0", 1), "x".into());
    let failed = r.emit.of_type("fire_failed");
    assert_eq!(failed.len(), 1, "{:?}", r.emit.all());
    assert_eq!(
        dumps_default(&PyValue::Dict(failed[0].clone())),
        r#"{"type": "fire_failed", "rule_id": "o.a", "selector": "COM0", "reason": "can't start new thread"}"#
    );
    assert_eq!(sp.spawn_count(), 0);
    assert_eq!(probe.peak(), 0);
    // 同 rule 不再 busy、per_daemon_max=1 的名額已歸還：
    d.dispatch(fire("o.a", "COM0", 2), "x".into());
    r.emit.wait_for("fire_completed", 1);
    let ev = &r.emit.of_type("fire_completed")[0];
    assert_eq!(ev.get("fire_count").and_then(PyValue::as_i64), Some(1));
    assert_eq!(r.emit.count("event_dropped", None), 0);
    wait_inflight(&d, 0);
    assert_eq!(d.stop(soon()), DispatcherStopReport::default());
    wait_live(&probe, 0, "stop 之後");
}
