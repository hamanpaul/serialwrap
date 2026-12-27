//! P7 Task 16（08-slice23-login-events.md）：`EventEngine` 組裝（`event_engine/engine.py`）。
//!
//! 期望值以 Python 基線 golden `contracts/golden/p7/event_engine_order.ndjson` 與 CPython 3.12 實跑
//! （`EventEngine(EngineDeps(...))`＋假 bridge，逐步驟記錄回傳值與 events.ndjson）為準。
//! 偏離計畫原文（介面）：Python 這些方法的例外（counter／registry／log I/O、`com in set` 的 unhashable TypeError）
//! 穿出為 RPC EXCEPTION，故 `rule_delete`／`rule_list`／`rule_get`／`com_enable`／`com_disable`／`com_status`／
//! `reset` 回 `Result<_, PyErr>`；`reload` 回 `Result<PyDict, PyErr>`（`added`／`removed`／`changed` 升冪）。
#![cfg(feature = "test-fakes")]
mod common;
mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::p7::{golden_rows, rule_json};
use sw_core::event_engine::{BridgeQueries, EngineDeps, EventEngine};
use sw_core::uart_bridge::RxObserver;
use sw_pal::fakes::{FakeClock, FakeEnv, FakeHandlerSpawner};
use sw_pal::traits::{Clock, HandlerOutcome, HandlerSpawner, SysEnv};
use sw_proto::pyjson::{self, PyDict, PyValue};

#[derive(Default)]
struct StubBridge {
    coms: Mutex<Vec<String>>,
    active: Mutex<BTreeMap<String, String>>,
}

impl BridgeQueries for StubBridge {
    fn active_cmd_id_for(&self, com: &str) -> Option<String> {
        self.active.lock().unwrap().get(com).cloned()
    }
    fn profile_for(&self, _com: &str) -> Option<String> {
        None
    }
    fn known_coms(&self) -> Vec<String> {
        self.coms.lock().unwrap().clone()
    }
}

struct H {
    dir: tempfile::TempDir,
    engine: EventEngine,
    sp: Arc<FakeHandlerSpawner>,
    bridge: Arc<StubBridge>,
    warns: Arc<Mutex<Vec<String>>>,
}

fn loads(s: &str) -> PyValue {
    pyjson::loads(s).unwrap()
}

fn dumps_default(v: &PyValue) -> String {
    pyjson::dumps(
        v,
        &pyjson::DumpOpts {
            sep: pyjson::Sep::Default,
            ensure_ascii: true,
            sort_keys: false,
            allow_nan: true,
        },
    )
}

/// Python event log 以 json.dumps(ensure_ascii=False) 序列化路徑（origin/main sw_core/event_engine/event_log.py:32）。
fn json_string(s: &str) -> String {
    pyjson::dumps(&PyValue::from(s), &pyjson::RPC_WIRE)
}

fn harness_with(
    known: &[&str],
    files: &[(&str, String)],
    per_daemon_max: usize,
    sp: Arc<FakeHandlerSpawner>,
) -> H {
    let dir = tempfile::tempdir().unwrap();
    let events_dir = dir.path().join("events.d");
    std::fs::create_dir_all(&events_dir).unwrap();
    for (name, body) in files {
        std::fs::write(events_dir.join(name), body).unwrap();
    }
    let bridge = Arc::new(StubBridge::default());
    *bridge.coms.lock().unwrap() = known.iter().map(|s| s.to_string()).collect();
    let clock = FakeClock::new();
    clock.set_wall_us(1_700_000_000_000_000);
    let env = Arc::new(FakeEnv::default());
    env.vars
        .lock()
        .unwrap()
        .insert("PATH".into(), "/usr/bin:/bin".into());
    let clock: Arc<dyn Clock> = clock;
    let env: Arc<dyn SysEnv> = env;
    let handlers: Arc<dyn HandlerSpawner> = sp.clone();
    let platform = sw_pal::fakes::platform()
        .fs(sw_pal::native().fs)
        .clock(clock)
        .env(env)
        .handlers(handlers)
        .build();
    let warns = Arc::new(Mutex::new(Vec::new()));
    let w = warns.clone();
    let engine = EventEngine::new(EngineDeps {
        events_dir,
        runtime_dir: dir.path().join("rt"),
        log_path: dir.path().join("events.ndjson"),
        bridge: bridge.clone(),
        queue_max: 1024,
        per_daemon_max,
        platform: Arc::new(platform),
        warn: Arc::new(move |m| w.lock().unwrap().push(m)),
    })
    .unwrap();
    H {
        dir,
        engine,
        sp,
        bridge,
        warns,
    }
}

fn harness(known: &[&str]) -> H {
    let h = harness_with(known, &[], 8, FakeHandlerSpawner::scripted(vec![]));
    h.engine.start().unwrap();
    h
}

impl H {
    fn log(&self) -> Vec<PyDict> {
        let p = self.dir.path().join("events.ndjson");
        let Ok(text) = std::fs::read_to_string(p) else {
            return Vec::new();
        };
        text.lines()
            .map(|l| match loads(l) {
                PyValue::Dict(mut d) => {
                    d.0.shift_remove("ts");
                    d
                }
                o => panic!("{o:?}"),
            })
            .collect()
    }
    fn types(&self) -> Vec<String> {
        self.log()
            .iter()
            .map(|e| e.get("type").unwrap().as_str().unwrap().to_string())
            .collect()
    }
    fn log_from(&self, n: usize) -> String {
        dumps_default(&PyValue::List(
            self.log().into_iter().skip(n).map(PyValue::Dict).collect(),
        ))
    }
    fn wait_type(&self, t: &str, n: usize) {
        let end = Instant::now() + Duration::from_secs(5);
        while self.types().iter().filter(|x| *x == t).count() < n {
            assert!(Instant::now() < end, "逾時等待 {t}：{:?}", self.types());
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn events_dir(&self) -> PathBuf {
        self.dir.path().join("events.d")
    }
}

fn rule(fragment: &str) -> PyValue {
    rule_json(fragment)
}

fn rule_text(fragment: &str) -> String {
    dumps_default(&rule(fragment))
}

fn d(v: PyDict) -> String {
    dumps_default(&PyValue::Dict(v))
}

#[test]
fn event_order_matches_python_golden_for_start_rule_set_reload() {
    for row in golden_rows("event_engine_order") {
        let id = row.id().to_string();
        let setup = match row.get("setup") {
            PyValue::Dict(d) => d.clone(),
            _ => unreachable!(),
        };
        let known: Vec<String> = setup
            .get("known_coms")
            .and_then(PyValue::as_array)
            .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect())
            .unwrap_or_default();
        let known_ref: Vec<&str> = known.iter().map(String::as_str).collect();
        let files: Vec<(String, String)> = match setup.get("files") {
            Some(PyValue::Dict(f)) => {
                f.0.iter()
                    .map(|(k, v)| (k.clone(), dumps_default(v)))
                    .collect()
            }
            _ => vec![],
        };
        let files_ref: Vec<(&str, String)> =
            files.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let h = harness_with(
            &known_ref,
            &files_ref,
            8,
            FakeHandlerSpawner::scripted(vec![]),
        );
        h.engine.start().unwrap();
        for op in setup
            .get("ops")
            .and_then(PyValue::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let PyValue::Dict(op) = op else {
                unreachable!()
            };
            match op.get("op").unwrap().as_str().unwrap() {
                "rule_set" => {
                    h.engine.rule_set(op.get("rule").unwrap()).unwrap();
                }
                "reload" => {
                    std::fs::write(
                        h.events_dir()
                            .join(op.get("file").unwrap().as_str().unwrap()),
                        dumps_default(op.get("rule").unwrap()),
                    )
                    .unwrap();
                    h.engine.reload().unwrap();
                }
                o => panic!("{o}"),
            }
        }
        h.engine.stop(Instant::now() + Duration::from_secs(5));
        assert_eq!(h.types(), row.str_vec("types"), "case {id}");
    }
}

#[test]
fn end_to_end_fire_uses_exact_wal_seq_and_writes_ndjson() {
    let h = harness(&["COM0"]);
    h.engine
        .rule_set(&rule(
            r#"{"selectors":["COM0"],"pattern":{"kind":"contains","value":"Kernel panic"}}"#,
        ))
        .unwrap();
    h.engine.feed_rx("COM0", b"noise\nKernel pa", 41);
    h.engine.feed_rx("COM0", b"nic - not syncing\n", 42);
    h.wait_type("fire_completed", 1);
    assert_eq!(
        h.types(),
        [
            "com_enabled",
            "rule_loaded",
            "match_recorded",
            "fire_completed"
        ]
    );
    let mr = &h.log()[2];
    assert_eq!(
        d(mr.clone()),
        r#"{"type": "match_recorded", "rule_id": "o.n", "selector": "COM0", "wal_seq": 42, "matched_text": "Kernel panic"}"#,
        "DF-15：取完成該行之 chunk 的精確 seq"
    );
    let spec = h.sp.calls.lock().unwrap()[0].clone();
    assert!(spec
        .env
        .contains(&("SERIALWRAP_EVENT_WAL_SEQ".into(), "42".into())));
    h.engine.stop(Instant::now() + Duration::from_secs(5));
}

#[test]
fn completion_log_write_failure_skips_counter_and_cooldown() {
    // 審查 sol-backfill p7-20261028 #2：match_recorded 寫入成功、handler 完成時 events log 寫入失敗（counter 目錄
    // 仍可寫）。Python `_emit` 例外穿出 `_run_handler`，跳過 `_post_fire_counter_update`：fires 維持 0、
    // last_fire_ts 為 null，下一次命中不被 cooldown 擋住且 fire_count 為 1。
    let sp = FakeHandlerSpawner::scripted(vec![]);
    let h = harness_with(&["COM0"], &[], 8, sp.clone());
    let log_path = h.dir.path().join("events.ndjson");
    let armed = Arc::new(Mutex::new(true));
    {
        let (log_path, armed) = (log_path.clone(), armed.clone());
        sp.set_hook(Arc::new(move |_spec| {
            if std::mem::take(&mut *armed.lock().unwrap()) {
                // 第一次 handler 執行期間讓 events log 不可 append（以同名目錄取代，open_append → EISDIR）。
                std::fs::remove_file(&log_path).unwrap();
                std::fs::create_dir(&log_path).unwrap();
            }
        }));
    }
    h.engine.start().unwrap();
    h.engine
        .rule_set(&rule(
            r#"{"selectors":["COM0"],"cooldown_ms":60000,"pattern":{"kind":"contains","value":"hit"}}"#,
        ))
        .unwrap();
    h.engine.feed_rx("COM0", b"hit\n", 1);
    let end = Instant::now() + Duration::from_secs(5);
    while h.sp.spawn_count() < 1 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(200));
    std::fs::remove_dir(&log_path).unwrap();
    h.engine.feed_rx("COM0", b"hit\n", 2);
    h.wait_type("fire_completed", 1);
    let done = h
        .log()
        .into_iter()
        .filter(|e| e.get("type").and_then(PyValue::as_str) == Some("fire_completed"))
        .collect::<Vec<_>>();
    assert_eq!(done.len(), 1, "{:?}", h.types());
    assert_eq!(
        done[0].get("fire_count"),
        Some(&PyValue::from(1i64)),
        "失敗那次不得推進 fires"
    );
    assert_eq!(h.sp.spawn_count(), 2, "第二次命中不得被 cooldown 擋住");
    h.engine.stop(Instant::now() + Duration::from_secs(5));
}

#[test]
fn line_buffer_persists_while_com_disabled() {
    // EVT-D-S5：per-COM LineBuffer 永不重設；啟用與否在「行完成時」判定（Python `feed_line` 檢查 enabled）。
    let h = harness(&["COM0"]);
    h.engine
        .rule_set(&rule(
            r#"{"auto_enable_com_on_load":false,"pattern":{"kind":"contains","value":"x"}}"#,
        ))
        .unwrap();
    h.engine.feed_rx("COM0", b"a x a\npart", 1);
    assert!(
        !h.types().contains(&"match_recorded".to_string()),
        "未啟用不送 matcher"
    );
    h.engine.com_enable("COM0").unwrap();
    h.engine.feed_rx("COM0", b"ial x\n", 2);
    h.wait_type("match_recorded", 1);
    let mr = h
        .log()
        .into_iter()
        .find(|e| e.get("type") == Some(&PyValue::from("match_recorded")))
        .unwrap();
    assert_eq!(mr.get("wal_seq"), Some(&PyValue::from(2)));
    h.engine.stop(Instant::now() + Duration::from_secs(5));
}

#[test]
fn exhausted_set_before_dispatch_keep_e1() {
    let h = harness_with(&["COM0"], &[], 0, FakeHandlerSpawner::scripted(vec![]));
    h.engine.start().unwrap();
    h.engine
        .rule_set(&rule(
            r#"{"max_fires":1,"selectors":["COM0"],"pattern":{"kind":"contains","value":"x"}}"#,
        ))
        .unwrap();
    h.engine.feed_rx("COM0", b"x\n", 1);
    h.wait_type("event_dropped", 1);
    let got = h.engine.rule_get("o.n").unwrap().unwrap();
    assert_eq!(
        dumps_default(got.get("counter").unwrap()),
        r#"{"fires": 0, "last_fire_ts": null, "exhausted": true}"#,
        "EVT-D-E1 KEEP：emit_fire 在 dispatch 之前設 exhausted；dispatcher 飽和丟棄不計 fires"
    );
    h.engine.stop(Instant::now() + Duration::from_secs(5));
}

#[test]
fn com_disable_clears_counter_then_emits_in_order() {
    let h = harness(&["COM0"]);
    h.engine.rule_set(&rule(r#"{"name":"a"}"#)).unwrap();
    h.engine
        .rule_set(&rule(r#"{"name":"z","selectors":["ALL"]}"#))
        .unwrap();
    h.engine
        .rule_set(&rule(
            r#"{"name":"c","selectors":["COM1"],"auto_enable_com_on_load":false}"#,
        ))
        .unwrap();
    let n0 = h.log().len();
    assert_eq!(
        d(h.engine.com_disable("COM9").unwrap()),
        r#"{"selector": "COM9", "enabled": false, "active_rules": ["o.z"]}"#
    );
    assert_eq!(
        h.log_from(n0),
        r#"[{"type": "counter_reset", "rule_id": "o.z", "previous_fires": 0, "triggered_by": "com_disable"}, {"type": "com_disabled", "selector": "COM9", "triggered_by": "manual"}]"#
    );
    let n0 = h.log().len();
    assert_eq!(
        d(h.engine.com_disable("COM0").unwrap()),
        r#"{"selector": "COM0", "enabled": false, "active_rules": ["o.a", "o.z"]}"#
    );
    assert_eq!(
        h.log_from(n0),
        r#"[{"type": "counter_reset", "rule_id": "o.a", "previous_fires": 0, "triggered_by": "com_disable"}, {"type": "counter_reset", "rule_id": "o.z", "previous_fires": 0, "triggered_by": "com_disable"}, {"type": "com_disabled", "selector": "COM0", "triggered_by": "manual"}]"#
    );
    // rule_list（CPython 3.12 實測）
    let list = |sel: Option<&PyValue>, owner: Option<&PyValue>| {
        dumps_default(&PyValue::List(
            h.engine
                .rule_list(sel, owner)
                .unwrap()
                .into_iter()
                .map(PyValue::Dict)
                .collect(),
        ))
    };
    assert_eq!(
        list(Some(&PyValue::from("COM1")), None),
        r#"[{"rule_id": "o.z", "owner": "o", "kind": "tool", "selectors": ["ALL"], "fires": 0, "exhausted": false, "last_fire_ts": null}, {"rule_id": "o.c", "owner": "o", "kind": "tool", "selectors": ["COM1"], "fires": 0, "exhausted": false, "last_fire_ts": null}]"#
    );
    assert_eq!(list(None, Some(&PyValue::from("x"))), "[]");
    assert_eq!(
        list(Some(&PyValue::from(5)), None),
        r#"[{"rule_id": "o.z", "owner": "o", "kind": "tool", "selectors": ["ALL"], "fires": 0, "exhausted": false, "last_fire_ts": null}]"#
    );
    // com_status
    assert_eq!(
        d(h.engine.com_enable("").unwrap()),
        r#"{"selector": "", "enabled": true, "active_rules": ["o.z"]}"#
    );
    assert_eq!(d(h.engine.com_status(None).unwrap()), r#"{"coms": [""]}"#);
    assert_eq!(
        h.engine
            .com_status(Some(&loads(r#"["x"]"#)))
            .unwrap_err()
            .message,
        "unhashable type: 'list'"
    );
    assert_eq!(
        d(h.engine.com_status(Some(&PyValue::from(5))).unwrap()),
        r#"{"selector": 5, "enabled": false, "active_rules": ["o.z"]}"#
    );
    // reset
    let n0 = h.log().len();
    let s = |x: &str| PyValue::from(x);
    assert_eq!(
        h.engine
            .reset(Some(&s("o.nonexist")), Some(&s("COM0")))
            .unwrap(),
        1,
        "rule_id 優先、不檢查存在"
    );
    assert_eq!(h.engine.reset(Some(&s("bad/id")), None).unwrap(), 0);
    assert_eq!(h.engine.reset(Some(&PyValue::from(5)), None).unwrap(), 0);
    assert_eq!(h.engine.reset(None, Some(&s("COM1"))).unwrap(), 2);
    assert_eq!(h.engine.reset(None, None).unwrap(), 0);
    assert_eq!(
        h.log_from(n0),
        r#"[{"type": "counter_reset", "rule_id": "o.nonexist", "previous_fires": 0, "triggered_by": "reset"}, {"type": "counter_reset", "rule_id": "o.z", "previous_fires": 0, "triggered_by": "reset"}, {"type": "counter_reset", "rule_id": "o.c", "previous_fires": 0, "triggered_by": "reset"}]"#
    );
    // rule_delete
    let n0 = h.log().len();
    assert!(!h.engine.rule_delete("../x").unwrap());
    assert!(h.engine.rule_delete("o.a").unwrap());
    assert!(!h.engine.rule_delete("o.a").unwrap());
    assert_eq!(
        h.log_from(n0),
        r#"[{"type": "rule_unloaded", "rule_id": "o.a"}]"#
    );
    // reload：移除 z、新增 y、改 c、壞檔
    let ev = h.events_dir();
    std::fs::remove_file(ev.join("o.z.json")).unwrap();
    std::fs::write(
        ev.join("o.y.json"),
        rule_text(r#"{"name":"y","selectors":["COM5"]}"#),
    )
    .unwrap();
    std::fs::write(
        ev.join("o.c.json"),
        rule_text(
            r#"{"name":"c","selectors":["COM1"],"cooldown_ms":5,"auto_enable_com_on_load":false}"#,
        ),
    )
    .unwrap();
    std::fs::write(ev.join("bad.json"), "{").unwrap();
    let n0 = h.log().len();
    assert_eq!(
        d(h.engine.reload().unwrap()),
        r#"{"added": ["o.y"], "removed": ["o.z"], "changed": ["o.c"]}"#
    );
    let bad_path = ev.join("bad.json").to_string_lossy().into_owned();
    let bad = json_string(&bad_path);
    assert_eq!(
        h.log_from(n0),
        format!(
            r#"[{{"type": "rule_load_failed", "path": {bad}, "reason": "read/parse failed: Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"}}, {{"type": "com_enabled", "selector": "COM5", "triggered_by": "reload"}}, {{"type": "rule_loaded", "rule_id": "o.y"}}, {{"type": "rule_unloaded", "rule_id": "o.z"}}, {{"type": "rule_loaded", "rule_id": "o.c"}}]"#
        )
    );
    assert_eq!(
        d(h.engine.com_status(None).unwrap()),
        r#"{"coms": ["", "COM5"]}"#,
        "reload 不 disable COM（EVT-D-E10）"
    );
    // rule_get
    let got = h.engine.rule_get("o.c").unwrap().unwrap();
    assert_eq!(
        dumps_default(got.get("counter").unwrap()),
        r#"{"fires": 0, "last_fire_ts": null, "exhausted": false}"#
    );
    assert_eq!(
        got.get("rule").unwrap().get("cooldown_ms"),
        Some(&PyValue::from(5))
    );
    assert!(h.engine.rule_get("o.q").unwrap().is_none());
    h.engine.stop(Instant::now() + Duration::from_secs(5));
}

#[test]
fn start_failed_load_written_and_all_selector_expands_on_start_rule_set_reload() {
    let h = harness_with(
        &["COM0"],
        &[
            ("bad.json", "[".into()),
            ("o.n.json", rule_text(r#"{"selectors":["ALL"]}"#)),
        ],
        8,
        FakeHandlerSpawner::scripted(vec![]),
    );
    h.engine.start().unwrap();
    let bad_path = h
        .events_dir()
        .join("bad.json")
        .to_string_lossy()
        .into_owned();
    let bad = json_string(&bad_path);
    assert_eq!(
        h.log_from(0),
        format!(
            r#"[{{"type": "rule_load_failed", "path": {bad}, "reason": "read/parse failed: Expecting value: line 1 column 2 (char 1)"}}, {{"type": "rule_loaded", "rule_id": "o.n"}}, {{"type": "com_enabled", "selector": "COM0", "triggered_by": "auto"}}]"#
        ),
        "DF-09：壞檔記 rule_load_failed、engine 正常啟動；start 時 rule_loaded 先於 com_enabled"
    );
    h.bridge.coms.lock().unwrap().push("COM1".into());
    let n0 = h.log().len();
    h.engine
        .rule_set(&rule(r#"{"selectors":["ALL"]}"#))
        .unwrap();
    assert_eq!(
        h.log_from(n0),
        r#"[{"type": "com_enabled", "selector": "COM1", "triggered_by": "rule_set"}, {"type": "rule_loaded", "rule_id": "o.n"}]"#
    );
    h.bridge.coms.lock().unwrap().push("COM2".into());
    std::fs::write(
        h.events_dir().join("o.m.json"),
        rule_text(r#"{"name":"m","selectors":["ALL"]}"#),
    )
    .unwrap();
    let n0 = h.log().len();
    assert_eq!(
        d(h.engine.reload().unwrap()),
        r#"{"added": ["o.m"], "removed": [], "changed": []}"#
    );
    assert_eq!(
        h.log_from(n0),
        format!(
            r#"[{{"type": "rule_load_failed", "path": {bad}, "reason": "read/parse failed: Expecting value: line 1 column 2 (char 1)"}}, {{"type": "com_enabled", "selector": "COM2", "triggered_by": "reload"}}, {{"type": "rule_loaded", "rule_id": "o.m"}}]"#
        )
    );
    h.engine.stop(Instant::now() + Duration::from_secs(5));
}

#[test]
fn close_intake_stops_feed_and_stop_reports() {
    let h = harness_with(&["COM0"], &[], 8, FakeHandlerSpawner::blocking());
    h.engine.start().unwrap();
    h.engine.rule_set(&rule("{}")).unwrap();
    h.engine.feed_rx("COM0", b"x\n", 1);
    let end = Instant::now() + Duration::from_secs(5);
    while h.sp.spawn_count() < 1 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(2));
    }
    h.engine.close_intake();
    h.engine.close_intake();
    let n0 = h.log().len();
    h.engine.feed_rx("COM0", b"x\n", 2);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(h.log().len(), n0, "close_intake 後 feed_rx 為 no-op");
    let rep = h.engine.stop(Instant::now() + Duration::from_millis(100));
    assert_eq!(rep.aborted, 1);
    assert_eq!(
        h.warns.lock().unwrap().as_slice(),
        ["event dispatcher shutdown 逾時，終止 1 個 handler"]
    );
    assert_eq!(
        h.engine.stop(Instant::now()).aborted,
        0,
        "再次 stop 為 no-op"
    );
    let _: &Path = h.dir.path();
    let _ = HandlerOutcome::TimedOut;
}

/// T1、T3：新種類只接受兩個事件名稱，舊規則仍可載入與列出。
#[test]
fn t1_t3_session_event_schema_and_list() {
    let h = harness(&["COM0"]);
    for name in ["transport_stall", "transport_recovered"] {
        let r = rule(&format!(r#"{{"kind":"session_event","pattern":{{"kind":"event","value":"{name}"}}}}"#));
        h.engine.rule_set(&r).expect("T1：session_event 規則應載入");
        assert_eq!(h.engine.rule_list(None, None).unwrap()[0]["kind"], PyValue::from("session_event"));
    }
    assert!(h.engine.rule_set(&rule(r#"{"kind":"session_event","pattern":{"kind":"event","value":"unknown"}}"#)).is_err());
    // 錯誤訊息要指出 session_event 真正接受的值，不能叫人改成 contains／regex。
    let wrong = h.engine.rule_set(&rule(r#"{"kind":"session_event","pattern":{"kind":"contains","value":"transport_stall"}}"#));
    let text = format!("{:?}", wrong.err().expect("session_event 不接受 contains"));
    assert!(text.contains("'event'") && !text.contains("regex"), "{text}");
    h.engine.rule_set(&rule("{}")).unwrap();
    h.engine.stop(Instant::now()+Duration::from_secs(30));
}

/// T1、T2：共用 dispatcher，重探／重連不重複、恢復後重新武裝；文字 RX 不冒充事件。
#[test]
fn t1_t2_session_event_dispatch_and_persistent_latch() {
    let h = harness(&["COM0"]);
    let (tx, rx) = std::sync::mpsc::channel();
    h.sp.set_hook(Arc::new(move |_| { tx.send(()).unwrap(); }));
    for (name, event) in [("stall", "transport_stall"), ("recovered", "transport_recovered")] {
        h.engine.rule_set(&rule_json(&format!(r#"{{"name":"{name}","kind":"session_event","pattern":{{"kind":"event","value":"{event}"}}}}"#))).unwrap();
    }
    h.engine.feed_session_event("COM0", "transport_stall").unwrap();
    rx.recv_timeout(Duration::from_secs(30)).unwrap();
    for _ in 0..3 { h.engine.feed_session_event("COM0", "transport_stall").unwrap(); }
    h.engine.feed_rx("COM0", b"transport_stall\n", 1);
    h.engine.feed_session_event("COM0", "transport_recovered").unwrap();
    rx.recv_timeout(Duration::from_secs(30)).unwrap();
    h.engine.feed_session_event("COM0", "transport_stall").unwrap();
    rx.recv_timeout(Duration::from_secs(30)).unwrap();
    h.engine.stop(Instant::now() + Duration::from_secs(30));
    assert_eq!(h.sp.spawn_count(), 3);
    // daemon 重啟沿用同一路徑，既有 STALL 不再進 dispatcher。
    let platform = sw_pal::fakes::platform().fs(sw_pal::native().fs).clock(FakeClock::new()).handlers(h.sp.clone()).build();
    let restarted = EventEngine::new(EngineDeps { events_dir: h.events_dir(), runtime_dir: h.dir.path().join("rt"), log_path: h.dir.path().join("events.ndjson"), bridge: h.bridge.clone(), queue_max: 1024, per_daemon_max: 8, platform: Arc::new(platform), warn: Arc::new(|_| {}) }).unwrap();
    restarted.start().unwrap();
    restarted.feed_session_event("COM0", "transport_stall").unwrap();
    restarted.stop(Instant::now() + Duration::from_secs(30));
    assert_eq!(h.sp.spawn_count(), 3);
}

/// T3：schema 與 RPC 使用同一份完整規則，各必填欄位刪除後一律拒絕。
#[test]
fn t3_required_rule_fields_match_schema_fixture() {
    let h = harness(&["COM0"]);
    let rule = loads(include_str!("../../../tests/fixtures/i233-session-event-rule.json"));
    h.engine.rule_set(&rule).unwrap();
    for field in ["schema_version", "owner", "name", "kind", "selectors", "pattern", "handler"] {
        let PyValue::Dict(mut incomplete) = rule.clone() else { unreachable!() };
        incomplete.0.shift_remove(field);
        assert!(h.engine.rule_set(&PyValue::Dict(incomplete)).is_err(), "{field}");
    }
    h.engine.stop(Instant::now() + Duration::from_secs(30));
}

/// T2：首次 atomic_write 失敗不取得 latch，既有 actor 重試後 handler 恰執行一次。
#[test]
fn t2_first_persistence_failure_then_success_delivers_once() {
    use sw_core::uart_bridge::RxObserver;
    let h = harness(&["COM0"]);
    let (tx, rx) = std::sync::mpsc::channel();
    h.sp.set_hook(Arc::new(move |_| { tx.send(()).unwrap(); }));
    h.engine.rule_set(&loads(include_str!("../../../tests/fixtures/i233-session-event-rule.json"))).unwrap();
    let latch = h.dir.path().join("rt/transport-stalls.json");
    std::fs::create_dir(&latch).unwrap();
    assert!(!h.engine.on_session_event("COM0", "transport_stall"));
    std::fs::remove_dir(&latch).unwrap();
    assert!(h.engine.on_session_event("COM0", "transport_stall"));
    rx.recv_timeout(Duration::from_secs(30)).unwrap();
    for _ in 0..3 { assert!(h.engine.on_session_event("COM0", "transport_stall")); }
    h.engine.stop(Instant::now() + Duration::from_secs(30));
    assert_eq!(h.sp.spawn_count(), 1);
}

/// U7：第一次接收的通知決定跨越保存失敗與啟停仍不變。
#[test]
fn u7_retry_keeps_initial_enabled_decision() {
    for initially_enabled in [false, true] {
        let h = harness(&["COM0","COM1"]);
        h.engine.rule_set(&loads(include_str!("../../../tests/fixtures/i233-session-event-rule.json"))).unwrap();
        if !initially_enabled { h.engine.com_disable("COM0").unwrap(); }
        let latch = h.dir.path().join("rt/transport-stalls.json");
        std::fs::create_dir(&latch).unwrap();
        assert!(h.engine.feed_session_event("COM0", "transport_stall").is_err());
        if initially_enabled { h.engine.com_disable("COM0").unwrap(); }
        else { h.engine.com_enable("COM0").unwrap(); }
        std::fs::remove_dir(&latch).unwrap();
        h.engine.feed_session_event("COM0", "transport_stall").unwrap();
        // 同一 matcher FIFO 的另一個 COM 作為完成屏障，避免 stop 丟掉尚未處理的測試事件。
        let PyValue::Dict(mut barrier)=loads(include_str!("../../../tests/fixtures/i233-session-event-rule.json")) else {unreachable!()};
        barrier.insert("name",PyValue::from("barrier")); barrier.insert("selectors",PyValue::List(vec![PyValue::from("COM1")]));
        h.engine.rule_set(&PyValue::Dict(barrier)).unwrap();
        h.engine.feed_session_event("COM1","transport_stall").unwrap();
        let deadline=Instant::now()+Duration::from_secs(5);
        while !h.log().iter().any(|r|r.get("type")==Some(&PyValue::from("match_recorded")) && r.get("selector")==Some(&PyValue::from("COM1"))) {
            assert!(Instant::now()<deadline,"matcher 屏障逾時"); std::thread::sleep(Duration::from_millis(5));
        }
        h.engine.stop(Instant::now() + Duration::from_secs(30));
        assert_eq!(h.sp.spawn_count(), 1+usize::from(initially_enabled));
    }
}

/// 經 actor 的雙事件佇列：恢復尚未成為隊首時，啟停決定就必須固定。
#[test]
fn queued_recovery_keeps_decision_before_stall_persistence_recovers() {
    use sw_core::{mailbox::ControlEvent, session_core::SessionRequest};
    for initially_enabled in [true, false] {
        let mut h = harness(&["COM0", "COM1"]);
        let rule = include_str!("../../../tests/fixtures/i233-session-event-rule.json");
        h.engine.rule_set(&loads(rule)).unwrap();
        h.engine.rule_set(&loads(&rule.replace("\"stall\"", "\"recovery\"")
            .replace("transport_stall", "transport_recovered"))).unwrap();
        if !initially_enabled { h.engine.com_disable("COM0").unwrap(); }
        let engine = Arc::new(h.engine);
        let mut actor = support::CoreHarness::new(support::SHELL_NO_PROBE_PROFILE);
        actor.core.set_usb_topology(Arc::new(sw_pal::fakes::usb::FakeUsb(None)));
        actor.to_attached(None);
        actor.session_event_observer = Some(engine.clone());
        let latch = h.dir.path().join("rt/transport-stalls.json");
        std::fs::create_dir(&latch).unwrap();
        actor.rpc(SessionRequest::EmitSessionEventForTest).unwrap();
        actor.rx(b"recovered\n");
        if initially_enabled { engine.com_disable("COM0").unwrap(); }
        else { engine.com_enable("COM0").unwrap(); }
        std::fs::remove_dir(&latch).unwrap();
        // 重試期限到達時交付 STALL；下一個 actor 事件交付恢復，保持正式順序。
        actor.advance(Duration::from_secs(1));
        actor.feed(ControlEvent::Tick);
        // 同 matcher FIFO 的屏障，確認兩筆事件已處理後才停 worker。
        let barrier = rule.replace("\"stall\"", "\"barrier\"").replace("COM0", "COM1");
        engine.rule_set(&loads(&barrier)).unwrap();
        engine.feed_session_event("COM1", "transport_stall").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let log = std::fs::read_to_string(h.dir.path().join("events.ndjson")).unwrap();
            if log.lines().any(|line| { let v=loads(line); v.get("type")==Some(&PyValue::from("match_recorded")) && v.get("selector")==Some(&PyValue::from("COM1")) }) { break; }
            assert!(Instant::now() < deadline, "matcher 屏障逾時");
            std::thread::sleep(Duration::from_millis(5));
        }
        engine.stop(Instant::now() + Duration::from_secs(30));
        let log = std::fs::read_to_string(h.dir.path().join("events.ndjson")).unwrap();
        for name in ["stall", "recovery"] {
            let id = format!("ops.{name}");
            let matches = log.lines().map(loads).filter(|v| v.get("type")==Some(&PyValue::from("match_recorded")) && v.get("rule_id")==Some(&PyValue::from(id.clone()))).count();
            assert_eq!(matches, usize::from(initially_enabled), "{id} 首次通知決定遺失：{log}");
            let completed = log.lines().map(loads).filter(|v| v.get("type")==Some(&PyValue::from("fire_completed")) && v.get("rule_id")==Some(&PyValue::from(id.clone()))).count();
            assert_eq!(completed, usize::from(initially_enabled), "{id} handler 次數錯誤：{log}");
        }
    }
}

#[test]
fn u7_time_coercion_shared_schema_cases() {
    let h = harness(&["COM0"]);
    let cases = loads(include_str!("../../../tests/fixtures/i233-time-coercion.json"));
    for case in cases.as_array().unwrap() {
        let PyValue::Dict(mut rule) = loads(include_str!("../../../tests/fixtures/i233-session-event-rule.json")) else { unreachable!() };
        for (field,accepted) in [("timeout_ms","accepted"),("cooldown_ms","cooldown_accepted")] {
            let mut candidate=rule.clone(); candidate.insert(field,case.get("value").unwrap().clone());
            assert_eq!(h.engine.rule_set(&PyValue::Dict(candidate)).is_ok(), case.get(accepted)==Some(&PyValue::Bool(true)), "{field}: {case:?}");
        }
    }
    h.engine.stop(Instant::now() + Duration::from_secs(30));
}

/// 0.5.3 C9：沒有啟用規則時才可合併；合併期間到達的內容只接續行緩衝、不比對，與逐段發布相同。
#[test]
fn merged_rx_only_continues_the_line_buffer() {
    let h = harness(&["COM0"]);
    h.engine.com_disable("COM0").unwrap();
    assert!(!h.engine.needs_immediate_rx("COM0"), "這時到達的 RX 可以保留");
    h.engine
        .rule_set(&rule(r#"{"selectors":["COM0"],"pattern":{"kind":"contains","value":"panic"}}"#))
        .unwrap();
    h.engine.com_enable("COM0").unwrap();
    assert!(h.engine.needs_immediate_rx("COM0"), "啟用後逐段送到");
    // 啟用之前到達、啟用之後才發布的內容。
    h.engine.on_held_rx("COM0", b"panic early\npan", 1);
    h.engine.feed_rx("COM0", b"ic now\n", 2);
    h.wait_type("fire_completed", 1);
    let hits: Vec<_> = h
        .log()
        .iter()
        .filter(|e| e.get("type").and_then(PyValue::as_str) == Some("match_recorded"))
        .map(|e| e.get("wal_seq").and_then(PyValue::as_i64))
        .collect();
    assert_eq!(hits, [Some(2)], "啟用前到達的行不比對；跨越啟用時刻的行照常組成一行");
    h.engine.stop(Instant::now() + Duration::from_secs(5));
}
