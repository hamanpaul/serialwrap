//! handler 派送（P7 Task 15；`event_engine/dispatcher.py`，SC-11 細化、R1-F2）。
//!
//! per-rule 併發 1、per-daemon 上限 `per_daemon_max`（`event_dropped` 的 `per_rule_busy`／`per_daemon_saturated`）；
//! worker 執行 `_run_handler`：讀 counter → payload／env → spawn → `fire_completed`／`fire_timeout`／`fire_failed`
//! → `_post_fire_counter_update`（fires＝新值、`last_fire_ts`＝完成時刻）。關機：`close_intake` 後等到期限，
//! 逾時 abort 仍在跑者並再等 100 ms（Rust 細化；Python `shutdown(wait=True)` 無期限）。
//!
//! worker 執行緒按需建立（v053 M4，同 Python `ThreadPoolExecutor` 只在沒有閒置 worker 時才建）：上限仍為
//! `per_daemon_max`，沒有事件就一條也不建；閒置超過 [`WORKER_IDLE_TTL`] 的 worker 結束（Python 不收回）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sw_pal::traits::{
    Clock, HandlerAbort, HandlerOutcome, HandlerSpawner, HandlerSpec, PalErrorKind, SysEnv,
};
use sw_proto::pycompat::decode_utf8_replace;
use sw_proto::pyjson::{self, PyDict, PyInt, PyValue};

use super::counter::CounterStore;
use super::matcher::{int_add, MatcherFire};
use super::pyops::{py_time_ms, py_time_s};

/// dispatcher `_STDIO_TAIL_BYTES`（stdout／stderr tail 與 `SERIALWRAP_EVENT_MATCHED_TEXT` 字元上限）。
const STDIO_TAIL_BYTES: usize = 4096;
/// abort 後等待 worker 的 `run` 回收子行程樹返回的寬限。
/// 終止 handler 之後等行程樹回收的上限；全部回收就立即返回。主機忙碌時回收真行程常超過 100 ms（實測最長約 2.6 秒）。
const ABORT_GRACE: Duration = Duration::from_secs(3);
/// 閒置 worker 收回期限（v053 M4）。取 60 秒：週期性事件（心跳、定時 log，常見間隔 ≤30 秒）會一直重用同一條
/// worker、不反覆建立；一陣大量事件過後一分鐘內把多出的執行緒（堆疊與 TLS）還回去。重建一條執行緒只多約數十 µs，
/// 期限再短省不了多少、再長則閒置執行緒留得更久。
pub const WORKER_IDLE_TTL: Duration = Duration::from_secs(60);
/// worker 建立失敗時 `fire_failed.reason`（Python `threading.Thread.start()` 的 RuntimeError 字串）。
const THREAD_START_FAILED: &str = "can't start new thread";

fn int_str(i: &PyInt) -> String {
    match i {
        PyInt::Small(n) => n.to_string(),
        PyInt::Big(s) => s.clone(),
    }
}

/// `counter.fires + 1`（結果可回到 i128 時以 `Small` 表示）。
fn int_inc(i: &PyInt) -> PyInt {
    if let PyInt::Small(n) = i {
        if let Some(m) = n.checked_add(1) {
            return PyInt::Small(m);
        }
    }
    match int_add(i, &PyInt::Small(1)) {
        PyInt::Big(s) => s.parse::<i128>().map_or(PyInt::Big(s), PyInt::Small),
        small => small,
    }
}

/// `build_payload`；`bridge_generation` 恆 0（EVT-D-E2 KEEP）。
pub fn build_payload(fire: &MatcherFire, fire_count: &PyInt, matched_line: &str) -> PyDict {
    let rule = &fire.rule;
    let mut d = PyDict::new();
    d.insert("schema_version", PyValue::from(1));
    d.insert("rule_id", PyValue::from(rule.rule_id.as_str()));
    d.insert("rule_name", PyValue::from(rule.name.as_str()));
    d.insert("owner", PyValue::from(rule.owner.as_str()));
    d.insert("kind", PyValue::from(rule.kind.as_str()));
    d.insert("selector", PyValue::from(fire.selector.as_str()));
    d.insert("matched_at", PyValue::from(fire.matched_at));
    d.insert("matched_line", PyValue::from(matched_line));
    d.insert("matched_text", PyValue::from(fire.m.matched_text.as_str()));
    d.insert(
        "match_groups",
        PyValue::List(
            fire.m
                .groups
                .iter()
                .map(|g| g.as_deref().map_or(PyValue::Null, PyValue::from))
                .collect(),
        ),
    );
    d.insert("scope", PyValue::from(rule.scope.as_str()));
    d.insert(
        "active_cmd_id",
        fire.active_cmd_id
            .as_deref()
            .map_or(PyValue::Null, PyValue::from),
    );
    d.insert(
        "wal_seq",
        PyValue::Int(PyInt::Small(i128::from(fire.wal_seq))),
    );
    d.insert("bridge_generation", PyValue::from(0));
    d.insert("fire_count", PyValue::Int(fire_count.clone()));
    d.insert("level", PyValue::from(rule.level.as_str()));
    d.insert("profile", PyValue::from(rule.profile.as_str()));
    d
}

/// `build_env`：`inherited`（呼叫端依白名單順序取自環境）後接 11 個 `SERIALWRAP_EVENT_*`；
/// `matched_text` 超過 4096 字元時取前 4096 字元＋`" ...truncated"`。
pub fn build_env(
    fire: &MatcherFire,
    fire_count: &PyInt,
    inherited: &[(String, String)],
) -> Vec<(String, String)> {
    let rule = &fire.rule;
    let text = &fire.m.matched_text;
    let matched_text = if text.chars().count() > STDIO_TAIL_BYTES {
        let head: String = text.chars().take(STDIO_TAIL_BYTES).collect();
        format!("{head} ...truncated")
    } else {
        text.clone()
    };
    let mut env: Vec<(String, String)> = inherited.to_vec();
    let mut set = |k: &str, v: String| match env.iter_mut().find(|(ek, _)| ek == k) {
        Some(slot) => slot.1 = v,
        None => env.push((k.to_string(), v)),
    };
    set("SERIALWRAP_EVENT_SCHEMA_VERSION", "1".into());
    set("SERIALWRAP_EVENT_RULE_ID", rule.rule_id.clone());
    set("SERIALWRAP_EVENT_OWNER", rule.owner.clone());
    set("SERIALWRAP_EVENT_KIND", rule.kind.clone());
    set("SERIALWRAP_EVENT_SELECTOR", fire.selector.clone());
    set("SERIALWRAP_EVENT_MATCHED_AT", fire.matched_at.to_string());
    set("SERIALWRAP_EVENT_MATCHED_TEXT", matched_text);
    set("SERIALWRAP_EVENT_FIRE_COUNT", int_str(fire_count));
    set("SERIALWRAP_EVENT_WAL_SEQ", fire.wal_seq.to_string());
    set("SERIALWRAP_EVENT_LEVEL", rule.level.clone());
    set("SERIALWRAP_EVENT_SCOPE", rule.scope.clone());
    env
}

/// `(json.dumps(payload, ensure_ascii=False) + "\n").encode("utf-8")`。
pub fn stdin_bytes(payload: &PyDict) -> Vec<u8> {
    let mut s = pyjson::dumps_dict(
        payload,
        &pyjson::DumpOpts {
            sep: pyjson::Sep::Default,
            ensure_ascii: false,
            sort_keys: false,
            allow_nan: true,
        },
    );
    s.push('\n');
    s.into_bytes()
}

#[derive(Default)]
struct State {
    closed: bool,
    /// stop 已逾時：之後才登記 `running` 的 handler 立即 abort（審查 96b28dd_06c61d0 91109e7-1）。
    aborting: bool,
    busy: HashSet<String>,
    inflight: usize,
    running: HashMap<String, HandlerAbort>,
    /// 等閒置 worker 取走的 job；只在有閒置 worker 時排入（否則 job 直接交給新建的 worker）。
    queue: VecDeque<Job>,
    /// 存活（含剛建立、尚未開始執行）的 worker 數。恆 `inflight <= workers <= max`：每個在途 job（排隊中、
    /// 交給新 worker、執行中）各對應一條不同的 worker，所以排入 `queue` 的 job 一定有 worker 會取走。
    workers: usize,
    /// 使用中的執行緒名稱編號（`event-dispatch-N`，N 取最小的空號，恆 < max）。
    names: Vec<bool>,
    /// stop／drop 後為真：worker 取完 `queue` 後結束。
    stopped: bool,
}

struct Shared {
    state: Mutex<State>,
    /// 有 job 排入或 stop 時喚醒閒置 worker。
    work: Condvar,
    idle_ttl: Duration,
    /// `inflight` 歸零時喚醒 stop 的 deadline 等待。
    idle_tx: crossbeam_channel::Sender<()>,
    idle_rx: crossbeam_channel::Receiver<()>,
    spawner: Arc<dyn HandlerSpawner>,
    counters: Arc<CounterStore>,
    emit: FallibleEmit,
    env: Arc<dyn SysEnv>,
    clock: Arc<dyn Clock>,
    max: usize,
    /// 只供測試（test-fakes）：存活的 worker 執行緒數與峰值（v053 M4）。
    #[cfg(feature = "test-fakes")]
    probe: WorkerProbe,
    /// 只供測試（test-fakes）：下一次建立 worker 執行緒時模擬 `Builder::spawn()` 失敗（v053 M4）。
    #[cfg(feature = "test-fakes")]
    fail_next_spawn: std::sync::atomic::AtomicBool,
}

/// 只供測試（test-fakes）：worker 執行緒的存活數與峰值；dispatcher 停止後仍可讀（v053 M4）。
#[cfg(feature = "test-fakes")]
#[derive(Clone, Default)]
pub struct WorkerProbe(Arc<WorkerCounts>);

#[cfg(feature = "test-fakes")]
#[derive(Default)]
struct WorkerCounts {
    live: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
}

#[cfg(feature = "test-fakes")]
impl WorkerProbe {
    /// 目前存活（已進入執行緒主體、尚未結束）的 worker 數。
    pub fn live(&self) -> usize {
        self.0.live.load(std::sync::atomic::Ordering::SeqCst)
    }
    /// 曾同時存活的 worker 數最大值。
    pub fn peak(&self) -> usize {
        self.0.peak.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn enter(&self) -> WorkerGuard {
        use std::sync::atomic::Ordering;
        let now = self.0.live.fetch_add(1, Ordering::SeqCst) + 1;
        self.0.peak.fetch_max(now, Ordering::SeqCst);
        WorkerGuard(self.clone())
    }
}

#[cfg(feature = "test-fakes")]
struct WorkerGuard(WorkerProbe);

#[cfg(feature = "test-fakes")]
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        (self.0).0.live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 可回報失敗的 emit（Python `event_emit=self._log.write`：寫檔例外穿出 `_emit`）。`Err` 內容僅供診斷。
pub type FallibleEmit = Arc<dyn Fn(PyDict) -> Result<(), String> + Send + Sync>;

struct Job {
    fire: MatcherFire,
    line: String,
}

/// 至多 `per_daemon_max` 條按需建立的 worker thread `event-dispatch-N`（`dispatch` 先以 inflight 檢查，不阻塞）。
pub struct Dispatcher {
    shared: Arc<Shared>,
}

fn event(pairs: Vec<(&str, PyValue)>) -> PyDict {
    let mut d = PyDict::new();
    for (k, v) in pairs {
        d.insert(k, v);
    }
    d
}

impl Shared {
    fn halt_workers(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stopped = true;
        self.work.notify_all();
    }

    fn release(&self, rule_id: &str) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.busy.remove(rule_id);
        st.running.remove(rule_id);
        st.inflight = st.inflight.saturating_sub(1);
        if st.inflight == 0 {
            let _ = self.idle_tx.try_send(());
        }
    }

    /// Python `_run_handler` 的 `try/finally`：名額以 RAII 釋放；`run_inner` panic（Python 例外由 executor 吞掉）
    /// 時同樣釋放並由 worker 迴圈 `catch_unwind` 收斂，worker 存活（審查 sol-backfill p7-20261028 #1）。
    fn run_handler(&self, fire: MatcherFire, line: String) {
        struct Release<'a>(&'a Shared, String);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.release(&self.1);
            }
        }
        let _release = Release(self, fire.rule.rule_id.clone());
        self.run_inner(&fire, &line);
    }

    fn run_inner(&self, fire: &MatcherFire, line: &str) {
        let rule = &fire.rule;
        // 例外（壞 counter 檔）在 Python 穿出 try、只由 finally 釋放：不 emit。
        let Ok(counter) = self.counters.load(&rule.rule_id) else {
            return;
        };
        let new_fires = int_inc(&counter.fires);
        let payload = build_payload(fire, &new_fires, line);
        let inherited: Vec<(String, String)> = self
            .spawner
            .inherited_env_keys()
            .iter()
            .filter_map(|k| self.env.var(k).map(|v| (k.to_string(), v)))
            .collect();
        let env = build_env(fire, &new_fires, &inherited);
        let argv = match &rule.handler.exec {
            Some(exec) => exec.clone(),
            None => self
                .spawner
                .shell_argv(rule.handler.shell.as_deref().unwrap_or("")),
        };
        let spec = HandlerSpec {
            argv,
            env,
            stdin: stdin_bytes(&payload),
            timeout: rule.timeout(),
            tail_bytes: STDIO_TAIL_BYTES,
        };
        let abort = HandlerAbort::new();
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.aborting {
                abort.trigger();
            }
            st.running.insert(rule.rule_id.clone(), abort.clone());
        }
        let start = py_time_s(&*self.clock);
        let outcome = self.spawner.run(&spec, &abort);
        let duration = || PyValue::from(((py_time_s(&*self.clock) - start) * 1000.0) as i64);
        let wal_seq = PyValue::Int(PyInt::Small(i128::from(fire.wal_seq)));
        match outcome {
            HandlerOutcome::SpawnFailed(e) => {
                // 非 OSError 例外穿出 try、不 emit、不更新 counter：Popen 的 ValueError（嵌入 NUL）與
                // `communicate` 期限溢位的 OverflowError（`sw_pal::process::py_communicate_timeout_overflows`）。
                if e.os_code.is_none()
                    && e.winerror.is_none()
                    && e.kind == PalErrorKind::InvalidInput
                {
                    return;
                }
                if (self.emit)(event(vec![
                    ("type", PyValue::from("fire_failed")),
                    ("rule_id", PyValue::from(rule.rule_id.as_str())),
                    ("selector", PyValue::from(fire.selector.as_str())),
                    ("reason", PyValue::from(e.py_message.as_str())),
                ]))
                .is_err()
                {
                    return;
                }
            }
            HandlerOutcome::Completed {
                exit_code,
                stdout_tail,
                stderr_tail,
            } => {
                let tail = |b: &[u8]| {
                    let cut = b.len().saturating_sub(STDIO_TAIL_BYTES);
                    PyValue::from(decode_utf8_replace(&b[cut..]))
                };
                if (self.emit)(event(vec![
                    ("type", PyValue::from("fire_completed")),
                    ("rule_id", PyValue::from(rule.rule_id.as_str())),
                    ("selector", PyValue::from(fire.selector.as_str())),
                    (
                        "exit_code",
                        PyValue::from(sw_pal::process::py_returncode(exit_code)),
                    ),
                    ("duration_ms", duration()),
                    ("stdout_tail", tail(&stdout_tail)),
                    ("stderr_tail", tail(&stderr_tail)),
                    ("fire_count", PyValue::Int(new_fires.clone())),
                    ("wal_seq", wal_seq),
                ]))
                .is_err()
                {
                    return;
                }
            }
            HandlerOutcome::TimedOut => {
                if (self.emit)(event(vec![
                    ("type", PyValue::from("fire_timeout")),
                    ("rule_id", PyValue::from(rule.rule_id.as_str())),
                    ("selector", PyValue::from(fire.selector.as_str())),
                    ("duration_ms", duration()),
                    ("fire_count", PyValue::Int(new_fires.clone())),
                    ("wal_seq", wal_seq),
                ]))
                .is_err()
                {
                    return;
                }
            }
        }
        // 上面任一 emit 寫檔失敗即 return：Python `_emit` 例外穿出、跳過 `_post_fire_counter_update`，名額由
        // RAII 釋放（審查 sol-backfill p7-20261028 #2）。
        self.post_fire_counter_update(&rule.rule_id, new_fires);
    }

    /// `_post_fire_counter_update`：重讀 counter、寫回 fires 與完成時刻（例外在 Python 穿出並被 executor 吞掉）。
    fn post_fire_counter_update(&self, rule_id: &str, new_fires: PyInt) {
        let Ok(mut counter) = self.counters.load(rule_id) else {
            return;
        };
        counter.fires = new_fires;
        counter.last_fire_ts = Some(PyInt::Small(i128::from(py_time_ms(&*self.clock))));
        let _ = self.counters.save(rule_id, &counter);
    }

    /// worker 主體：先跑交給它的 job，之後取 `queue`；閒置超過 `idle_ttl` 或 stop 後（`queue` 已空）結束。
    /// 結束的判定與 `dispatch` 的「是否新建」判定都在 `state` 鎖內，兩者不會同時以為對方會接手。
    fn worker_main(self: Arc<Self>, slot: usize, first: Job) {
        #[cfg(feature = "test-fakes")]
        let _guard = self.probe.enter();
        let mut job = Some(first);
        while let Some(j) = job.take() {
            // run_inner panic 時名額已由 RAII 釋放，worker 存活（審查 sol-backfill p7-20261028 #1）。
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.run_handler(j.fire, j.line)
            }));
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut timed_out = false;
            job = loop {
                if let Some(next) = st.queue.pop_front() {
                    break Some(next);
                }
                // 此時本 worker 不在執行，其餘在途 job 各有自己的 worker，故結束後仍有 inflight <= workers。
                if st.stopped || timed_out {
                    st.workers -= 1;
                    st.names[slot] = false;
                    break None;
                }
                let (guard, res) = self
                    .work
                    .wait_timeout(st, self.idle_ttl)
                    .unwrap_or_else(|e| e.into_inner());
                st = guard;
                timed_out = res.timed_out();
            };
        }
    }
}

impl Dispatcher {
    pub fn start(
        per_daemon_max: usize,
        spawner: Arc<dyn HandlerSpawner>,
        counters: Arc<CounterStore>,
        emit: Arc<dyn Fn(PyDict) + Send + Sync>,
        env: Arc<dyn SysEnv>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let emit: FallibleEmit = Arc::new(move |ev| {
            emit(ev);
            Ok(())
        });
        Self::start_fallible(per_daemon_max, spawner, counters, emit, env, clock)
    }

    /// 同 [`Dispatcher::start`]，但 emit 可回報寫檔失敗：完成類事件（fire_completed／fire_timeout／fire_failed）
    /// 寫入失敗時不更新 counter（Python `_emit` 例外穿出 `_run_handler`）。凍結的 `start` 簽章不變。
    pub fn start_fallible(
        per_daemon_max: usize,
        spawner: Arc<dyn HandlerSpawner>,
        counters: Arc<CounterStore>,
        emit: FallibleEmit,
        env: Arc<dyn SysEnv>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self::with_idle_ttl(
            per_daemon_max,
            spawner,
            counters,
            emit,
            env,
            clock,
            WORKER_IDLE_TTL,
        )
    }

    fn with_idle_ttl(
        per_daemon_max: usize,
        spawner: Arc<dyn HandlerSpawner>,
        counters: Arc<CounterStore>,
        emit: FallibleEmit,
        env: Arc<dyn SysEnv>,
        clock: Arc<dyn Clock>,
        idle_ttl: Duration,
    ) -> Self {
        let (idle_tx, idle_rx) = crossbeam_channel::bounded(1);
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            work: Condvar::new(),
            idle_ttl,
            idle_tx,
            idle_rx,
            spawner,
            counters,
            emit,
            env,
            clock,
            max: per_daemon_max,
            #[cfg(feature = "test-fakes")]
            probe: WorkerProbe::default(),
            #[cfg(feature = "test-fakes")]
            fail_next_spawn: std::sync::atomic::AtomicBool::new(false),
        });
        Self { shared }
    }

    /// 在 `state` 鎖內建立一條 worker 並把 `first` 交給它；失敗時（執行緒資源耗盡）回 `Err`，`first` 丟棄。
    fn spawn_worker(&self, st: &mut State, first: Job) -> Result<(), ()> {
        #[cfg(feature = "test-fakes")]
        if self
            .shared
            .fail_next_spawn
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(());
        }
        let slot = match st.names.iter().position(|used| !used) {
            Some(slot) => slot,
            None => {
                st.names.push(false);
                st.names.len() - 1
            }
        };
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new()
            .name(format!("event-dispatch-{slot}"))
            .spawn(move || shared.worker_main(slot, first));
        match spawned {
            Ok(_) => {
                st.names[slot] = true;
                st.workers += 1;
                Ok(())
            }
            Err(_) => Err(()),
        }
    }

    pub fn dispatch(&self, fire: MatcherFire, matched_line: String) {
        let rule_id = fire.rule.rule_id.clone();
        {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return;
            }
            let dropped = |reason: &str| {
                event(vec![
                    ("type", PyValue::from("event_dropped")),
                    ("reason", PyValue::from(reason)),
                    ("rule_id", PyValue::from(rule_id.as_str())),
                    ("selector", PyValue::from(fire.selector.as_str())),
                ])
            };
            if st.busy.contains(&rule_id) {
                let _ = (self.shared.emit)(dropped("per_rule_busy"));
                return;
            }
            if st.inflight >= self.shared.max {
                let _ = (self.shared.emit)(dropped("per_daemon_saturated"));
                return;
            }
            st.busy.insert(rule_id.clone());
            st.inflight += 1;
            if st.workers >= st.inflight {
                // 有閒置（或剛跑完、正要回頭取 job）的 worker：排入並喚醒一條。
                st.queue.push_back(Job {
                    fire,
                    line: matched_line,
                });
                self.shared.work.notify_one();
                return;
            }
            let selector = fire.selector.clone();
            let job = Job {
                fire,
                line: matched_line,
            };
            if self.spawn_worker(&mut st, job).is_ok() {
                return;
            }
            // Python `submit` 例外：釋放名額後（鎖外）寫 fire_failed，不跑 handler、不動 counter。
            st.busy.remove(&rule_id);
            st.inflight -= 1;
            if st.inflight == 0 {
                let _ = self.shared.idle_tx.try_send(());
            }
            drop(st);
            let _ = (self.shared.emit)(event(vec![
                ("type", PyValue::from("fire_failed")),
                ("rule_id", PyValue::from(rule_id.as_str())),
                ("selector", PyValue::from(selector.as_str())),
                ("reason", PyValue::from(THREAD_START_FAILED)),
            ]));
        }
    }

    /// 只供測試（test-fakes）：同 [`Dispatcher::start`]，閒置 worker 的收回期限改為 `idle_ttl`（v053 M4）。
    #[cfg(feature = "test-fakes")]
    pub fn start_with_idle_ttl_for_test(
        per_daemon_max: usize,
        spawner: Arc<dyn HandlerSpawner>,
        counters: Arc<CounterStore>,
        emit: Arc<dyn Fn(PyDict) + Send + Sync>,
        env: Arc<dyn SysEnv>,
        clock: Arc<dyn Clock>,
        idle_ttl: Duration,
    ) -> Self {
        let emit: FallibleEmit = Arc::new(move |ev| {
            emit(ev);
            Ok(())
        });
        Self::with_idle_ttl(per_daemon_max, spawner, counters, emit, env, clock, idle_ttl)
    }

    /// 只供測試（test-fakes）：worker 執行緒的存活數觀察點（v053 M4）。
    #[cfg(feature = "test-fakes")]
    pub fn worker_probe_for_test(&self) -> WorkerProbe {
        self.shared.probe.clone()
    }

    /// 只供測試（test-fakes）：在途 job 數（排隊、交給新 worker、執行中，到 handler 收尾釋放名額為止）。
    #[cfg(feature = "test-fakes")]
    pub fn inflight_for_test(&self) -> usize {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inflight
    }

    /// 只供測試（test-fakes）：下一次建立 worker 執行緒時模擬 `Builder::spawn()` 失敗（v053 M4）。
    #[cfg(feature = "test-fakes")]
    pub fn fail_next_worker_spawn_for_test(&self) {
        self.shared
            .fail_next_spawn
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// 冪等；之後 `dispatch()` 直接丟棄（不 spawn、不計 fire_count），已在跑的 handler 不受影響（R1-F2）。
    pub fn close_intake(&self) {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
    }

    /// 先 close_intake；等到 deadline；逾時 `HandlerAbort::trigger()`，之後等到全部回收，最多 [`ABORT_GRACE`]。
    pub fn stop(self, deadline: Instant) -> DispatcherStopReport {
        self.close_intake();
        // 閒置 worker 立即結束；忙碌 worker 跑完當前 handler（與已排入的 job）後結束。
        self.shared.halt_workers();
        let shared = &self.shared;
        let wait_idle = |until: Instant| {
            // 從 Instant 期限取剩餘時間，再映射至注入的單調 Clock；FakeClock 因而能確定性推進 deadline。
            let remaining = until.saturating_duration_since(Instant::now());
            let wait_ns = remaining.as_nanos().min(u64::MAX as u128) as u64;
            let deadline_ns = shared.clock.mono_ns().saturating_add(wait_ns);
            loop {
                let inflight = shared
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .inflight;
                if inflight == 0 {
                    return 0;
                }
                if shared
                    .clock
                    .wait_until_or_cancel(deadline_ns, &shared.idle_rx)
                {
                    return shared
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .inflight;
                }
            }
        };
        if wait_idle(deadline) == 0 {
            return DispatcherStopReport::default();
        }
        let aborted = {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.aborting = true;
            for abort in st.running.values() {
                abort.trigger();
            }
            st.inflight
        };
        wait_idle(Instant::now() + ABORT_GRACE);
        let mut unreaped: Vec<String> = shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .busy
            .iter()
            .cloned()
            .collect();
        sw_proto::sort::stable_sort(&mut unreaped);
        DispatcherStopReport { aborted, unreaped }
    }
}

impl Drop for Dispatcher {
    /// 未經 `stop` 就丟棄時（或 `stop` 返回後）讓閒置 worker 結束，不等閒置期限。
    fn drop(&mut self) {
        self.shared.halt_workers();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DispatcherStopReport {
    pub aborted: usize,
    /// 寬限（[`ABORT_GRACE`]）後 run 仍未返回的 rule_id，依 rule_id 排序。
    pub unreaped: Vec<String>,
}

impl DispatcherStopReport {
    /// SC-11 細化的 WARNING 全文（`event dispatcher shutdown 逾時，終止 %d 個 handler`）；無 abort 時 `None`。
    pub fn warning(&self) -> Option<String> {
        (self.aborted > 0).then(|| {
            format!(
                "event dispatcher shutdown 逾時，終止 {} 個 handler",
                self.aborted
            )
        })
    }
}
