//! 規則比對與 matcher worker（P7 Task 12；`event_engine/matcher.py`）。
//!
//! - `PatternMatcher`：`regex` 直接編譯、`contains` 以 `re.escape` 後編譯；`regex` 只看前
//!   `REGEX_MATCH_INPUT_MAX`（4096）字元（Python 未安裝 google-re2 時的 `re` 回退路徑）。
//! - gate 順序：selector → scope → profile → max_fires → cooldown；`debug:true` 時被擋者發 `match_skipped`。
//! - `MatcherWorker`：thread `event-matcher`；`Mutex<VecDeque>` 有界佇列＋合併通知通道，滿載時 drop-oldest 並發
//!   `event_dropped`；單一 item 求值 panic 收斂為 WARNING；`stop` 等待 2 s 後 WARNING 並分離 thread。

use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::pyre::{compile_capturing, escape, PyRegex};

use super::counter::Counter;
use super::schema::{flags_from_string, Pattern, Rule, RuleError};

/// `schema.REGEX_MATCH_INPUT_MAX`。
const REGEX_MATCH_INPUT_MAX: usize = 4096;
/// `stop()` 的 `join(timeout=2.0)`。
const STOP_JOIN: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq)]
pub struct MatchResult {
    pub matched_text: String,
    pub groups: Vec<Option<String>>,
}

pub struct PatternMatcher {
    re: PyRegex,
    is_regex: bool,
}

impl PatternMatcher {
    pub fn new(p: &Pattern) -> Result<Self, RuleError> {
        let raw = match p.kind.as_str() {
            "regex" => p.value.clone(),
            "contains" | "event" => escape(&p.value),
            other => return Err(RuleError::Value(format!("unknown pattern kind: {other}"))),
        };
        let flags = flags_from_string(&p.flags)?;
        let re = compile_capturing(&raw, flags)
            .map_err(|error| RuleError::Value(format!("{error:?}")))?;
        Ok(PatternMatcher {
            re,
            is_regex: p.kind == "regex",
        })
    }

    /// regex：只看前 4096 字元。
    pub fn eval(&self, line: &str) -> Option<MatchResult> {
        let target = if self.is_regex && line.len() > REGEX_MATCH_INPUT_MAX {
            // 位元組數不超限時，字元數也不會超限；長輸入仍以 Unicode 字元計算邊界。
            let end = line.char_indices().nth(REGEX_MATCH_INPUT_MAX)
                .map_or(line.len(), |(index, _)| index);
            &line[..end]
        } else {
            line
        };
        let (matched_text, groups) = self.re.search_groups(target)?;
        Some(MatchResult {
            matched_text,
            groups,
        })
    }
}

/// Python 任意精度 int 的比較（`PyInt::Big` 為十進位字串）。
fn int_cmp(a: &PyInt, b: &PyInt) -> CmpOrdering {
    fn parts(v: &PyInt) -> (bool, String) {
        let s = match v {
            PyInt::Small(n) => n.to_string(),
            PyInt::Big(s) => s.clone(),
        };
        match s.strip_prefix('-') {
            Some(rest) => (true, rest.trim_start_matches('0').to_string()),
            None => (false, s.trim_start_matches('0').to_string()),
        }
    }
    let (an, ad) = parts(a);
    let (bn, bd) = parts(b);
    let mag = ad.len().cmp(&bd.len()).then_with(|| ad.cmp(&bd));
    match (an && !ad.is_empty(), bn && !bd.is_empty()) {
        (false, false) => mag,
        (true, true) => mag.reverse(),
        (true, false) => CmpOrdering::Less,
        (false, true) => CmpOrdering::Greater,
    }
}

/// Python 任意精度 int 的加法（十進位逐位；結果以 `PyInt::Big` 十進位字串表示，只供 [`int_cmp`] 比較）。
pub(crate) fn int_add(a: &PyInt, b: &PyInt) -> PyInt {
    fn parts(v: &PyInt) -> (bool, Vec<u8>) {
        let s = match v {
            PyInt::Small(n) => n.to_string(),
            PyInt::Big(s) => s.clone(),
        };
        let (neg, digits) = match s.strip_prefix('-') {
            Some(rest) => (true, rest.to_string()),
            None => (false, s),
        };
        // 低位在前
        (neg, digits.bytes().rev().map(|d| d - b'0').collect())
    }
    fn mag_cmp(a: &[u8], b: &[u8]) -> CmpOrdering {
        let trim = |v: &[u8]| v.len() - v.iter().rev().take_while(|d| **d == 0).count();
        let (la, lb) = (trim(a), trim(b));
        la.cmp(&lb)
            .then_with(|| a[..la].iter().rev().cmp(b[..lb].iter().rev()))
    }
    fn mag_add(a: &[u8], b: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
        let mut carry = 0u8;
        for i in 0..a.len().max(b.len()) {
            let sum = a.get(i).copied().unwrap_or(0) + b.get(i).copied().unwrap_or(0) + carry;
            out.push(sum % 10);
            carry = sum / 10;
        }
        if carry > 0 {
            out.push(carry);
        }
        out
    }
    /// 前提 `a >= b`。
    fn mag_sub(a: &[u8], b: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(a.len());
        let mut borrow = 0i8;
        for (i, digit) in a.iter().enumerate() {
            let mut d = *digit as i8 - b.get(i).copied().unwrap_or(0) as i8 - borrow;
            borrow = 0;
            if d < 0 {
                d += 10;
                borrow = 1;
            }
            out.push(d as u8);
        }
        out
    }
    let (an, ad) = parts(a);
    let (bn, bd) = parts(b);
    let (neg, mag) = if an == bn {
        (an, mag_add(&ad, &bd))
    } else if mag_cmp(&ad, &bd) != CmpOrdering::Less {
        (an, mag_sub(&ad, &bd))
    } else {
        (bn, mag_sub(&bd, &ad))
    };
    let mut text: String = mag.iter().rev().map(|d| char::from(b'0' + d)).collect();
    text = text.trim_start_matches('0').to_string();
    if text.is_empty() {
        return PyInt::Small(0);
    }
    if neg {
        text.insert(0, '-');
    }
    PyInt::Big(text)
}

pub fn apply_cooldown(rule: &Rule, c: &Counter, now_ms: i64) -> bool {
    let Some(last) = c.last_fire_ts.as_ref() else {
        return true;
    };
    if int_cmp(&rule.cooldown_ms, &PyInt::Small(0)) != CmpOrdering::Greater {
        return true;
    }
    // `(now_ms - last) >= cooldown_ms` ⇔ `now_ms >= last + cooldown_ms`（任意精度，不飽和）。
    int_cmp(
        &PyInt::Small(i128::from(now_ms)),
        &int_add(last, &rule.cooldown_ms),
    ) != CmpOrdering::Less
}

pub fn apply_max_fires(rule: &Rule, c: &Counter) -> bool {
    let Some(max) = rule.max_fires.as_ref().filter(|v| !v.is_null()) else {
        return true;
    };
    if c.exhausted {
        return false;
    }
    let max = match max {
        PyValue::Bool(b) => PyInt::Small(i128::from(*b)),
        PyValue::Int(i) => i.clone(),
        _ => return true,
    };
    int_cmp(&c.fires, &max) == CmpOrdering::Less
}

pub fn apply_scope(rule: &Rule, active_cmd_id: Option<&str>) -> bool {
    match rule.scope.as_str() {
        "any" => true,
        "spontaneous" => active_cmd_id.is_none(),
        "command_output" => active_cmd_id.is_some(),
        _ => false,
    }
}

pub fn apply_profile(rule: &Rule, com_profile: Option<&str>) -> bool {
    rule.profile == "ALL" || com_profile == Some(rule.profile.as_str())
}

pub trait MatcherContext: Send + Sync {
    fn active_cmd_id(&self, com: &str) -> Option<String>;
    /// C5：只觀察等待參數，不改變等待條件。
    #[cfg(feature = "test-fakes")]
    fn observe_idle_wait(&self, _timeout: Option<Duration>) {}
    fn com_profile(&self, com: &str) -> Option<String>;
    fn now_ms(&self) -> i64;
    fn emit_fire(&self, fire: MatcherFire);
    fn emit_event(&self, ev: PyDict);
    fn counter_for(&self, rule_id: &str) -> Counter;
    /// P7 Task 12：WARNING（Python `logging.warning` 的訊息本文）；預設寫 daemon stderr。
    fn warn(&self, msg: &str) {
        crate::daemon_log::line(crate::daemon_log::Level::Warning, &format!("WARNING {msg}"));
    }
    /// 測試決定性（二）：matcher 執行緒登記為靜止判定單位所用的追蹤器（假時鐘才有）。
    #[cfg(feature = "test-fakes")]
    fn settle_tracker(&self) -> Option<Arc<sw_pal::fakes::settle::SettleTracker>> {
        None
    }
}

pub struct MatcherFire {
    pub rule: Arc<Rule>,
    pub selector: String,
    pub m: MatchResult,
    pub wal_seq: u64,
    pub matched_at: i64,
    pub active_cmd_id: Option<String>,
}

struct Item {
    session_event: bool,
    selector: String,
    line: String,
    wal_seq: u64,
}

struct Compiled {
    rules: Vec<Arc<Rule>>,
    compiled: HashMap<String, Arc<PatternMatcher>>,
}

struct Shared {
    queue: Mutex<VecDeque<Item>>,
    wake_tx: crossbeam_channel::Sender<()>,
    wake_rx: crossbeam_channel::Receiver<()>,
    queue_max: usize,
    stop: AtomicBool,
    compiled: Mutex<Compiled>,
    ctx: Arc<dyn MatcherContext>,
}

fn dropped_event(selector: &str, wal_seq: u64) -> PyDict {
    let mut ev = PyDict::new();
    ev.insert("type", PyValue::from("event_dropped"));
    ev.insert("reason", PyValue::from("matcher_queue_overflow"));
    ev.insert("selector", PyValue::from(selector));
    ev.insert("wal_seq", PyValue::Int(PyInt::Small(i128::from(wal_seq))));
    ev
}

fn skipped_event(rule_id: &str, selector: &str, reason: &str) -> PyDict {
    let mut ev = PyDict::new();
    ev.insert("type", PyValue::from("match_skipped"));
    ev.insert("rule_id", PyValue::from(rule_id));
    ev.insert("selector", PyValue::from(selector));
    ev.insert("reason", PyValue::from(reason));
    ev
}

fn compile_all(rules: &[Arc<Rule>]) -> Result<HashMap<String, Arc<PatternMatcher>>, RuleError> {
    let mut out = HashMap::new();
    for rule in rules {
        out.insert(rule.rule_id.clone(), Arc::new(PatternMatcher::new(&rule.pattern)?));
    }
    Ok(out)
}

impl Shared {
    fn run(self: &Arc<Self>) {
        while !self.stop.load(Ordering::Acquire) {
            let item = self.queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
            let Some(item) = item else {
                // 停放不持 queue 鎖；通知有一格容量，檢查與等待之間到達的工作／停止不會遺失。
                #[cfg(feature = "test-fakes")]
                let _settle = {
                    let me = Arc::clone(self);
                    sw_pal::fakes::settle::park(
                        sw_pal::fakes::settle::ParkSpec::new("event matcher 等工作")
                            .pending(move || me.stop.load(Ordering::Acquire)
                                || me.queue.try_lock().map_or(true, |q| !q.is_empty())),
                    )
                };
                #[cfg(feature = "test-fakes")]
                self.ctx.observe_idle_wait(sw_pal::clock::idle_safety_interval());
                let safety = sw_pal::clock::idle_safety_interval()
                    .map(crossbeam_channel::after).unwrap_or_else(crossbeam_channel::never);
                crossbeam_channel::select! {
                    recv(&self.wake_rx) -> _ => {}
                    recv(safety) -> _ => {
                        let overdue = self.stop.load(Ordering::Acquire)
                            || !self.queue.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
                        if overdue {
                            crate::daemon_log::line(crate::daemon_log::Level::Debug, "event matcher 保底醒來，有工作待處理");
                        }
                    }
                }
                continue;
            };
            if self.stop.load(Ordering::Acquire) {
                return;
            }
            // 測試決定性（二）步驟 1：延遲注入點（test-fakes）：取出一行之後、比對之前。
            #[cfg(feature = "test-fakes")]
            sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Matcher);
            if catch_unwind(AssertUnwindSafe(|| self.evaluate(&item))).is_err() {
                self.ctx.warn(&format!(
                    "event matcher 求值失敗，丟棄此 item（selector={}）",
                    item.selector
                ));
            }
        }
    }

    fn evaluate(&self, item: &Item) {
        let (rules, compiled) = {
            let c = self.compiled.lock().unwrap_or_else(|e| e.into_inner());
            (c.rules.clone(), c.compiled.clone())
        };
        let ctx = &self.ctx;
        for rule in rules {
            if (rule.kind == "session_event") != item.session_event { continue; }
            if item.session_event && rule.pattern.value != item.line { continue; }
            if !rule.selectors.iter().any(|s| s == "ALL" || *s == item.selector) {
                continue;
            }
            let counter = ctx.counter_for(&rule.rule_id);
            let now = ctx.now_ms();
            let active = if item.session_event { None } else { ctx.active_cmd_id(&item.selector) };
            let profile = ctx.com_profile(&item.selector);
            let Some(pm) = compiled.get(&rule.rule_id) else {
                continue;
            };
            let Some(m) = pm.eval(&item.line) else {
                continue;
            };
            let reject = if !apply_scope(&rule, active.as_deref()) {
                Some("scope_mismatch")
            } else if !apply_profile(&rule, profile.as_deref()) {
                Some("profile_mismatch")
            } else if !apply_max_fires(&rule, &counter) {
                Some("exhausted")
            } else if !apply_cooldown(&rule, &counter, now) {
                Some("cooldown")
            } else {
                None
            };
            if let Some(reason) = reject {
                if rule.debug {
                    ctx.emit_event(skipped_event(&rule.rule_id, &item.selector, reason));
                }
                continue;
            }
            ctx.emit_fire(MatcherFire {
                rule: Arc::clone(&rule),
                selector: item.selector.clone(),
                m,
                wal_seq: item.wal_seq,
                matched_at: now,
                active_cmd_id: active,
            });
        }
    }
}

/// thread `event-matcher`；bounded(1024)，drop-oldest 由 `feed_line` 實作。
pub struct MatcherWorker {
    shared: Arc<Shared>,
    done: crossbeam_channel::Receiver<()>,
}

impl MatcherWorker {
    pub fn start(rules: Vec<Arc<Rule>>, ctx: Arc<dyn MatcherContext>, queue_max: usize) -> Result<Self, RuleError> {
        let compiled = compile_all(&rules)?;
        let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            wake_tx,
            wake_rx,
            queue_max,
            stop: AtomicBool::new(false),
            compiled: Mutex::new(Compiled { rules, compiled }),
            ctx,
        });
        let (done_tx, done) = crossbeam_channel::bounded(1);
        let worker = Arc::clone(&shared);
        // 測試決定性（二）：matcher 是靜止判定的單位（RX 行已交付、尚未比對完即算忙）；在交出端登記。
        #[cfg(feature = "test-fakes")]
        let settle_unit = shared
            .ctx
            .settle_tracker()
            .map(|tracker| tracker.unit("event matcher"));
        std::thread::Builder::new()
            .name("event-matcher".into())
            .spawn(move || {
                #[cfg(feature = "test-fakes")]
                let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
                worker.run();
                let _ = done_tx.send(());
            })
            .expect("無法建立 event-matcher thread");
        Ok(MatcherWorker { shared, done })
    }

    pub fn feed_line(&self, selector: &str, line: String, wal_seq: u64) {
        self.feed(selector, line, wal_seq, false);
    }

    pub fn feed_session_event(&self, selector: &str, event: &str) {
        self.feed(selector, event.to_string(), 0, true);
    }

    fn feed(&self, selector: &str, line: String, wal_seq: u64, session_event: bool) {
        let item = Item {
            session_event,
            selector: selector.to_string(),
            line,
            wal_seq,
        };
        let dropped = {
            let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            // session 事件（卡死／恢復）每次只送一筆、不會重送，因此不參與丟棄：滿了就丟最舊的 RX 行；
            // 佇列裡全是 session 事件時，新的 session 事件照樣排入（筆數受 session 狀態變化次數限制），RX 行則丟新的。
            if q.len() < self.shared.queue_max {
                q.push_back(item);
                None
            } else if let Some(i) = q.iter().position(|queued| !queued.session_event) {
                let oldest = q.remove(i).expect("position 剛找到");
                q.push_back(item);
                Some((oldest.selector, oldest.wal_seq))
            } else if item.session_event {
                q.push_back(item);
                None
            } else {
                // 含 queue_max == 0：新 item 自身被丟棄（Python 第二次 put_nowait 仍 Full）。
                Some((item.selector, item.wal_seq))
            }
        };
        let _ = self.shared.wake_tx.try_send(());
        if let Some((sel, seq)) = dropped {
            self.shared.ctx.emit_event(dropped_event(&sel, seq));
        }
    }

    /// Python：先換 `_rules` 再 `_rebuild_compiled`；重建失敗時回錯、`_compiled` 保留舊值。
    pub fn replace_rules(&self, rules: Vec<Arc<Rule>>) -> Result<(), RuleError> {
        let mut c = self.shared.compiled.lock().unwrap_or_else(|e| e.into_inner());
        c.rules = rules;
        c.compiled = compile_all(&c.rules)?;
        drop(c);
        let _ = self.shared.wake_tx.try_send(());
        Ok(())
    }

    pub fn stop(self) {
        self.shared.stop.store(true, Ordering::Release);
        let _ = self.shared.wake_tx.try_send(());
        if self.done.recv_timeout(STOP_JOIN).is_err() {
            self.shared.ctx.warn(
                "event-matcher thread did not exit within 2s; context may receive late callbacks",
            );
        }
    }
}
