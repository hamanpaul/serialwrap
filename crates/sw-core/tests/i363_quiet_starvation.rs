//! issue 363（BC-30）：一般 agent `line` 命令恢復靜置觀察期 Q，並加上飢餓上限 C。
//!
//! 規則來源：擁有者裁決 OD-119（DEC-01 丙、DEC-02 乙、DEC-03 甲、DEC-04 甲）與 363／364 聯合設計的情況表。
//! 本檔一列對應一個測試，函式名沿用情況表名稱：
//! - A01～A14：持續 log 下的完成（45／50／70／200 ms，以及同一次 write）。
//! - B01～B04：輸出中途的 prompt 樣式內容（提早完成與其已知限制）。
//! - C01～C09：守門列（不得加等待、不得放寬的規則）。
//! - `i363_extra_*`：情況表以外的補充列（跨 silence chunk、低鮑率的 C、human 否決、尾端候選的飢餓採用）。
//!
//! 名詞：
//! - t0：agent 命令 TX 完整送出、完成等待已開始的時刻；tP＝t0＋1 ms：回應批的發布時刻；D＝t0＋timeout_s。
//! - t_c：TX 邊界之後第一個合格候選出現在已發布批次的時刻；每筆命令只記一次，之後出現的候選不重設。
//! - C＝max(500 ms, 2Q)。
//!
//! 測試台共同約定：
//! - Q 取自產品碼：`ActorRig::product_line_quiet_controlled`（清除測試台預設的 Q=0 覆寫）。
//! - 時鐘只由測試推進（threaded FakeClock）；只等明確事件（完成等待進入點、每批分類事件、`LineQuietEvent`、
//!   reader 發布），不以牆鐘 sleep 等待；實時上限只是安全網。
//! - 完成等待者在「每一批已分類、尚未提交」時停住（[`Rig::publish`]），測試先推進時鐘、發布下一批，再放行，
//!   所以批次之間沒有排程競態。
//! - 「同一時刻」的先後順序都寫明：先提交＝先等到 `Committed` 再注入；先發布＝停在提交前、注入、再放行。

#![cfg(feature = "test-fakes")]

mod support;

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use support::*;
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::SessionRequest;
use sw_core::uart_bridge::{LineQuietEvent, RxShared, RxSnapshot};
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::traits::Clock;
use sw_proto::pyjson::{PyDict, PyValue};

const MS: u64 = 1_000_000;
/// 8N1 的公式 Q（`line_quiet::quiet_ns` 對照值）。
const Q_115200: u64 = 55_555_555;
const Q_38400: u64 = 66_666_666;
const Q_9600: u64 = 116_666_666;
const Q_1200: u64 = 583_333_333;
/// 飢餓上限（DEC-02 乙）：500 ms，且不小於 2Q；上列鮑率中只有 1200 由 2Q 決定。
const CAP: u64 = 500 * MS;
const READY_PROMPT: &str = "root@t:/# ";
/// 等待明確事件的總安全網上限（測試決定性（二）T2：以 SETTLE_HARD_LIMIT 為硬上限，非判定依據）。
/// 單次大量積壓的 `DeadlineClassified` 掃描在插樁下不會推進 `progress_key`，不能以較短停滯窗腰斬。
const SAFETY: Duration = sw_pal::fakes::settle::SETTLE_HARD_LIMIT;

/// 每一批分類事件的 hook 型別：（是否有合格候選, 快照）。
type BatchHook = Arc<dyn Fn(bool, &RxSnapshot) + Send + Sync>;

/// 完成等待者在每一批「已分類、未滿 Q、尚未提交」時送出事件並停住，直到測試放行；放行端消失後不再停住。
struct BatchGate {
    rx: Arc<RxShared>,
    seen: Sender<(bool, String)>,
    resume: Receiver<()>,
}

impl BatchGate {
    fn hook(self: &Arc<Self>) -> BatchHook {
        let gate = Arc::clone(self);
        Arc::new(move |classified, snapshot| {
            gate.rx.set_line_quiet_batch_hook_for_test(Some(gate.hook()));
            if gate.seen.send((classified, snapshot.text.clone())).is_ok() {
                // T3：測試刻意停住完成等待者；放行訊號送入之前不計入靜止，送入之後到真正接手之前算忙。
                sw_pal::fakes::settle::stall_until_ready("i363 BatchGate", &gate.resume);
                let _ = gate.resume.recv();
            }
        })
    }
}

/// 一筆 `line` 命令與其完成等待者的逐步操作台。
struct Rig {
    // 欄位順序即 drop 順序：先放開停住的等待者，再收 ActorRig。
    resume: Sender<()>,
    seen: Receiver<(bool, String)>,
    events: Receiver<LineQuietEvent>,
    h: ActorRig,
    cap: u64,
    tx_count: usize,
    id: String,
    t0: u64,
    /// 等待者目前停在某一批的分類事件上。
    held: bool,
    /// 已收到的批次分類事件數（逾時診斷用）。
    seen_count: usize,
    /// 已觀察到的靜置事件歷程（逾時診斷用）。
    events_seen: RefCell<Vec<LineQuietEvent>>,
}

fn profile_with_baud(baud: u32) -> String {
    SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        &format!("    timeout_s: 2.0\n    uart:\n      baud: {baud}\n"),
    )
}

/// 產品 Q 測試台：READY、時鐘只由測試推進。
fn product_rig(profile_yaml: &str, prompt: &str) -> ActorRig {
    let h = ActorRig::product_line_quiet_controlled(profile_yaml).ready_with_prompt(prompt.as_bytes());
    assert_eq!(h.rx.line_quiet_override_for_test(), None, "本檔一律使用產品 Q");
    h
}

/// 只推進受控時鐘到 `at` 並送一次 Tick（不等待牆鐘）。
///
/// 測試決定性（二）T1：推進之前先等到靜止（刻意停在 BatchGate 的完成等待者不計入，T3）；送出的 Tick 也等它處理完，
/// 不讓它排到之後才產生的事件（例如前一筆命令的結算）後面，提早派發排隊中的命令。
fn advance_to(h: &ActorRig, at: u64) {
    let now = h.clock.mono_ns();
    assert!(at >= now, "時鐘不得倒退：now={now}、at={at}");
    h.settle("i363 advance_to 推進前");
    h.clock.advance(Duration::from_nanos(at - now));
    h.send_control(ControlEvent::Tick);
    h.settle("i363 advance_to 推進後");
}

/// 雜訊批第 k 筆：`KDBG:tick:k\r\n`。
fn noise(k: usize) -> String {
    format!("KDBG:tick:{k}\r\n")
}

/// stdout 裡第 `range` 筆雜訊行（以換行相接）。
fn noise_lines(range: std::ops::RangeInclusive<usize>) -> String {
    range.map(|k| format!("KDBG:tick:{k}")).collect::<Vec<_>>().join("\n")
}

/// 找出換算回 ns 後恰為 `ns` 的 `timeout_s`（產品以 `(timeout_s * 1e9) as u64` 換算）。
fn timeout_of(ns: u64) -> f64 {
    let base = ns as f64 / 1e9;
    [base, f64::from_bits(base.to_bits() + 1), f64::from_bits(base.to_bits() - 1)]
        .into_iter()
        .find(|s| (s * 1e9) as u64 == ns)
        .unwrap_or_else(|| panic!("找不到恰為 {ns} ns 的 timeout_s"))
}

fn decision_metas(h: &ActorRig, cmd_id: &str) -> Vec<PyDict> {
    h.wal_all_rows()
        .into_iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("cmd_id").and_then(PyValue::as_str) == Some(cmd_id)
        })
        .filter_map(|row| match row.get("meta") {
            Some(PyValue::Dict(meta)) => Some(meta.clone()),
            _ => None,
        })
        .filter(|meta| meta.get("event").and_then(PyValue::as_str) == Some("command_prompt_decision"))
        .collect()
}

fn tx_since(h: &ActorRig, count: usize) -> Vec<u8> {
    h.wal_tx_payloads().into_iter().skip(count).flatten().collect()
}

impl Rig {
    /// 以產品 Q 送出 `line` 命令，等到完成等待者就位（期限已建立）為止。
    fn start(h: ActorRig, q: u64, command: &str, tweak: impl FnOnce(&mut sw_core::arbiter::SubmitReq)) -> Rig {
        let (seen_tx, seen) = unbounded();
        let (resume, resume_rx) = unbounded();
        let (event_tx, events) = unbounded();
        let gate = Arc::new(BatchGate { rx: Arc::clone(&h.rx), seen: seen_tx, resume: resume_rx });
        h.rx.set_line_quiet_batch_hook_for_test(Some(gate.hook()));
        h.rx.set_line_quiet_hook_for_test(Some(Arc::new(move |event| {
            let _ = event_tx.send(event);
        })));
        let (entered_tx, entered) = bounded(1);
        h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            let _ = entered_tx.send(());
        })));
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with(command, |request| {
            request.timeout_s = 2.0;
            tweak(request);
        });
        entered.recv_timeout(SAFETY).expect("命令已送出、完成等待已開始");
        let t0 = h.clock.mono_ns();
        Rig {
            resume,
            seen,
            events,
            h,
            cap: CAP.max(2 * q),
            tx_count,
            id,
            t0,
            held: false,
            seen_count: 0,
            events_seen: RefCell::new(Vec::new()),
        }
    }

    /// 決定性規則第 3 點：安全網逾時時回報掃描工作量、已分類批數、已見靜置事件、命令與 actor 狀態，便於區分慢與卡死。
    fn timeout_diag(&self, what: &str, elapsed: Duration) -> String {
        let record = self.h.command_get(&self.id);
        let actor_state = match self
            .h
            .request_async(SessionRequest::GetState)
            .recv_timeout(Duration::from_secs(2))
        {
            Ok(Ok(resp)) => match resp.get("session") {
                Some(PyValue::Dict(s)) => format!(
                    "state={:?} last_error={:?} fg_busy={:?}",
                    s.get("state"),
                    s.get("last_error"),
                    s.get("foreground_busy"),
                ),
                other => format!("unexpected={other:?}"),
            },
            Ok(Err(err)) => format!("rpc_err={err:?}"),
            Err(_) => "GetState 2s 逾時（actor 可能忙於處理或卡住）".to_string(),
        };
        let mut recent_events = self.events_seen.borrow().clone();
        while let Ok(ev) = self.events.try_recv() {
            recent_events.push(ev);
        }
        let tail_events: Vec<_> = recent_events.iter().rev().take(8).rev().collect();
        format!(
            "elapsed={elapsed:?} t0={} clock_ns={} deadline_work={} rx_bytes={} rx_len={} wait_progress={:?} \
             seen_batches={} seen_queued={} events_total={} tail_events={tail_events:?} \
             cmd_status={:?} cmd_done_at={:?} actor=({actor_state}) | {}",
            self.t0,
            self.h.clock.mono_ns(),
            self.h.rx.line_quiet_deadline_work_for_test(),
            self.h.rx.total_bytes(),
            self.h.rx.snapshot_len(),
            self.h.rx.snapshot_wait_progress_for_test(),
            self.seen_count,
            self.seen.len(),
            recent_events.len(),
            record.get("status"),
            record.get("done_at"),
            self.h.progress_diag(what),
        )
    }

    fn status(&self) -> PyValue {
        self.h.command_get(&self.id)["status"].clone()
    }

    fn assert_running(&self, what: &str) {
        assert_eq!(self.status(), PyValue::from("running"), "{what}：{:?}", self.h.command_get(&self.id));
        let metas = decision_metas(&self.h, &self.id);
        assert!(metas.is_empty(), "{what}：不得已寫 decision META：{metas:?}");
    }

    /// 命令已結束時立刻以可讀訊息失敗（未恢復 Q 時，命令會在 prompt 那一批就完成）。
    fn fail_if_finished(&self, what: &str) {
        let record = self.h.command_get(&self.id);
        assert!(
            matches!(record.get("done_at"), None | Some(PyValue::Null)),
            "等待「{what}」時命令已結束：距 t0 {} ns，status={:?} partial={:?} stdout={:?}",
            self.h.clock.mono_ns() - self.t0,
            record["status"], record["partial"], record["stdout"],
        );
    }

    fn release(&mut self) {
        if self.held {
            self.held = false;
            self.resume.send(()).expect("放行已分類批次");
        }
    }

    /// 等到以 `suffix` 結尾的批次完成分類；等待者停在該批（尚未提交），回傳是否有合格候選。
    fn wait_batch(&mut self, suffix: &[u8]) -> bool {
        let suffix = String::from_utf8(suffix.to_vec()).expect("測試刺激為 UTF-8");
        let started = Instant::now();
        let hard = started + SAFETY;
        loop {
            match self.seen.recv_timeout(Duration::from_millis(20)) {
                Ok((classified, text)) => {
                    self.seen_count += 1;
                    self.held = true;
                    if text.ends_with(&suffix) {
                        return classified;
                    }
                    self.release();
                }
                Err(_) => {
                    self.fail_if_finished("該批的靜置分類事件");
                    assert!(
                        Instant::now() < hard,
                        "等待批次分類逾時：{suffix:?}；{}",
                        self.timeout_diag("wait_batch", started.elapsed())
                    );
                }
            }
        }
    }

    /// 在 `at` 發布一批 RX，並等該批完成分類；此時命令必定仍在執行。
    fn publish(&mut self, at: u64, bytes: &[u8]) -> bool {
        advance_to(&self.h, at);
        self.h.inject_rx_reader_processed(bytes);
        self.release();
        let classified = self.wait_batch(bytes);
        self.assert_running("該批發布後、滿 Q 或 C 之前");
        classified
    }

    /// 自 `first_at` 起每 `period` 發布一筆雜訊，直到（不含）`until`；回傳下一筆編號。
    fn noise_until(&mut self, first_k: usize, first_at: u64, period: u64, until: u64) -> usize {
        let (mut k, mut at) = (first_k, first_at);
        while at < until {
            self.publish(at, noise(k).as_bytes());
            k += 1;
            at += period;
        }
        k
    }

    /// 等下一個靜置事件；命令提早結束或在此之前就採用者直接失敗。
    fn wait_event(&self, wanted: LineQuietEvent) {
        let started = Instant::now();
        let hard = started + SAFETY;
        loop {
            match self.events.recv_timeout(Duration::from_millis(20)) {
                Ok(event) => {
                    self.events_seen.borrow_mut().push(event);
                    if event == wanted {
                        return;
                    }
                    if matches!(
                        event,
                        LineQuietEvent::Committed { .. } | LineQuietEvent::DeadlineClassified { .. }
                    ) {
                        panic!("等待 {wanted:?} 時先收到終態事件 {event:?}（t0={}）", self.t0);
                    }
                }
                Err(_) => {
                    if !matches!(wanted, LineQuietEvent::Committed { .. } | LineQuietEvent::DeadlineClassified { .. }) {
                        self.fail_if_finished("靜置事件");
                    }
                    assert!(
                        Instant::now() < hard,
                        "等待靜置事件逾時：{wanted:?}（t0={}）；{}",
                        self.t0,
                        self.timeout_diag("wait_event", started.elapsed())
                    );
                }
            }
        }
    }

    /// 推進到 `at` 並確認命令仍在執行、零 decision META（`Deferred` 證明等待者在該刻評估過且未提交）。
    fn running_at(&mut self, at: u64) {
        advance_to(&self.h, at);
        self.release();
        self.wait_event(LineQuietEvent::Deferred { at_ns: at });
        self.assert_running("期限與 Q、C 都還沒到");
    }

    /// 命令恰在 `at` 採用：前 1 ns 仍在執行，到點才提交。
    fn commits_at(&mut self, at: u64) -> PyDict {
        self.running_at(at - 1);
        advance_to(&self.h, at);
        self.wait_event(LineQuietEvent::Committed { at_ns: at });
        self.h.wait_done(&self.id)
    }

    /// 「同刻、先發布」：等待者在 `at` 已分類、尚未提交時停住，注入 `bytes`，再放行。
    fn publish_first_at(&mut self, at: u64, bytes: &[u8]) {
        self.running_at(at - 1);
        let (judged_tx, judged) = bounded(1);
        let (go_tx, go) = bounded::<()>(1);
        self.h.rx.set_snapshot_wait_decision_hook_for_test(Some(Arc::new(move |matched, _: &RxSnapshot| {
            let _ = judged_tx.send(matched);
            // T3：刻意停在判定點；放行之前不計入靜止。
            sw_pal::fakes::settle::stall_until_ready("i363 判定點暫停", &go);
            let _ = go.recv();
        })));
        advance_to(&self.h, at);
        assert!(judged.recv_timeout(SAFETY).expect("到點時已分類"), "注入前必須已有可採用的候選");
        self.h.inject_rx_reader_processed(bytes);
        go_tx.send(()).expect("放行已失效的判定");
    }

    /// 停在某一批時推進到期限 `at`：以期限結算。
    fn times_out_at(&mut self, at: u64) -> PyDict {
        assert!(self.held, "期限列必須先停在最後一批");
        advance_to(&self.h, at);
        self.release();
        self.wait_event(LineQuietEvent::DeadlineClassified { at_ns: at });
        self.h.wait_done(&self.id)
    }

    fn assert_tx_only(&self, tx: &[u8]) {
        assert_eq!(tx_since(&self.h, self.tx_count), tx, "TX 只有命令本身，沒有救援鍵");
    }

    /// `done` 的結果欄位。
    fn assert_done(&self, record: &PyDict, stdout: &str, partial: bool) {
        assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
        assert_eq!(record["error_code"], PyValue::Null, "{record:?}");
        assert_eq!(record["stdout"], PyValue::from(stdout), "{record:?}");
        assert_eq!(record["partial"], PyValue::Bool(partial), "{record:?}");
    }

    /// 期限出口：PROMPT_TIMEOUT、partial、零救援、session 維持 READY。
    fn assert_uncertain(&self, record: &PyDict, stdout: &str) {
        assert_eq!(record["status"], PyValue::from("error"), "{record:?}");
        assert_eq!(record["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{record:?}");
        assert_eq!(record["partial"], PyValue::Bool(true), "{record:?}");
        assert_eq!(record["recovery_action"], PyValue::from("NONE"), "{record:?}");
        assert_eq!(record["stdout"], PyValue::from(stdout), "{record:?}");
        assert_eq!(self.h.get_state()["state"], PyValue::from("READY"));
    }

    /// 恰一筆 decision META，且各欄符合。
    fn assert_meta(&self, kind: &str, position: &str, reasons: &[&str], q: u64, anchor: u64, at: u64) {
        let metas = decision_metas(&self.h, &self.id);
        assert_eq!(metas.len(), 1, "恰寫一筆 decision META：{metas:?}");
        let meta = &metas[0];
        assert_eq!(meta.0.len(), 24, "line 命令的 META 固定 24 欄：{meta:?}");
        assert_eq!(meta["decision_kind"], PyValue::from(kind), "{meta:?}");
        assert_eq!(meta["candidate_position"], PyValue::from(position), "{meta:?}");
        assert_eq!(
            meta["reasons"],
            PyValue::List(reasons.iter().map(|reason| PyValue::from(*reason)).collect()),
            "{meta:?}"
        );
        assert_eq!(meta["quiet_required_ns"], PyValue::from(q as i64), "{meta:?}");
        assert_eq!(meta["quiet_anchor_mono_ns"], PyValue::from(anchor as i64), "{meta:?}");
        assert_eq!(meta["decision_mono_ns"], PyValue::from(at as i64), "{meta:?}");
    }
}

const RESPONSE: &[u8] = b"printf X\r\nX\r\nroot@t:/# ";
/// 已知字面的中間候選：滿 Q 採用、飢餓上限採用、期限結算各自的 reasons。
const MIDDLE_SETTLED: &[&str] = &["quiet_settled", "middle_prompt", "post_prompt_lines"];
const MIDDLE_STARVED: &[&str] = &["quiet_starved", "middle_prompt", "post_prompt_lines"];
const MIDDLE_DEADLINE: &[&str] = &["quiet_not_reached", "middle_prompt", "post_prompt_lines"];

fn start_printf(profile_yaml: &str, q: u64) -> Rig {
    Rig::start(product_rig(profile_yaml, READY_PROMPT), q, "printf X", |_| {})
}

// ---------------------------------------------------------------------------
// A 組：持續 log 下的完成
// ---------------------------------------------------------------------------

/// 雜訊間隔短於 Q：`first` 在 tP 發布，之後每 `period` 一筆，命令恰在 tP＋C 以飢餓上限採用。
/// 只適用沒有任何一筆雜訊落在 tP＋C 那一刻的列。
fn starved_row(profile_yaml: &str, q: u64, first: &[u8], first_k: usize, period: u64, stdout_head: &str, last_k: usize) {
    let mut r = start_printf(profile_yaml, q);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, first), "回應批已有合格候選");
    let cap_at = tp + r.cap;
    let next = r.noise_until(first_k, tp + period, period, cap_at);
    assert_eq!(next - 1, last_k, "上限之前發布的雜訊筆數");
    let anchor = tp + period * (next - first_k) as u64;
    assert_ne!(anchor + period, cap_at, "同刻列須明寫先後順序，不走本 helper");
    let record = r.commits_at(cap_at);
    r.assert_done(&record, &format!("{stdout_head}{}", noise_lines(0..=last_k)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, q, anchor, cap_at);
    r.assert_tx_only(b"printf X\n");
}

/// A01：115200、雜訊 45 ms。
#[test]
fn i363_noise_45ms_115200() {
    starved_row(SHELL_PROFILE, Q_115200, RESPONSE, 0, 45 * MS, "X\n", 10);
}

/// A02：115200、雜訊 50 ms；第 9 筆恰在 tP＋C，先發布，所以計入 stdout。
#[test]
fn i363_noise_50ms_115200() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let cap_at = tp + CAP;
    assert_eq!(r.noise_until(0, tp + 50 * MS, 50 * MS, cap_at), 9);
    r.publish_first_at(cap_at, noise(9).as_bytes());
    r.wait_event(LineQuietEvent::Committed { at_ns: cap_at });
    let record = r.h.wait_done(&r.id);
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=9)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, cap_at, cap_at);
    r.assert_tx_only(b"printf X\n");
}

/// 相位為 Q−1 ns：第一筆雜訊重設靜置，之後在下一筆雜訊前滿 Q（t＝tP＋2Q−1 ns），不需要上限。
fn phase_q_minus_1ns_row(baud: u32, q: u64, period: u64) {
    let mut r = start_printf(&profile_with_baud(baud), q);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let n0 = tp + q - 1;
    assert!(r.publish(n0, noise(0).as_bytes()));
    assert!(n0 + period > n0 + q, "下一筆雜訊在滿 Q 之後");
    let record = r.commits_at(n0 + q);
    r.assert_done(&record, "X\nKDBG:tick:0", true);
    r.assert_meta("completed", "middle", MIDDLE_SETTLED, q, n0, n0 + q);
    r.assert_tx_only(b"printf X\n");
}

/// 相位恰為 Q、先提交：滿 Q 當下已採用，之後到達的雜訊不回填。
fn phase_q_commit_first_row(baud: u32, q: u64) {
    let mut r = start_printf(&profile_with_baud(baud), q);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let record = r.commits_at(tp + q);
    r.h.inject_rx_reader_processed(noise(0).as_bytes());
    r.assert_done(&record, "X", false);
    assert_eq!(r.h.command_get(&r.id), record, "已完成結果不得被後到雜訊改寫");
    r.assert_meta("completed", "tail", &[], q, tp, tp + q);
    r.assert_tx_only(b"printf X\n");
}

/// A03：115200、雜訊 70 ms、相位 Q−1 ns。
#[test]
fn i363_noise_70ms_115200_phase_q_minus_1ns() {
    phase_q_minus_1ns_row(115_200, Q_115200, 70 * MS);
}

/// A04a：115200、雜訊 70 ms、相位 Q、先提交。
#[test]
fn i363_noise_70ms_115200_phase_q_commit_first() {
    phase_q_commit_first_row(115_200, Q_115200);
}

/// A04b：115200、雜訊 70 ms、相位 Q、先發布：舊判定失效且不寫 META，重新起算 Q。
#[test]
fn i363_noise_70ms_115200_phase_q_publish_first() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let n0 = tp + Q_115200;
    r.publish_first_at(n0, noise(0).as_bytes());
    assert!(r.wait_batch(noise(0).as_bytes()), "雜訊批仍有中間候選");
    r.assert_running("舊判定失效後");
    let record = r.commits_at(n0 + Q_115200);
    r.assert_done(&record, "X\nKDBG:tick:0", true);
    r.assert_meta("completed", "middle", MIDDLE_SETTLED, Q_115200, n0, n0 + Q_115200);
    r.assert_tx_only(b"printf X\n");
}

/// A05：38400、雜訊 70 ms、相位 Q−1 ns。
#[test]
fn i363_noise_70ms_38400_phase_q_minus_1ns() {
    phase_q_minus_1ns_row(38_400, Q_38400, 70 * MS);
}

/// A06：9600、雜訊 70 ms（短於該鮑率的 Q）。
#[test]
fn i363_noise_70ms_9600() {
    starved_row(&profile_with_baud(9_600), Q_9600, RESPONSE, 0, 70 * MS, "X\n", 6);
}

/// A07：115200、雜訊 200 ms、相位 Q、先提交。
#[test]
fn i363_noise_200ms_115200_phase_q_commit_first() {
    phase_q_commit_first_row(115_200, Q_115200);
}

/// A08：115200、雜訊 200 ms、相位 Q−1 ns。
#[test]
fn i363_noise_200ms_115200_phase_q_minus_1ns() {
    phase_q_minus_1ns_row(115_200, Q_115200, 200 * MS);
}

/// A09：9600、雜訊 200 ms、相位 Q、先提交。
#[test]
fn i363_noise_200ms_9600_phase_q_commit_first() {
    phase_q_commit_first_row(9_600, Q_9600);
}

/// A10：prompt 與 log 同一次 write，之後雜訊 45 ms。
#[test]
fn i363_same_write_prompt_glued_log() {
    starved_row(SHELL_PROFILE, Q_115200, b"printf X\r\nX\r\nroot@t:/# KDBG:tick:0\r\n", 1, 45 * MS, "X\n", 11);
}

/// A11：同一次 write，log 以換行開頭，之後雜訊 45 ms。
#[test]
fn i363_same_write_newline_led_log() {
    starved_row(SHELL_PROFILE, Q_115200, b"printf X\r\nX\r\nroot@t:/# \r\nKDBG:tick:0\r\n", 1, 45 * MS, "X\n\n", 11);
}

/// A12：log 在 prompt 之前、之後沒有雜訊：滿 Q 完成，partial 為 false，log 留在 stdout。
#[test]
fn i363_same_write_log_before_prompt() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, b"printf X\r\nX\r\nKDBG:tick:0\r\nroot@t:/# "));
    let record = r.commits_at(tp + Q_115200);
    r.assert_done(&record, "X\nKDBG:tick:0", false);
    r.assert_meta("completed", "tail", &[], Q_115200, tp, tp + Q_115200);
    r.assert_tx_only(b"printf X\n");
}

/// A13：上限那一刻視窗停在半行 log：不採用；該行補完（tP＋C＋1 ms）是第一個可採用的快照。
#[test]
fn i363_cap_expires_mid_log_line() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let cap_at = tp + CAP;
    assert_eq!(r.noise_until(0, tp + 45 * MS, 45 * MS, cap_at), 11);
    r.publish_first_at(cap_at, b"KDBG:ti");
    r.wait_event(LineQuietEvent::NoCandidate { at_ns: cap_at });
    r.assert_running("上限已到、但快照停在半行");
    advance_to(&r.h, cap_at + MS);
    r.h.inject_rx_reader_processed(b"ck:11\r\n");
    r.wait_event(LineQuietEvent::Committed { at_ns: cap_at + MS });
    let record = r.h.wait_done(&r.id);
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=11)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, cap_at + MS, cap_at + MS);
    r.assert_tx_only(b"printf X\n");
}

/// A14：第二個候選不重設 t_c：仍在第一個候選的 t_c＋C 採用，並取最新候選。
///
/// 情況表的刺激在 tP 與 tP＋C/2 之間沒有 RX，靜置會在 tP＋Q 先滿；本測試在其間補上 45 ms 雜訊，
/// 維持「Q 一直被重置」這個前提，期望值不變。
#[test]
fn i363_cap_later_candidate_does_not_reset_tc() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, b"printf X\r\nX\r\nroot@t:/# KDBG:tick:0\r\n"));
    let cap_at = tp + CAP;
    let second_at = tp + CAP / 2;
    assert_eq!(r.noise_until(1, tp + 45 * MS, 45 * MS, second_at), 6);
    assert!(r.publish(second_at, b"root@t:/# KDBG:tick:6\r\n"));
    assert_eq!(r.noise_until(7, second_at + 45 * MS, 45 * MS, cap_at), 12);
    let record = r.commits_at(cap_at);
    r.assert_done(&record, &format!("X\nroot@t:/# {}", noise_lines(0..=11)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, second_at + 5 * 45 * MS, cap_at);
    r.assert_tx_only(b"printf X\n");
}

// ---------------------------------------------------------------------------
// B 組：輸出中途的 prompt 樣式內容
// ---------------------------------------------------------------------------

const CAT_FIRST: &[u8] = b"cat log.txt\r\nline1\r\nroot@t:/# ls\r\nline2\r\n";
const CAT_REST: &[u8] = b"line3\r\nroot@t:/# ";
const CAT_FULL: &str = "line1\nroot@t:/# ls\nline2\nline3";

fn start_cat() -> Rig {
    Rig::start(product_rig(SHELL_PROFILE, READY_PROMPT), Q_115200, "cat log.txt", |_| {})
}

/// B01：真 prompt 在滿 Q 之前到達：不得提早完成，取最新候選。
#[test]
fn i363_midoutput_prompt_like_split_q_minus_1ns() {
    let mut r = start_cat();
    let tp = r.t0 + MS;
    assert!(r.publish(tp, CAT_FIRST), "prompt 樣式行之後全是完整行：已有合格候選");
    let rest_at = tp + Q_115200 - 1;
    assert!(r.publish(rest_at, CAT_REST));
    let record = r.commits_at(rest_at + Q_115200);
    r.assert_done(&record, CAT_FULL, false);
    r.assert_meta("completed", "tail", &[], Q_115200, rest_at, rest_at + Q_115200);
    r.assert_tx_only(b"cat log.txt\n");
}

/// B02a：輸出停頓恰為 Q、先提交：仍提早完成（殘餘限制）。
#[test]
fn i363_midoutput_prompt_like_split_q_commit_first() {
    let mut r = start_cat();
    let tp = r.t0 + MS;
    assert!(r.publish(tp, CAT_FIRST));
    let record = r.commits_at(tp + Q_115200);
    r.h.inject_rx_reader_processed(CAT_REST);
    r.assert_done(&record, "line1\nls\nline2", true);
    assert_eq!(r.h.command_get(&r.id), record, "後續輸出不回填");
    r.assert_meta("completed", "middle", MIDDLE_SETTLED, Q_115200, tp, tp + Q_115200);
    r.assert_tx_only(b"cat log.txt\n");
}

/// B02b：輸出停頓恰為 Q、先發布：舊判定失效，等真 prompt 再滿 Q。
#[test]
fn i363_midoutput_prompt_like_split_q_publish_first() {
    let mut r = start_cat();
    let tp = r.t0 + MS;
    assert!(r.publish(tp, CAT_FIRST));
    let rest_at = tp + Q_115200;
    r.publish_first_at(rest_at, CAT_REST);
    assert!(r.wait_batch(CAT_REST));
    r.assert_running("舊判定失效後");
    let record = r.commits_at(rest_at + Q_115200);
    r.assert_done(&record, CAT_FULL, false);
    r.assert_meta("completed", "tail", &[], Q_115200, rest_at, rest_at + Q_115200);
    r.assert_tx_only(b"cat log.txt\n");
}

/// B03：輸出持續超過 C、中途有 prompt 樣式行：在 tP＋C 提早完成（上限的已知代價）。
/// 每 10 ms 一批，恰在 tP＋C 的那一批先發布。
#[test]
fn i363_streaming_output_longer_than_cap() {
    let mut r = start_cat();
    let tp = r.t0 + MS;
    assert!(r.publish(tp, CAT_FIRST));
    let cap_at = tp + CAP;
    let line_at = |n: u64| tp + (n - 2) * 10 * MS;
    let mut n = 3;
    while line_at(n) < cap_at {
        assert!(r.publish(line_at(n), format!("line{n}\r\n").as_bytes()));
        n += 1;
    }
    assert_eq!((n, line_at(n)), (52, cap_at));
    r.publish_first_at(cap_at, format!("line{n}\r\n").as_bytes());
    r.wait_event(LineQuietEvent::Committed { at_ns: cap_at });
    let record = r.h.wait_done(&r.id);
    let lines: Vec<String> = (3..=52).map(|n| format!("line{n}")).collect();
    r.assert_done(&record, &format!("line1\nls\nline2\n{}", lines.join("\n")), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, cap_at, cap_at);
    advance_to(&r.h, tp + 2 * CAP);
    r.h.inject_rx_reader_processed(b"line103\r\nroot@t:/# ");
    assert_eq!(r.h.command_get(&r.id), record, "真 prompt 與後續輸出不回填");
    r.assert_tx_only(b"cat log.txt\n");
}

/// B04：輸出停在 prompt 樣式的尾行、之後 2 s 沒有 RX：滿 Q 即完成且 partial=false（已知限制，文件載明）。
#[test]
fn i363_prompt_like_tail_then_pause_known_limit() {
    let mut r = start_cat();
    let tp = r.t0 + MS;
    assert!(r.publish(tp, b"cat log.txt\r\nline1\r\nroot@t:/# "));
    let record = r.commits_at(tp + Q_115200);
    r.assert_done(&record, "line1", false);
    r.assert_meta("completed", "tail", &[], Q_115200, tp, tp + Q_115200);
    r.assert_tx_only(b"cat log.txt\n");
}

// ---------------------------------------------------------------------------
// C 組：守門列
// ---------------------------------------------------------------------------

/// C01：TX 之前的 prompt 不算候選，也不起算 t_c；雜訊從 TX 前就開始，R 在 t0＋300 ms 才到。
#[test]
fn i363_old_prompt_never_completes_new_command() {
    let h = product_rig(SHELL_PROFILE, READY_PROMPT);
    assert!(h.rx.snapshot_from(0).text.ends_with(READY_PROMPT), "TX 前視窗尾端是 READY 留下的 prompt");
    advance_to(&h, h.clock.mono_ns() + 45 * MS);
    h.inject_rx_reader_processed(noise(0).as_bytes());
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let t0 = r.t0;
    for k in 1..=6 {
        assert!(!r.publish(t0 + 45 * MS * k as u64, noise(k).as_bytes()), "R 之前不得有合格候選（k={k}）");
    }
    r.running_at(t0 + 300 * MS - 1);
    let tr = t0 + 300 * MS;
    assert!(r.publish(tr, RESPONSE));
    let next = r.noise_until(7, t0 + 315 * MS, 45 * MS, tr + CAP);
    assert_eq!(next, 18);
    let record = r.commits_at(tr + CAP);
    r.assert_done(&record, &format!("X\n{}", noise_lines(7..=17)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, t0 + 765 * MS, tr + CAP);
    r.assert_tx_only(b"printf X\n");
}

/// 靜置事件觀察者（不經 [`Rig`]，供不得進入靜置觀察的路徑使用）。
fn observe_events(h: &ActorRig) -> Receiver<LineQuietEvent> {
    let (tx, events) = unbounded();
    h.rx.set_line_quiet_hook_for_test(Some(Arc::new(move |event| {
        let _ = tx.send(event);
    })));
    events
}

fn no_quiet_events(events: &Receiver<LineQuietEvent>, what: &str) {
    let seen: Vec<LineQuietEvent> = events.try_iter().collect();
    assert!(seen.is_empty(), "{what}不得進入靜置觀察：{seen:?}");
}

fn wait_tx(h: &ActorRig, payload: &[u8]) {
    h.wait_for("TX 寫出", |h| h.wal_tx_payloads().iter().any(|p| p == payload));
}

/// C02：指定 completion_regex：回應到達當下完成，不加 Q、不加 C。
#[test]
fn i363_completion_regex_ignores_q_and_cap() {
    let h = product_rig(SHELL_PROFILE, READY_PROMPT);
    let events = observe_events(&h);
    h.inject_rx_reader_processed(noise(0).as_bytes());
    let id = h.submit_with("printf __M__", |request| {
        request.timeout_s = 2.0;
        request.completion_regex = Some("__M__".into());
    });
    wait_tx(&h, b"printf __M__\n");
    let tp = h.clock.mono_ns() + MS;
    advance_to(&h, tp);
    h.inject_rx_reader_processed(b"printf __M__\r\n__M__\r\nroot@t:/# ");
    let record = h.wait_done(&id);
    assert_eq!(h.clock.mono_ns(), tp, "完成不消耗任何時間");
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["partial"], PyValue::Bool(false), "{record:?}");
    assert_eq!(record["stdout"], PyValue::from("__M__"), "{record:?}");
    for k in 1..=3 {
        advance_to(&h, tp + 45 * MS * k as u64);
        h.inject_rx_reader_processed(noise(k).as_bytes());
    }
    assert_eq!(h.command_get(&id), record, "後續雜訊不改寫結果");
    no_quiet_events(&events, "completion_regex 命令");
}

fn tail_text(tail: &PyDict) -> String {
    let PyValue::List(chunks) = &tail["chunks"] else {
        panic!("result-tail chunks 應為 list：{tail:?}");
    };
    chunks.iter().map(|chunk| chunk.as_str().expect("capture chunk 為文字")).collect()
}

/// C03：background：回應到達當下完成並回 capture id，雜訊照常進 capture，不加 Q、不加 C。
#[test]
fn i363_background_ignores_q_and_cap() {
    let h = product_rig(SHELL_PROFILE, READY_PROMPT);
    let events = observe_events(&h);
    h.inject_rx_reader_processed(noise(0).as_bytes());
    let id = h.submit_with("printf X", |request| {
        request.timeout_s = 2.0;
        request.mode = "background".into();
    });
    wait_tx(&h, b"printf X\n");
    let tp = h.clock.mono_ns() + MS;
    advance_to(&h, tp);
    h.inject_rx_reader_processed(RESPONSE);
    let record = h.wait_done(&id);
    assert_eq!(h.clock.mono_ns(), tp, "background 完成不消耗任何時間");
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["execution_mode"], PyValue::from("background"), "{record:?}");
    assert_eq!(record["background_capture_id"], PyValue::from(id.clone()), "{record:?}");
    for k in 1..=3 {
        advance_to(&h, tp + 45 * MS * k as u64);
        h.inject_rx_reader_processed(noise(k).as_bytes());
    }
    // reader 發布不等於 actor 已派送進 capture，等最後一筆雜訊確實進入 capture 再斷言。
    let result_tail = |h: &ActorRig| {
        h.request(SessionRequest::ResultTail { cmd_id: id.clone(), from_chunk: 0, limit: 200 })
    };
    h.wait_for("最後一筆雜訊進入 background capture", |h| tail_text(&result_tail(h)).contains("KDBG:tick:3"));
    let text = tail_text(&result_tail(&h));
    for k in 1..=3 {
        assert!(text.contains(&format!("KDBG:tick:{k}")), "capture 應含每筆雜訊：{text:?}");
    }
    no_quiet_events(&events, "background 命令");
}

/// C04：passthrough 以 completion_regex 完成（SC-35）：回應到達當下完成，行為不變。
#[test]
fn i363_passthrough_unchanged() {
    let h = ActorRig::product_line_quiet_controlled(PASSTHROUGH_PROFILE).attach();
    let events = observe_events(&h);
    h.wait_state("ATTACHED");
    for _ in 0..31 {
        advance_to(&h, h.clock.mono_ns() + 1_000 * MS);
    }
    h.wait_state("READY");
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf __M__", |request| {
        request.timeout_s = 2.0;
        request.completion_regex = Some("__M__\r\n".into());
    });
    wait_tx(&h, b"printf __M__\n");
    let tp = h.clock.mono_ns() + MS;
    advance_to(&h, tp);
    h.inject_rx_reader_processed(b"__M__\r\nroot@t:/# ");
    let record = h.wait_done(&id);
    assert_eq!(h.clock.mono_ns(), tp, "passthrough 完成不消耗任何時間");
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["partial"], PyValue::Bool(false), "{record:?}");
    // SC-35 既有擷取規則：passthrough 保留完成標記之後同批到達的內容。
    assert_eq!(record["stdout"], PyValue::from("__M__\nroot@t:/# "), "{record:?}");
    assert_eq!(tx_since(&h, tx_count), b"printf __M__\n");
    no_quiet_events(&events, "passthrough 命令");
}

/// C05：採用時刻正好等於期限 D 時，期限優先：(1) 滿 Q 的時刻等於 D；(2) 飢餓上限的時刻等於 D。
#[test]
fn i363_deadline_wins_tie() {
    let mut r = Rig::start(product_rig(SHELL_PROFILE, READY_PROMPT), Q_115200, "printf X", |request| {
        request.timeout_s = timeout_of(MS + Q_115200);
    });
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let record = r.times_out_at(tp + Q_115200);
    r.assert_uncertain(&record, "X");
    r.assert_meta("deadline", "tail", &["quiet_not_reached"], Q_115200, tp, tp + Q_115200);
    r.assert_tx_only(b"printf X\n");

    let mut r = Rig::start(product_rig(SHELL_PROFILE, READY_PROMPT), Q_115200, "printf X", |request| {
        request.timeout_s = timeout_of(MS + CAP);
    });
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    assert_eq!(r.noise_until(0, tp + 45 * MS, 45 * MS, tp + CAP), 11);
    let record = r.times_out_at(tp + CAP);
    r.assert_uncertain(&record, &format!("X\n{}", noise_lines(0..=10)));
    r.assert_meta("deadline", "middle", MIDDLE_DEADLINE, Q_115200, tp + 495 * MS, tp + CAP);
    r.assert_tx_only(b"printf X\n");
}

/// C06：`=>` 結尾（後面黏 log）的行不是候選，也不起算 t_c；真 prompt 到達後才起算。
#[test]
fn i363_arrow_tail_with_glued_log_not_prompt() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
    let mut r = Rig::start(product_rig(&profile, READY_PROMPT), Q_115200, "get X", |_| {});
    let tp = r.t0 + MS;
    assert!(
        !r.publish(tp, b"get X\r\nX.Timeout => 0\r\nX.DNSServer => KDBG:tick:0\r\n"),
        "`=>` 結尾的行不得成為候選"
    );
    for k in 1..=6 {
        assert!(!r.publish(tp + 45 * MS * k as u64, noise(k).as_bytes()), "真 prompt 之前不得有合格候選（k={k}）");
    }
    r.running_at(tp + 300 * MS - 1);
    let tr = tp + 300 * MS;
    assert!(r.publish(tr, b"after\r\nroot@t:/# "));
    assert_eq!(r.noise_until(7, tp + 315 * MS, 45 * MS, tr + CAP), 18);
    let record = r.commits_at(tr + CAP);
    let stdout = format!(
        "X.Timeout => 0\nX.DNSServer => KDBG:tick:0\n{}\nafter\nroot@t:/# {}",
        noise_lines(1..=6),
        noise_lines(7..=17)
    );
    r.assert_done(&record, &stdout, true);
    r.assert_meta(
        "completed", "middle",
        &["regex_only", "quiet_starved", "middle_prompt", "post_prompt_lines"],
        Q_115200, tp + 765 * MS, tr + CAP,
    );
    r.assert_tx_only(b"get X\n");
}

/// C07：純符號 prompt（DEC-03 甲：與其他 prompt 同一套規則）：在 tP＋C 採用，保留整個候選行。
#[test]
fn i363_symbol_only_prompt_under_log() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "(?m)^~ # ");
    let h = product_rig(&profile, "~ # ");
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "純符號 prompt 不學字面");
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let tp = r.t0 + MS;
    assert!(r.publish(tp, b"printf X\r\nX\r\n~ # "));
    let cap_at = tp + CAP;
    assert_eq!(r.noise_until(0, tp + 45 * MS, 45 * MS, cap_at), 11);
    let record = r.commits_at(cap_at);
    r.assert_done(&record, &format!("X\n~ # {}", noise_lines(0..=10)), true);
    r.assert_meta(
        "completed", "middle",
        &["regex_only", "quiet_starved", "middle_prompt", "post_prompt_lines"],
        Q_115200, tp + 495 * MS, cap_at,
    );
    r.assert_tx_only(b"printf X\n");
}

/// C08：寬鬆 regex 且沒有字面（DEC-03 甲）：在 tP＋C 採用，保留整個候選行。
#[test]
fn i363_loose_regex_no_literal_under_log() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
    let h = product_rig(&profile, READY_PROMPT);
    h.rx.clear();
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "clear 後沒有字面");
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let cap_at = tp + CAP;
    assert_eq!(r.noise_until(0, tp + 45 * MS, 45 * MS, cap_at), 11);
    let record = r.commits_at(cap_at);
    r.assert_done(&record, &format!("X\nroot@t:/# {}", noise_lines(0..=10)), true);
    r.assert_meta(
        "completed", "middle",
        &["regex_only", "tx_boundary_echo_assumed", "quiet_starved", "middle_prompt", "post_prompt_lines"],
        Q_115200, tp + 495 * MS, cap_at,
    );
    r.assert_tx_only(b"printf X\n");
}

/// C09：命令開始時已有 human 訊號：中間候選不採用，C 也不解除否決，等到期限。
/// 命令在期限前不可能完成，故不需逐批停住，未恢復 Q 時也成立。
#[test]
fn i363_human_signal_vetoes_middle_candidate() {
    let h = product_rig(SHELL_PROFILE, READY_PROMPT);
    h.rx.record_human_tx_for_test(b"echo HUMAN_PENDING\n", &*h.clock);
    assert!(h.rx.human_tx_state().pending_human);
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    // 本列不停住等待者：放行端換成已關閉的通道。
    r.resume = unbounded().0;
    let (t0, tp) = (r.t0, r.t0 + MS);
    let deadline = t0 + 2_000 * MS;
    advance_to(&r.h, tp);
    r.h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/# KDBG:tick:0\r\n");
    let mut k = 1;
    while tp + 45 * MS * k as u64 <= deadline - 1 {
        advance_to(&r.h, tp + 45 * MS * k as u64);
        r.h.inject_rx_reader_processed(noise(k).as_bytes());
        k += 1;
    }
    advance_to(&r.h, deadline - 1);
    r.assert_running("human 否決期間");
    advance_to(&r.h, deadline);
    let record = r.h.wait_done(&r.id);
    // human 訊號使行首來源不明，既有 BC-22 出口保留 echo 行與全部已到達內容。
    r.assert_uncertain(&record, &format!("printf X\nX\nroot@t:/# {}", noise_lines(0..=k - 1)));
    assert!(decision_metas(&r.h, &r.id).is_empty(), "human 否決的期限出口不寫 decision META");
    r.assert_tx_only(b"printf X\n");
}

// ---------------------------------------------------------------------------
// 補充列（情況表以外）
// ---------------------------------------------------------------------------

/// t_c 屬於整筆命令：silence chunk（`min(timeout_s, 30 s)`）到期重入等待時不得重新起算。
#[test]
fn i363_extra_cap_survives_silence_chunk() {
    let mut r = Rig::start(product_rig(SHELL_PROFILE, READY_PROMPT), Q_115200, "printf X", |request| {
        request.timeout_s = 0.2;
        request.expected_duration_s = Some(2.0);
    });
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let cap_at = tp + CAP;
    assert_eq!(r.noise_until(0, tp + 45 * MS, 45 * MS, cap_at), 11);
    let record = r.commits_at(cap_at);
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=10)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, tp + 495 * MS, cap_at);
    r.assert_tx_only(b"printf X\n");
}

/// t_c 是候選「發布」的時刻，不是等待者讀到的時刻：等待者停在 echo 批時連續發布多批，放行後一次讀到，
/// t_c 仍是第一個合格批次。`half_line` 時最新快照停在半行 log（本身沒有合格候選），也要回溯得到。
fn coalesced_batches_row(half_line: bool) {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + 2 * MS;
    assert!(!r.publish(r.t0 + MS, b"printf X\r\n"), "只有 echo，沒有候選");
    advance_to(&r.h, tp);
    r.h.inject_rx_reader_processed(b"X\r\nroot@t:/# ");
    advance_to(&r.h, tp + 45 * MS);
    let first = if half_line { "KDBG:ti" } else { "KDBG:tick:0\r\n" };
    r.h.inject_rx_reader_processed(first.as_bytes());
    r.release();
    assert_eq!(r.wait_batch(first.as_bytes()), !half_line, "放行後一次讀到兩批");
    if half_line {
        assert!(r.publish(tp + 46 * MS, b"ck:0\r\n"));
    }
    let cap_at = tp + CAP;
    assert_eq!(r.noise_until(1, tp + 90 * MS, 45 * MS, cap_at), 11);
    let record = r.commits_at(cap_at);
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=10)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, tp + 495 * MS, cap_at);
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i363_extra_tc_is_publication_time_when_batches_coalesce() {
    coalesced_batches_row(false);
    coalesced_batches_row(true);
}

/// 低鮑率（1200）的 2Q 大於 500 ms：C＝2Q。
#[test]
fn i363_extra_low_baud_cap_is_two_q() {
    let mut r = start_printf(&profile_with_baud(1_200), Q_1200);
    assert_eq!(r.cap, 1_166_666_666);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let cap_at = tp + r.cap;
    assert_eq!(r.noise_until(0, tp + 500 * MS, 500 * MS, cap_at), 2);
    let record = r.commits_at(cap_at);
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=1)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_1200, tp + 1_000 * MS, cap_at);
    r.assert_tx_only(b"printf X\n");
}

/// 候選已出現（t_c 已記）之後才有 human 訊號：上限到達時仍受 human 否決，等到期限。
#[test]
fn i363_extra_human_signal_after_tc_still_vetoes_cap() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    assert!(r.publish(tp + 45 * MS, noise(0).as_bytes()));
    r.h.rx.record_human_tx_for_test(b"h", &*r.h.clock);
    let cap_at = tp + CAP;
    let mut k = 1;
    while tp + 45 * MS * (k + 1) as u64 <= cap_at {
        assert!(!r.publish(tp + 45 * MS * (k + 1) as u64, noise(k).as_bytes()), "human 訊號之後不得有合格候選");
        k += 1;
    }
    // 上限之後由主等待路徑判定；期限前持續雜訊，命令始終不得採用。
    advance_to(&r.h, cap_at);
    r.release();
    r.wait_event(LineQuietEvent::NoCandidate { at_ns: cap_at });
    r.assert_running("上限已到、human 否決仍有效");
    let deadline = r.t0 + 2_000 * MS;
    while tp + 45 * MS * (k + 1) as u64 <= deadline - 1 {
        advance_to(&r.h, tp + 45 * MS * (k + 1) as u64);
        r.h.inject_rx_reader_processed(noise(k).as_bytes());
        k += 1;
    }
    advance_to(&r.h, deadline - 1);
    r.assert_running("期限前 1 ns");
    advance_to(&r.h, deadline);
    let record = r.h.wait_done(&r.id);
    assert_eq!(record["status"], PyValue::from("error"), "{record:?}");
    assert_eq!(record["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{record:?}");
    assert_eq!(record["partial"], PyValue::Bool(true), "{record:?}");
    assert!(decision_metas(&r.h, &r.id).is_empty());
    r.assert_tx_only(b"printf X\n");
}

/// 每筆 log 之後板子重印 prompt：上限到達時的快照是尾端候選，結果為完整（partial=false），reason 仍記飢餓採用。
#[test]
fn i363_extra_cap_adopts_tail_candidate() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let cap_at = tp + CAP;
    for k in 0..=10_u64 {
        assert!(r.publish(tp + 45 * MS * (k + 1), format!("\r\nKDBG:tick:{k}\r\nroot@t:/# ").as_bytes()));
    }
    let record = r.commits_at(cap_at);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["partial"], PyValue::Bool(false), "{record:?}");
    let stdout = record["stdout"].as_str().unwrap_or_default();
    assert!(stdout.starts_with("X\nroot@t:/# \nKDBG:tick:0\n"), "{record:?}");
    assert!(stdout.ends_with("KDBG:tick:10"), "{record:?}");
    r.assert_meta("completed", "tail", &["quiet_starved"], Q_115200, tp + 495 * MS, cap_at);
    r.assert_tx_only(b"printf X\n");
}

// ---------------------------------------------------------------------------
// 規則 C-1a：已記下 t_c、候選還在時，期限到以 U 結算（零救援 TX、session 不降級、佇列不沖）
// ---------------------------------------------------------------------------

/// 出貨 op3-template 的 prompt_regex：只認視窗尾端。
const LOOSE_SHELL: &str = r".*[$#] $";
/// 出貨 brcm-template 的 prompt_regex。
const BRCM: &str = r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$";
/// 出貨 prpl-template 的 prompt_regex 與其 prompt。
const PRPL: &str = "(?m)^root@prplOS:.*# ";
const PRPL_PROMPT: &str = "root@prplOS:/# ";

fn profile_with_regex(regex: &str) -> String {
    SHELL_PROFILE.replace("(?m)^root@t:.*# ", regex)
}

/// 期限前的持續 log：自 `D−255 ms` 起每 45 ms 一筆（tick 0～5），最後在 `D−10 ms` 停在半行 `KDBG:ti`。
fn noise_then_half_line(r: &mut Rig, deadline: u64) {
    for k in 0..=5_u64 {
        r.publish(deadline - 255 * MS + 45 * MS * k, noise(k as usize).as_bytes());
    }
    assert!(!r.publish(deadline - 10 * MS, b"KDBG:ti"), "停在半行的快照沒有合格候選");
}

/// 板子對救援鍵的回應；只有走 recovery 的列會用到。
fn answer_rescue(h: &ActorRig) {
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
}

/// 期限前先排入另一個 agent 的命令；回傳其 id 與「它的完成等待已開始」的通知。
fn queue_other_agent(r: &Rig) -> (String, Receiver<()>) {
    let id = r.h.submit_with("printf Y", |request| {
        request.source = "agent:other".into();
        request.timeout_s = 2.0;
    });
    assert_eq!(r.h.command_get(&id)["status"], PyValue::from("accepted"), "前一筆還在執行，先排隊");
    let (entered_tx, entered) = bounded(1);
    r.h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        let _ = entered_tx.send(());
    })));
    (id, entered)
}

/// U 結算後，排隊中的命令沒有被沖掉，照常送出並完成。
fn queued_command_completes(r: &mut Rig, queued: (String, Receiver<()>), prompt: &str) {
    let (id, entered) = queued;
    r.resume = unbounded().0;
    entered.recv_timeout(SAFETY).expect("排隊中的命令在前一筆結算後開始");
    r.h.inject_rx_reader_processed(format!("ck:6\r\nprintf Y\r\nY\r\n{prompt}").as_bytes());
    advance_to(&r.h, r.h.clock.mono_ns() + Q_115200);
    let record = r.h.wait_done(&id);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["error_code"], PyValue::Null, "排隊中的命令不得被 recovery 沖掉：{record:?}");
    r.assert_tx_only(b"printf X\nprintf Y\n");
}

/// prompt 在 D−300 ms 出現、之後持續 log、期限當下停在半行：U、零救援，排隊中的命令照常執行。
fn deadline_after_candidate_row(regex: &str, prompt: &str) {
    let h = product_rig(&profile_with_regex(regex), prompt);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let queued = queue_other_agent(&r);
    let deadline = r.t0 + 2_000 * MS;
    assert!(!r.publish(r.t0 + MS, b"printf X\r\nX\r\n"), "prompt 之前沒有候選");
    assert!(r.publish(deadline - 300 * MS, prompt.as_bytes()));
    noise_then_half_line(&mut r, deadline);
    let record = r.times_out_at(deadline);
    r.assert_uncertain(&record, &format!("X\n{}\nKDBG:ti", noise_lines(0..=5)));
    r.assert_meta("deadline", "middle", MIDDLE_DEADLINE, Q_115200, deadline - 10 * MS, deadline);
    queued_command_completes(&mut r, queued, prompt);
}

#[test]
fn i363_deadline_after_candidate_midline_log_no_rescue_loose_shell() {
    deadline_after_candidate_row(LOOSE_SHELL, READY_PROMPT);
}

#[test]
fn i363_deadline_after_candidate_midline_log_no_rescue_default() {
    deadline_after_candidate_row(PRPL, PRPL_PROMPT);
}

/// log 以換行開頭、行尾不換行：每個快照都停在半行，期限以 U 結算。
/// `continuous=true` 時 log 持續到期限，但 prompt 出現後未滿 C（滿 C 者見 `i474_h11`）；
/// `continuous=false` 時只有一筆、之後完全安靜；停在半行不清除 t_c，結果相同。
fn newline_led_log_row(continuous: bool) {
    let h = product_rig(&profile_with_regex(LOOSE_SHELL), READY_PROMPT);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let deadline = r.t0 + 2_000 * MS;
    let tp = if continuous { deadline - 450 * MS } else { r.t0 + MS };
    assert!(r.publish(tp, RESPONSE));
    let last = if continuous { 8 } else { 0 };
    for k in 0..=last {
        let at = tp + 45 * MS * (k as u64 + 1);
        assert!(!r.publish(at, format!("\r\nKDBG:tick:{k}").as_bytes()), "停在半行（k={k}）");
    }
    let record = r.times_out_at(deadline);
    r.assert_uncertain(&record, &format!("X\n\n{}", noise_lines(0..=last)));
    let anchor = tp + 45 * MS * (last as u64 + 1);
    r.assert_meta("deadline", "middle", MIDDLE_DEADLINE, Q_115200, anchor, deadline);
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i363_deadline_newline_led_log_no_rescue() {
    newline_led_log_row(true);
}

#[test]
fn i363_deadline_single_newline_led_log_no_rescue() {
    newline_led_log_row(false);
}

/// 候選其實是被切開的命令 echo（`xmldump 2>`＋`/dev/null`），之後命令真的卡住：候選已被推翻，照舊送救援鍵。
/// `noisy` 時 Q 從未滿過、t_c 沒有作廢（期限 400 ms 早於上限），靠「候選所在行已是命令 echo」判定推翻。
#[test]
fn i363_deadline_overturned_candidate_still_rescues() {
    for noisy in [false, true] {
        let h = product_rig(&profile_with_regex(BRCM), READY_PROMPT);
        answer_rescue(&h);
        let timeout = if noisy { 400 * MS } else { 2_000 * MS };
        let mut r = Rig::start(h, Q_115200, "xmldump 2>/dev/null", |request| {
            request.timeout_s = timeout_of(timeout);
        });
        let deadline = r.t0 + timeout;
        assert!(r.publish(r.t0 + MS, b"xmldump 2>"), "echo 切在 `>` 之後，暫時是尾端候選");
        assert!(!r.publish(r.t0 + 3 * MS, b"/dev/null\r\n"), "補完後是命令 echo，不是候選");
        if noisy {
            for k in 0..=7_u64 {
                assert!(!r.publish(r.t0 + 3 * MS + 45 * MS * (k + 1), noise(k as usize).as_bytes()));
            }
        }
        let record = r.times_out_at(deadline);
        assert_rescued(&r, &record, b"xmldump 2>/dev/null\n\x03");
    }
}

/// 輸出行在 `2>` 之後被切開而短暫像 prompt，補完整行後安靜到期限：Q 已滿、當時沒有候選，t_c 作廢（C-2a），
/// 即使該行仍以同一段文字開頭，也照舊送救援鍵。
#[test]
fn i363_deadline_quiet_overturned_output_line_still_rescues() {
    let h = product_rig(&profile_with_regex(BRCM), READY_PROMPT);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let deadline = r.t0 + 2_000 * MS;
    assert!(r.publish(r.t0 + MS, b"printf X\r\nsh -c a 2>"), "輸出行的前半暫時是尾端候選");
    assert!(!r.publish(r.t0 + 3 * MS, b"b.log\r\n"), "補完後不是候選");
    let record = r.times_out_at(deadline);
    assert_rescued(&r, &record, b"printf X\n\x03");
}

/// 走既有 recovery：送出設定的救援鍵，板子回 prompt。
fn assert_rescued(r: &Rig, record: &PyDict, tx: &[u8]) {
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["error_code"], PyValue::Null, "{record:?}");
    assert_eq!(record["partial"], PyValue::Bool(true), "{record:?}");
    assert_eq!(record["recovery_action"], PyValue::from("CTRL_C"), "{record:?}");
    assert_eq!(tx_since(&r.h, r.tx_count), tx, "救援鍵恰送一次");
    assert!(decision_metas(&r.h, &r.id).is_empty(), "沒有候選的期限出口不寫 decision META");
}

/// 守門：期限前從來沒有合格候選，照舊送救援鍵。
#[test]
fn i363_deadline_without_candidate_still_rescues() {
    for regex in [LOOSE_SHELL, "(?m)^root@t:.*# "] {
        let h = product_rig(&profile_with_regex(regex), READY_PROMPT);
        answer_rescue(&h);
        let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
        let deadline = r.t0 + 2_000 * MS;
        assert!(!r.publish(r.t0 + MS, b"printf X\r\nX\r\n"));
        noise_then_half_line(&mut r, deadline);
        let record = r.times_out_at(deadline);
        assert_rescued(&r, &record, b"printf X\n\x03");
    }
}

/// 守門：`=>` 結尾的行被否決、不起算 t_c，期限到時照原本的路徑：
/// 視窗停在完整行時以否決結算（不救援），停在半行時走 recovery。
#[test]
fn i363_arrow_veto_then_deadline_keeps_existing_exit() {
    const ARROW: &[u8] = b"get X\r\nX.Timeout => 0\r\nX.DNSServer => ";
    let profile = profile_with_regex(r"(?m)[>#]\s*$");
    for half_line in [false, true] {
        let h = product_rig(&profile, READY_PROMPT);
        answer_rescue(&h);
        let mut r = Rig::start(h, Q_115200, "get X", |_| {});
        let deadline = r.t0 + 2_000 * MS;
        assert!(!r.publish(deadline - 300 * MS, ARROW), "`=>` 尾行不是候選");
        if half_line {
            noise_then_half_line(&mut r, deadline);
            let record = r.times_out_at(deadline);
            assert_rescued(&r, &record, b"get X\n\x03");
        } else {
            for k in 0..=5_u64 {
                assert!(!r.publish(deadline - 255 * MS + 45 * MS * k, noise(k as usize).as_bytes()));
            }
            let record = r.times_out_at(deadline);
            r.assert_uncertain(
                &record,
                &format!("X.Timeout => 0\nX.DNSServer => {}", noise_lines(0..=5)),
            );
            assert!(decision_metas(&r.h, &r.id).is_empty(), "否決的期限出口不寫 decision META");
            r.assert_tx_only(b"get X\n");
        }
    }
}

/// 候選與半行 log 都在等待者來得及檢查之前發布、期限已到：期限結算仍認得這個候選。
/// 這一列的 prompt 所在行自己就是半行（`root@t:/# KDBG:ti`），靠「該行仍以同一個候選字面開頭」成立。
#[test]
fn i363_extra_deadline_probe_covers_unseen_batches() {
    let h = product_rig(&profile_with_regex(LOOSE_SHELL), READY_PROMPT);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let deadline = r.t0 + 2_000 * MS;
    assert!(!r.publish(deadline - 30 * MS, b"printf X\r\nX\r\n"));
    // 等待者仍停在 echo 批；以下兩批它都還沒看過。
    for (at, bytes) in [(deadline - 20 * MS, &b"root@t:/# "[..]), (deadline - 10 * MS, b"KDBG:ti")] {
        advance_to(&r.h, at);
        r.h.inject_rx_reader_processed(bytes);
    }
    let record = r.times_out_at(deadline);
    r.assert_uncertain(&record, "X\nKDBG:ti");
    r.assert_meta("deadline", "tail", &["quiet_not_reached"], Q_115200, deadline - 10 * MS, deadline);
    r.assert_tx_only(b"printf X\n");
}

/// 靜默 cutoff（`min(timeout_s, 30 s)`，早於絕對期限）與期限採同一分流：已有 t_c 就不送救援鍵。
#[test]
fn i363_extra_silence_cutoff_after_candidate_no_rescue() {
    let h = product_rig(&profile_with_regex(LOOSE_SHELL), READY_PROMPT);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |request| {
        request.timeout_s = 0.2;
        request.expected_duration_s = Some(2.0);
    });
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    assert!(!r.publish(tp + 45 * MS, b"KDBG:ti"));
    // 之後完全沒有 RX：第一個 200 ms 內有新 RX 而重入續等，第二個 200 ms 全程靜默而結束。
    let (entered_tx, entered) = bounded(1);
    r.h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        let _ = entered_tx.send(());
    })));
    advance_to(&r.h, r.t0 + 200 * MS);
    r.release();
    entered.recv_timeout(SAFETY).expect("第一個 silence chunk 到期後重入等待");
    r.resume = unbounded().0;
    r.assert_running("第二個 silence chunk 期間");
    advance_to(&r.h, r.t0 + 400 * MS);
    let record = r.h.wait_done(&r.id);
    r.assert_uncertain(&record, "X\nKDBG:ti");
    r.assert_tx_only(b"printf X\n");
}

/// t_c 的候選已被 RX 視窗裁掉，視窗內也沒有其他候選：無法確認候選還在，照舊走 recovery。
#[test]
fn i363_extra_trimmed_candidate_deadline_rescues() {
    let h = product_rig(&profile_with_regex(LOOSE_SHELL), READY_PROMPT);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let deadline = r.t0 + 2_000 * MS;
    assert!(!r.publish(r.t0 + MS, b"printf X\r\nX\r\n"));
    assert!(r.publish(deadline - 100 * MS, b"root@t:/# "));
    // 超過 131072 字元的 log，結尾停在半行。
    let flood = format!("{}KDBG:ti", "KDBG:flood:0123456789012345678901234567890123456789\r\n".repeat(2_600));
    advance_to(&r.h, deadline - 50 * MS);
    r.h.inject_rx_reader_processed(flood.as_bytes());
    r.release();
    assert!(!r.wait_batch(b"KDBG:ti"));
    assert!(!r.h.rx.snapshot_from(0).text.contains(READY_PROMPT), "候選必須已被視窗裁掉");
    let record = r.times_out_at(deadline);
    assert_rescued(&r, &record, b"printf X\n\x03");
}

/// 記下 t_c 之後連線世代改變：t_c 失效，期限照原本的路徑（recovery）。
#[test]
fn i363_extra_epoch_change_invalidates_tc_at_deadline() {
    let h = product_rig(&profile_with_regex(LOOSE_SHELL), READY_PROMPT);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let deadline = r.t0 + 2_000 * MS;
    assert!(!r.publish(r.t0 + MS, b"printf X\r\nX\r\n"));
    assert!(r.publish(deadline - 300 * MS, b"root@t:/# "));
    noise_then_half_line(&mut r, deadline);
    let epoch = r.h.rx.watermark().0;
    r.h.rx.set_watermark_epoch_only_for_test(epoch + 1);
    let record = r.times_out_at(deadline);
    assert_rescued(&r, &record, b"printf X\n\x03");
}

// ---------------------------------------------------------------------------
// 積壓：t_c 與等待者被排程的早晚無關
// ---------------------------------------------------------------------------

/// 等待者停在 echo 批（t0＋1 ms）時，先發布 `before` 批 `y`，prompt 在 t0＋2 ms 發布，其後 3～6 ms 之間再發布
/// `extra` 批 `x`（停在半行）才放行；7 ms 補換行，之後每 45 ms 一行完整 log。期限 504 ms 介於正確的上限（2＋500 ms）與
/// 「從補換行那批起算」的錯誤上限（7＋500 ms）之間，所以只有 t_c＝2 ms 才會完成。
fn backlog_row(before: usize, extra: usize) {
    let mut r = Rig::start(product_rig(SHELL_PROFILE, READY_PROMPT), Q_115200, "printf X", |request| {
        request.timeout_s = timeout_of(504 * MS);
    });
    let t0 = r.t0;
    assert!(!r.publish(t0 + MS, b"printf X\r\n"), "只有 echo，沒有候選");
    let tc = t0 + 2 * MS;
    for k in 1..=before as u64 {
        advance_to(&r.h, t0 + MS + MS * k / (before as u64 + 1));
        r.h.inject_rx_reader_processed(b"y");
    }
    advance_to(&r.h, tc);
    r.h.inject_rx_reader_processed(b"X\r\nroot@t:/# ");
    for k in 1..=extra as u64 {
        advance_to(&r.h, tc + 4 * MS * k / extra as u64);
        r.h.inject_rx_reader_processed(b"x");
    }
    r.release();
    assert!(!r.wait_batch(b"x"), "最新快照停在半行，本身沒有合格候選");
    assert!(r.publish(t0 + 7 * MS, b"\r\n"));
    assert_eq!(r.noise_until(0, t0 + 53 * MS, 45 * MS, tc + CAP), 10);
    let record = r.commits_at(tc + CAP);
    r.assert_done(&record, &format!("{}X\n{}\n{}", "y".repeat(before), "x".repeat(extra), noise_lines(0..=9)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, t0 + 458 * MS, tc + CAP);
    r.assert_tx_only(b"printf X\n");
}

/// 對照：連 prompt 共四批積壓。
#[test]
fn i363_backlog_four_batches_keeps_first_tc() {
    backlog_row(0, 3);
}

/// 連 prompt 共五批積壓：不得因批數而漏記第一個 t_c。
#[test]
fn i363_backlog_five_batches_keeps_first_tc() {
    backlog_row(0, 4);
}

/// 大量積壓（連 prompt 共 201 批）。
#[test]
fn i363_backlog_two_hundred_batches_keeps_first_tc() {
    backlog_row(0, 200);
}

/// 積壓超過一輪檢查的批數上限：沒處理完的批次與游標保留，接著做完才會睡眠。
#[test]
fn i363_backlog_beyond_one_round_keeps_first_tc() {
    backlog_row(1_500, 4);
}

// ---------------------------------------------------------------------------
// 規則 C-2a：Q 已滿過、當時沒有候選且停在完整行時，t_c 作廢，之後的候選重新起算
// ---------------------------------------------------------------------------

/// 命令 echo 被切開而短暫命中 regex（t_c）；補完後安靜超過 Q；`t0＋1000 ms` 起才有輸出，真 prompt 5 ms 後到。
/// `late` 時等待者從頭停住，三批積壓後才放行：結果必須相同。
fn overturned_then_output_row(regex: &str, echo: [&str; 2], output: &str, rest: &str, late: bool) {
    let command = format!("{}{}", echo[0], echo[1].trim_end());
    let mut r = Rig::start(product_rig(&profile_with_regex(regex), READY_PROMPT), Q_115200, &command, |_| {});
    let t0 = r.t0;
    if late {
        assert!(!r.wait_batch(b""), "停在任何回應之前");
        for (at, bytes) in [(t0 + MS, echo[0]), (t0 + 3 * MS, echo[1])] {
            advance_to(&r.h, at);
            r.h.inject_rx_reader_processed(bytes.as_bytes());
        }
    } else {
        assert!(r.publish(t0 + MS, echo[0].as_bytes()), "echo 的前半暫時是尾端候選");
        assert!(!r.publish(t0 + 3 * MS, echo[1].as_bytes()), "補完後不是候選");
        let settled = t0 + 3 * MS + Q_115200;
        advance_to(&r.h, settled);
        r.release();
        r.wait_event(LineQuietEvent::NoCandidate { at_ns: settled });
    }
    // 已超過「短暫候選＋C」：若 t_c 沒有作廢，這一批當下就會被採用，後續輸出遺失。
    assert!(r.publish(t0 + 1_000 * MS, output.as_bytes()), "輸出含 prompt 樣式行");
    let rest_at = t0 + 1_005 * MS;
    assert!(r.publish(rest_at, format!("{rest}root@t:/# ").as_bytes()));
    let record = r.commits_at(rest_at + Q_115200);
    r.assert_done(&record, format!("{output}{rest}").replace("\r\n", "\n").trim_end_matches('\n'), false);
    r.assert_meta("completed", "tail", &[], Q_115200, rest_at, rest_at + Q_115200);
    r.assert_tx_only(format!("{command}\n").as_bytes());
}

#[test]
fn i363_overturned_candidate_restarts_after_quiet_brcm() {
    for late in [false, true] {
        overturned_then_output_row(BRCM, ["xmldump 2>", "/dev/null\r\n"], "<a>\r\n<b>\r\n", "</a>\r\n", late);
    }
}

#[test]
fn i363_overturned_candidate_restarts_after_quiet_op3() {
    for late in [false, true] {
        overturned_then_output_row(LOOSE_SHELL, ["grep '# ", "' cfg\r\n"], "# a\r\n# b\r\n", "# c\r\n", late);
    }
}

/// Q 滿時停在半行：不作廢。該行在 t_c＋C 之後才補完，當下即以飢餓上限採用（A13 的安靜版）。
#[test]
fn i363_quiet_settled_midline_keeps_tc() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let half_at = tp + 45 * MS;
    assert!(!r.publish(half_at, b"KDBG:ti"));
    advance_to(&r.h, half_at + Q_115200);
    r.release();
    r.wait_event(LineQuietEvent::NoCandidate { at_ns: half_at + Q_115200 });
    let done_at = tp + 600 * MS;
    advance_to(&r.h, done_at);
    r.h.inject_rx_reader_processed(b"ck:0\r\n");
    r.wait_event(LineQuietEvent::Committed { at_ns: done_at });
    let record = r.h.wait_done(&r.id);
    r.assert_done(&record, "X\nKDBG:tick:0", true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, done_at, done_at);
    r.assert_tx_only(b"printf X\n");
}

// ---------------------------------------------------------------------------
// 期限結算的補檢查有固定工作量上限
// ---------------------------------------------------------------------------

/// 期限結算前補檢查積壓的工作量上限（產品常數的對照值），外加最後一批的零頭。
const DEADLINE_WORK_LIMIT: u64 = 4_000_000;

/// 插樁抽樣仍超過三次第 64／65 批的固定工作量邊界（兩次靜默 cutoff 加絕對期限）；
/// 長行、工作上限及邊界兩側的案例不縮小。
fn deadline_backlog_rounds() -> usize {
    if std::env::var("SW_COVERAGE_INSTRUMENTED").as_deref() == Ok("1") { 256 } else { 600 }
}

/// 含 lookahead、無法逐字元延續比對的 prompt_regex。
const LOOKAHEAD_SHELL: &str = r"(?m)^root@t:.*# (?!x)";

/// 等待者停在期限前 40 ms 的命令 echo 批，之後才積壓 `batches`；回傳操作台與期限。
fn backlog_before_deadline(regex: &str, batches: &[&str]) -> (Rig, u64) {
    let h = product_rig(&profile_with_regex(regex), READY_PROMPT);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let deadline = r.t0 + 2_000 * MS;
    assert!(!r.publish(deadline - 40 * MS, b"printf X\r\n"));
    for batch in batches {
        r.h.inject_rx_reader_processed(batch.as_bytes());
    }
    (r, deadline)
}

/// 自訂 prompt_regex 含 lookahead，又積壓一條不換行、每批都停在 prompt 符號的長行：補檢查用完固定工作量就停，
/// 不會拖住期限；沒做完一律以 U 結算、不救援（C-1b），也不會判成 done。
/// `prompt_first`：長行之前的完整行有 prompt；否則沒有候選。
fn bounded_deadline_row(prompt_first: bool) {
    let head = if prompt_first { "X\r\nroot@t:/# KDBG:tick:0\r\n" } else { "X\r\n" };
    let long = format!("{head}{}", "ab#".repeat(20_000));
    let rounds = deadline_backlog_rounds();
    let mut batches = vec!["ab#"; rounds + 1];
    batches[0] = &long;
    let (mut r, deadline) = backlog_before_deadline(LOOKAHEAD_SHELL, &batches);
    let record = r.times_out_at(deadline);
    let work = r.h.rx.line_quiet_deadline_work_for_test();
    assert!(work <= DEADLINE_WORK_LIMIT + 200_000, "補檢查必須在固定工作量內結束：{work}");
    // 沒有候選證據，stdout 完整保留，不去掉 prompt。
    assert!(decision_metas(&r.h, &r.id).is_empty(), "沒有候選證據，不寫 decision META");
    let head = if prompt_first { "X\nroot@t:/# KDBG:tick:0\n" } else { "X\n" };
    assert!(work >= DEADLINE_WORK_LIMIT, "抽樣仍必須耗盡工作量：{work}");
    r.assert_uncertain(&record, &format!("{head}{}", "ab#".repeat(20_000 + rounds)));
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i363_deadline_backlog_work_is_bounded_with_prompt() {
    bounded_deadline_row(true);
}

#[test]
fn i363_deadline_backlog_work_is_bounded_without_prompt() {
    bounded_deadline_row(false);
}

/// 審查反例：候選 `sh -c a 2>` 出現在補檢查沒做到的批次，之後同一行又接上 `b.log`。
/// `flood`：候選之前有沒有積壓 600 批 `###`；沒有的對照組補得完，走 C-1a。兩者都以 U 結算、不救援、不沖佇列。
fn late_candidate_row(flood: usize) {
    let hashes = "#".repeat(60_000);
    let mut batches = vec!["###"; flood + 1];
    batches[0] = &hashes;
    batches.extend(["\r\nsh -c a 2>", "b.log"]);
    let regex = format!("{BRCM}(?!x)");
    let h = product_rig(&profile_with_regex(&regex), READY_PROMPT);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |_| {});
    let queued = queue_other_agent(&r);
    // 前一筆結算後，排隊中的命令會立刻送出；讓它的寫入先停在交給裝置之前，下方「結算後 TX 只有命令本身」
    // 的檢查才不必和它競速。
    r.h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let deadline = r.t0 + 2_000 * MS;
    assert!(!r.publish(deadline - 40 * MS, b"printf X\r\n"));
    for batch in &batches {
        r.h.inject_rx_reader_processed(batch.as_bytes());
    }
    // T7：前一筆結算後 actor 立刻派發排隊中的命令，「結算當下的 TX 只有前一筆」只能在兩者之間觀察；
    // 扣住下一次寫入，讓檢查固定發生在派發之後、寫出之前（送的若是救援鍵，同樣會停在這裡而讓後面的斷言失敗）。
    r.h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let record = r.times_out_at(deadline);
    let work = r.h.rx.line_quiet_deadline_work_for_test();
    assert_eq!(work >= DEADLINE_WORK_LIMIT, flood > 0, "只有加上積壓的一列會用完工作量：{work}");
    // 補得完時照 C-1a 去掉候選字面；沒做完時沒有候選證據，stdout 完整保留。
    let last_line = if flood > 0 { "sh -c a 2>b.log" } else { "b.log" };
    r.assert_uncertain(&record, &format!("{}\n{last_line}", "#".repeat(60_000 + 3 * flood)));
    assert!(r.h.dev.wait_paused(SAFETY), "排隊中的命令在前一筆結算後派發");
    r.assert_tx_only(b"printf X\n");
    r.h.dev.release_pause();
    queued_command_completes(&mut r, queued, READY_PROMPT);
}

#[test]
fn i363_deadline_unfinished_scan_late_candidate_no_rescue() {
    late_candidate_row(deadline_backlog_rounds());
}

/// 對照：補檢查做得完，結果不變。
#[test]
fn i363_deadline_finished_scan_late_candidate_no_rescue() {
    late_candidate_row(0);
}

/// 60,000 字元的長行之後，每批都要重看整行：第 64 批開始前還沒到上限，做完第 64 批就用完。
const LAST_FINISHED_BATCHES: usize = 64;

/// 沒有候選的長行，補檢查剛好在上限內做完：照舊救援；再多一批就做不完，以 U 結算。
#[test]
fn i363_deadline_scan_finished_just_within_limit_still_rescues() {
    let long = format!("X\r\n{}", "ab#".repeat(20_000));
    for (extra, finished) in [(LAST_FINISHED_BATCHES, true), (LAST_FINISHED_BATCHES + 1, false)] {
        let mut batches = vec!["ab#"; extra + 1];
        batches[0] = &long;
        let (mut r, deadline) = backlog_before_deadline(LOOKAHEAD_SHELL, &batches);
        let record = r.times_out_at(deadline);
        let work = r.h.rx.line_quiet_deadline_work_for_test();
        assert!(work >= DEADLINE_WORK_LIMIT, "這兩列要剛好落在上限兩側：extra={extra} work={work}");
        if finished {
            assert_rescued(&r, &record, b"printf X\n\x03");
        } else {
            r.assert_uncertain(&record, &format!("X\n{}", "ab#".repeat(20_000 + extra)));
            r.assert_tx_only(b"printf X\n");
        }
    }
}

/// 補檢查沒做完，但連線世代已改變：C-1b 不適用，照原本的路徑（recovery）。
#[test]
fn i363_deadline_unfinished_scan_after_epoch_change_still_rescues() {
    let long = format!("X\r\n{}", "ab#".repeat(20_000));
    let mut batches = vec!["ab#"; deadline_backlog_rounds() + 1];
    batches[0] = &long;
    let (mut r, deadline) = backlog_before_deadline(LOOKAHEAD_SHELL, &batches);
    let epoch = r.h.rx.watermark().0;
    r.h.rx.set_watermark_epoch_only_for_test(epoch + 1);
    let record = r.times_out_at(deadline);
    assert_rescued(&r, &record, b"printf X\n\x03");
}

/// 靜默 cutoff 到期時補檢查沒做完：不在 cutoff 結案，續等到絕對期限才以 U 結算。
#[test]
fn i363_silence_cutoff_with_unfinished_scan_waits_for_deadline() {
    let h = product_rig(&profile_with_regex(LOOKAHEAD_SHELL), READY_PROMPT);
    answer_rescue(&h);
    let mut r = Rig::start(h, Q_115200, "printf X", |request| {
        request.timeout_s = 0.7;
        request.expected_duration_s = Some(2.0);
    });
    let t0 = r.t0;
    assert!(!r.publish(t0 + MS, b"printf X\r\n"));
    let long = format!("X\r\n{}", "ab#".repeat(20_000));
    r.h.inject_rx_reader_processed(long.as_bytes());
    let rounds = deadline_backlog_rounds();
    for _ in 0..rounds {
        r.h.inject_rx_reader_processed(b"ab#");
    }
    // 每段等待開始時都停住，讓下一個到期時刻先到，等待者在一般輪次裡來不及把積壓檢查完。
    let (entered_tx, entered) = unbounded();
    let (go, go_rx) = unbounded::<()>();
    let hold: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if entered_tx.send(()).is_ok() {
            // 測試決定性（二）T3：刻意停住的等待者宣告為 stall，不計入靜止判定。
            sw_pal::fakes::settle::stall_until_ready("i363 靜默 cutoff 停點", &go_rx);
            let _ = go_rx.recv();
        }
    });
    r.h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::clone(&hold)));
    advance_to(&r.h, t0 + 700 * MS);
    r.release();
    r.resume = unbounded().0;
    let t_enter1 = Instant::now();
    entered.recv_timeout(SAFETY).unwrap_or_else(|e| {
        panic!(
            "第一段期間有新 RX，續等：{e}；{}",
            r.timeout_diag("silence_cutoff_round1", t_enter1.elapsed())
        )
    });
    // 鉤子執行期間不能重設自己，改在第二段到期時掛上第三段的停點。
    let rx = Arc::clone(&r.h.rx);
    r.h.rx.set_snapshot_wait_before_deadline_snapshot_hook_for_test(Some(Arc::new(move || {
        rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::clone(&hold)));
    })));
    advance_to(&r.h, t0 + 1_400 * MS);
    go.send(()).expect("放行第二段等待");
    let t_enter2 = Instant::now();
    entered.recv_timeout(SAFETY).unwrap_or_else(|e| {
        panic!(
            "第二段全程靜默而到期，但補檢查沒做完：不結案，續等：{e}；{}",
            r.timeout_diag("silence_cutoff_round2", t_enter2.elapsed())
        )
    });
    r.assert_running("靜默 cutoff 之後");
    advance_to(&r.h, t0 + 2_000 * MS);
    go.send(()).expect("放行第三段等待");
    r.wait_event(LineQuietEvent::DeadlineClassified { at_ns: t0 + 2_000 * MS });
    let record = r.h.wait_done(&r.id);
    r.assert_uncertain(&record, &format!("X\n{}", "ab#".repeat(20_000 + rounds)));
    r.assert_tx_only(b"printf X\n");
}

// ---------------------------------------------------------------------------
// H 組：輸出不停、每批都停在半行（issue 474，BC-54）
//
// 視窗幾乎不會剛好停在換行，既有判定只好等到期限。改為：shell 收到本命令（同一行先有 prompt、後面接著完整回顯）之後，
// 行首是已學到的完整 prompt 字面的那一行換行時起算 C，之後第一個帶換行的批次就以「截到該換行」的內容採用，不看其後的半行，
// 也不受判定期間新到的 RX 影響。期間 RX 靜置滿 Q 就重新起算，所以停在未換行的詢問時不會採用。
//
// | 列 | RX | 預期 |
// |---|---|---|
// | H01 | prompt 與 log 同批，之後每批都是「半行尾＋換行＋半行頭」 | 換行起算 C 後採用，partial |
// | H02 | 同 H01，prompt 自成一批 | 同上 |
// | H03 | 每次判定期間都有新 RX（已發布，或已讀到還沒發布）；批次停在半行（H01）或剛好停在換行 | 照樣採用 |
// | H04 | prompt 行之後停在未換行的詢問：靜默，或只有不換行的進度點 | 不採用；期限照舊送救援鍵 |
// | H05 | log 不停，中途停在半行超過 Q，之後又有 log | 重新起算 C |
// | H06 | 字面不在行首 | 不採用 |
// | H07 | 沒有字面、只有寬鬆 regex 命中 | 不採用 |
// | H08 | 字面後面是本命令的回顯（重畫，含折行） | 不採用 |
// | H09 | 命令期間有 human 輸入 | 不採用 |
// | H11 | prompt 自成一批，之後每批都是「換行＋半行」 | 同 H01 |
// | H10 | 輸出內容行首就有完整 prompt、之後輸出超過 C | 提早完成（已知限制） |
// | H12 | 上一筆命令晚到的 prompt：在本命令回顯之前，或本命令的回顯被 log 打斷 | 不採用 |
// | H13 | prompt 後第一行剛好是命令的開頭（`yes &` 之後的 `y`） | 看得出不是回顯後起算，同 H01 |
// | H14 | 送出時主控台不在 prompt，回顯之後才出現 prompt（重畫被打斷，或沒有重畫） | 不採用 |
// | H15 | 同 H14，但 shell 完整重畫了命令，之後才出現 prompt | 同 H01 |
// | H16 | 等待者晚了超過 Q 才處理 | 結果與準時處理相同 |
// | H17 | 同 H14，之後 shell 才完整重畫並出現 prompt | C 從後來那個 prompt 起算 |
// | H18 | 同 H14，但重畫的是另一筆開頭相同的命令 | 不採用 |
// | H19 | prompt 出現時有 human 輸入在途，之後取消 | 取消後重新起算，同 H01 |
// | H20 | prompt 行有好幾行 | 移除最新的一個，其餘留在 stdout |
// | H21 | 滿 C 的內容已記下、採用前連線世代改變 | 放掉那份內容，不採用也不空轉 |
// ---------------------------------------------------------------------------

/// 第 k 批：補完第 k 行，再停在第 k＋1 行中間。
fn split_noise(k: usize) -> String {
    format!("ck:{k}\r\nKDBG:ti")
}

const H_STEP: u64 = 45 * MS;

/// 自 `first_at` 起每 45 ms 一批 [`split_noise`]，直到（不含）`until`；回傳下一批編號與時刻。
fn split_noise_until(r: &mut Rig, mut k: usize, first_at: u64, until: u64) -> (usize, u64) {
    let mut at = first_at;
    while at < until {
        assert!(!r.publish(at, split_noise(k).as_bytes()), "停在半行的快照沒有合格候選");
        k += 1;
        at += H_STEP;
    }
    (k, at)
}

/// 在 `at` 發布帶換行、停在半行的一批，命令以截到該換行的內容採用。
fn adopts_split_batch(r: &mut Rig, at: u64, k: usize) -> PyDict {
    advance_to(&r.h, at);
    r.h.inject_rx_reader_processed(split_noise(k).as_bytes());
    r.release();
    r.wait_event(LineQuietEvent::Committed { at_ns: at });
    r.h.wait_done(&r.id)
}

/// 不採用的列：每批停在半行直到期限，照原來的規則送救援鍵。
fn split_noise_until_rescued(r: &mut Rig, first_at: u64, command: &[u8]) {
    let deadline = r.t0 + 2_000 * MS;
    split_noise_until(r, 0, first_at, deadline);
    answer_rescue(&r.h);
    let record = r.times_out_at(deadline);
    assert_rescued(r, &record, &[command, b"\n\x03"].concat());
}

#[test]
fn i474_h01_glued_prompt_with_split_batches_completes_after_cap() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nX\r\nroot@t:/# KDBG:ti"));
    let tc = tp + H_STEP;
    let (k, at) = split_noise_until(&mut r, 0, tc, tc + CAP);
    let record = adopts_split_batch(&mut r, at, k);
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=k)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, at, at);
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i474_h02_prompt_in_its_own_batch_with_split_batches_completes_after_cap() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    assert!(!r.publish(tp + 10 * MS, b"KDBG:ti"));
    // prompt 自成一批時既有的 t_c 是 tp；它的上限到了，但視窗停在半行，還不能採用。
    let (k, at) = split_noise_until(&mut r, 0, tp + H_STEP, tp + CAP);
    assert_eq!((k, at), (11, tp + 540 * MS));
    not_adopted_at(&mut r, at, &split_noise(k));
    let record = adopts_split_batch(&mut r, at + H_STEP, k + 1);
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=k + 1)), true);
    r.assert_tx_only(b"printf X\n");
}

/// 既有上限已到、判定過一次但沒有可採用的內容。
fn not_adopted_at(r: &mut Rig, at: u64, bytes: &str) {
    advance_to(&r.h, at);
    r.h.inject_rx_reader_processed(bytes.as_bytes());
    r.release();
    r.wait_event(LineQuietEvent::NoCandidate { at_ns: at });
    r.assert_running("prompt 行換行後未滿 C");
}

#[test]
fn i474_h11_newline_led_half_lines_complete_after_cap() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(r.publish(tp, RESPONSE));
    let batch = |k: usize| format!("\r\nKDBG:tick:{k}");
    for k in 0..=10 {
        assert!(!r.publish(tp + H_STEP * (k as u64 + 1), batch(k).as_bytes()), "停在半行（k={k}）");
    }
    not_adopted_at(&mut r, tp + 12 * H_STEP, &batch(11));
    let at = tp + 13 * H_STEP;
    advance_to(&r.h, at);
    r.h.inject_rx_reader_processed(batch(12).as_bytes());
    r.wait_event(LineQuietEvent::Committed { at_ns: at });
    let record = r.h.wait_done(&r.id);
    r.assert_done(&record, &format!("X\n\n{}", noise_lines(0..=11)), true);
    r.assert_tx_only(b"printf X\n");
}

/// 每次判定算出結果、重驗之前都再過 1 ms、再到一批 `bytes`，視窗與水位因此每次都不同。
fn push_rx_during_every_decision(r: &Rig, raced: &Arc<std::sync::atomic::AtomicUsize>, bytes: &'static [u8]) {
    let (dev, rx, again) = (r.h.dev.clone(), Arc::clone(&r.h.rx), Arc::clone(raced));
    let clock = Arc::clone(&r.h.clock);
    let hook = move |_: bool, _: &RxSnapshot| {
        let (total, end) = (rx.total_bytes(), rx.snapshot_len());
        // 時鐘在判定點往前走 1 ms：產品執行緒正停在這個 hook，沒有別的期限會先到。
        clock.advance_now(Duration::from_nanos(MS));
        dev.push_rx(bytes);
        // 等到發布，不能只等位元組到達：兩者各讓活動世代前進一次，只等到達時，採用與事後讀到的世代可能差一。
        let added = bytes.len() as u64;
        assert!(rx.wait_for_reader_snapshot_for_test(total + added, end + added, SAFETY), "判定期間的 RX 未發布");
        again.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    };
    on_every_decision(&r.h.rx, Arc::new(hook));
}

/// 判定 hook 用過一次就卸下；每次都重新安裝。
fn on_every_decision(rx: &Arc<RxShared>, hook: Arc<dyn Fn(bool, &RxSnapshot) + Send + Sync>) {
    let (weak, next) = (Arc::downgrade(rx), Arc::clone(&hook));
    rx.set_snapshot_wait_decision_hook_for_test(Some(Arc::new(move |matched, snapshot| {
        hook(matched, snapshot);
        if let Some(rx) = weak.upgrade() {
            on_every_decision(&rx, Arc::clone(&next));
        }
    })));
}

#[test]
fn i474_h03_rx_arriving_during_every_decision_does_not_block_adoption() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nX\r\nroot@t:/# KDBG:ti"));
    let tc = tp + H_STEP;
    let (k, at) = split_noise_until(&mut r, 0, tc, tc + CAP);
    let raced = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    push_rx_during_every_decision(&r, &raced, b"XX");
    advance_to(&r.h, at);
    r.h.inject_rx_reader_processed(split_noise(k).as_bytes());
    r.release();
    let at = at + MS;
    r.wait_event(LineQuietEvent::Committed { at_ns: at });
    let record = r.h.wait_done(&r.id);
    r.h.rx.set_snapshot_wait_decision_hook_for_test(None);
    assert_eq!(raced.load(std::sync::atomic::Ordering::SeqCst), 1, "第一次判定就採用");
    assert_eq!(
        decision_metas(&r.h, &r.id)[0].get("rx_activity_generation"),
        Some(&PyValue::from(r.h.rx.line_activity_generation_for_test() as i64)),
        "靜置觀測取採用當下的活動"
    );
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=k)), true);
    r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, at, at);
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i474_h03_rx_arriving_during_every_decision_does_not_block_whole_line_batches() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    r.publish(tp, format!("printf X\r\nX\r\nroot@t:/# {}", noise(0)).as_bytes());
    let k = r.noise_until(1, tp + H_STEP, H_STEP, tp + CAP);
    let at = tp + H_STEP * k as u64;
    let raced = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    push_rx_during_every_decision(&r, &raced, b"KDBG:raced\r\n");
    advance_to(&r.h, at);
    r.h.inject_rx_reader_processed(noise(k).as_bytes());
    r.release();
    r.wait_event(LineQuietEvent::Committed { at_ns: at + MS });
    let record = r.h.wait_done(&r.id);
    r.h.rx.set_snapshot_wait_decision_hook_for_test(None);
    assert_eq!(raced.load(std::sync::atomic::Ordering::SeqCst), 1, "第一次判定就採用");
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=k)), true);
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i474_h03_raw_rx_awaiting_publication_does_not_block_adoption() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nX\r\nroot@t:/# KDBG:ti"));
    let tc = tp + H_STEP;
    let (k, at) = split_noise_until(&mut r, 0, tc, tc + CAP);
    // 判定算出結果之後，下一批已讀到、停在發布之前（停住用的 hook 只作用一次，所以在判定點才安裝）。
    let (go_tx, go) = bounded::<()>(1);
    let (dev, rx) = (r.h.dev.clone(), Arc::clone(&r.h.rx));
    r.h.rx.set_snapshot_wait_decision_hook_for_test(Some(Arc::new(move |_, _: &RxSnapshot| {
        let go = go.clone();
        rx.set_before_watermark_hook_for_test(Some(Arc::new(move |_| {
            // T3：刻意扣住 RX 執行緒；放行之前不計入靜止。
            let _ = sw_pal::fakes::settle::stall_recv("i474 停在發布之前", &go);
        })));
        dev.push_rx(b"XX");
        let hard = Instant::now() + SAFETY;
        while rx.raw_publication_pending_for_test() == 0 {
            assert!(Instant::now() < hard, "RX 未讀到");
            std::thread::sleep(Duration::from_millis(1));
        }
    })));
    let record = adopts_split_batch(&mut r, at, k);
    assert_eq!(r.h.rx.raw_publication_pending_for_test(), 1, "採用時仍有一批未發布");
    go_tx.send(()).expect("放行發布");
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=k)), true);
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i474_h04_unfinished_question_after_prompt_like_line_is_still_rescued() {
    let mut r = start_cat();
    answer_rescue(&r.h);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"cat log.txt\r\nroot@t:/# transcript\r\nContinue [y/N]? "));
    let record = r.times_out_at(r.t0 + 2_000 * MS);
    assert_rescued(&r, &record, b"cat log.txt\n\x03");
}

#[test]
fn i474_h04_progress_dots_without_newline_never_complete() {
    let mut r = start_cat();
    answer_rescue(&r.h);
    let tp = r.t0 + MS;
    let deadline = r.t0 + 2_000 * MS;
    assert!(!r.publish(tp, b"cat log.txt\r\nroot@t:/# transcript\r\nworking "));
    let mut at = tp + H_STEP;
    while at < deadline {
        assert!(!r.publish(at, b"."), "字面行滿 C 之後沒有新的換行");
        at += H_STEP;
    }
    let record = r.times_out_at(deadline);
    assert_rescued(&r, &record, b"cat log.txt\n\x03");
}

#[test]
fn i474_h05_quiet_half_line_restarts_the_cap() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nX\r\nroot@t:/# KDBG:ti"));
    let (k, last) = split_noise_until(&mut r, 0, tp + H_STEP, tp + 400 * MS);
    // 停在半行超過 Q：不採用；之後的 log 重新起算。
    let resumed = last - H_STEP + 200 * MS;
    let (k, at) = split_noise_until(&mut r, k, resumed, resumed + CAP);
    let record = adopts_split_batch(&mut r, at, k);
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=k)), true);
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i474_h06_literal_not_at_line_start_never_completes() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nsee root@t:/# ls\r\nKDBG:ti"));
    split_noise_until_rescued(&mut r, tp + H_STEP, b"printf X");
}

#[test]
fn i474_h07_loose_regex_without_literal_never_completes() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
    let h = product_rig(&profile, READY_PROMPT);
    h.rx.clear();
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "clear 後沒有字面");
    let mut r = Rig::start(h, Q_115200, "cat a.sh", |_| {});
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"cat a.sh\r\n# comment\r\nroot@t:/# ls\r\nKDBG:ti"));
    split_noise_until_rescued(&mut r, tp + H_STEP, b"cat a.sh");
}

#[test]
fn i474_h08_redrawn_echo_is_not_a_prompt() {
    for redrawn in ["root@t:/# printf X\r\n", "root@t:/# prin\r\ntf X\r\n", "root@t:/# printf \r\nX\r\n"] {
        let mut r = start_printf(SHELL_PROFILE, Q_115200);
        let tp = r.t0 + MS;
        assert!(!r.publish(tp, format!("printf X\r\n{redrawn}KDBG:ti").as_bytes()));
        split_noise_until_rescued(&mut r, tp + H_STEP, b"printf X");
    }
}

/// 折行的重畫一次只到一行：第一行還看不出是回顯，不起算 C；C 從之後真正的 prompt 起算。
#[test]
fn i474_h08_partly_shown_redraw_does_not_start_the_cap() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nroot@t:/# prin\r\ntf"));
    assert!(!r.publish(tp + H_STEP, b" X\r\nKDBG:ti"));
    let (k, shown) = split_noise_until(&mut r, 0, tp + 2 * H_STEP, tp + CAP - 2 * H_STEP);
    assert!(!r.publish(shown, format!("ck:{k}\r\nX\r\nroot@t:/# KDBG:ti").as_bytes()));
    let tc = shown + H_STEP;
    let (k, at) = split_noise_until(&mut r, k + 1, tc, tc + CAP);
    let record = adopts_split_batch(&mut r, at, k);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i474_h09_human_signal_vetoes_split_batches() {
    for after_prompt in [false, true] {
        let mut r = start_printf(SHELL_PROFILE, Q_115200);
        let (tp, deadline) = (r.t0 + MS, r.t0 + 2_000 * MS);
        let human = |r: &Rig| r.h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*r.h.clock);
        if !after_prompt {
            human(&r);
        }
        assert!(!r.publish(tp, b"printf X\r\nX\r\nroot@t:/# KDBG:ti"));
        let (k, at) = split_noise_until(&mut r, 0, tp + H_STEP, tp + 400 * MS);
        if after_prompt {
            human(&r);
        }
        split_noise_until(&mut r, k, at, deadline);
        let record = r.times_out_at(deadline);
        assert_eq!(record["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{after_prompt}：{record:?}");
        r.assert_tx_only(b"printf X\n");
    }
}

#[test]
fn i474_h10_transcript_output_longer_than_cap_known_limit() {
    let mut r = start_cat();
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"cat log.txt\r\nline1\r\nroot@t:/# ls\r\nKDBG:ti"));
    let (k, at) = split_noise_until(&mut r, 0, tp + H_STEP, tp + CAP);
    let record = adopts_split_batch(&mut r, at, k);
    r.assert_done(&record, &format!("line1\nls\n{}", noise_lines(0..=k)), true);
    r.assert_tx_only(b"cat log.txt\n");
}

#[test]
fn i474_h12_late_prompt_of_previous_command_never_completes() {
    // 回顯完整、在舊 prompt 之後。
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"root@t:/# KDBG:old\r\nprintf X\r\nKDBG:ti"));
    split_noise_until_rescued(&mut r, tp + H_STEP, b"printf X");
    // 回顯被 log 打斷：看不到完整回顯，無法確定那個 prompt 是不是上一筆的。
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"root@t:/# KDBG:old\r\nprinKDBG\r\ntf XKDBG:ti"));
    split_noise_until_rescued(&mut r, tp + H_STEP, b"printf X");
}

#[test]
fn i474_h13_output_equal_to_command_prefix_still_completes() {
    let mut r = Rig::start(product_rig(SHELL_PROFILE, READY_PROMPT), Q_115200, "yes &", |_| {});
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"yes &\r\nroot@t:/# y\r\ny"));
    for k in 1..=12 {
        assert!(!r.publish(tp + H_STEP * k, b"\r\ny\r\ny"), "停在半行（k={k}）");
    }
    let at = tp + H_STEP * 13;
    advance_to(&r.h, at);
    r.h.inject_rx_reader_processed(b"\r\ny\r\ny");
    r.release();
    r.wait_event(LineQuietEvent::Committed { at_ns: at });
    let record = r.h.wait_done(&r.id);
    r.assert_done(&record, &vec!["y"; 27].join("\n"), true);
    r.assert_tx_only(b"yes &\n");
}

/// 上一支程式還沒交回主控台：送出時主控台停在 log 之後的空行，tty 已先回顯過命令。
fn start_printf_away_from_prompt() -> Rig {
    let h = product_rig(SHELL_PROFILE, READY_PROMPT);
    h.inject_rx_reader_processed(b"KDBG:bg\r\n");
    Rig::start(h, Q_115200, "printf X", |_| {})
}

#[test]
fn i474_h14_prompt_after_echo_may_belong_to_previous_command() {
    for late in ["root@t:/# KDBG:ti", "root@t:/# prKDBG\r\nintf XKDBG:ti"] {
        let mut r = start_printf_away_from_prompt();
        let tp = r.t0 + MS;
        assert!(!r.publish(tp, format!("printf X\r\n{late}").as_bytes()));
        split_noise_until_rescued(&mut r, tp + H_STEP, b"printf X");
    }
}

#[test]
fn i474_h15_prompt_after_full_redraw_completes_after_cap() {
    let mut r = start_printf_away_from_prompt();
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nroot@t:/# printf X\r\nX\r\nroot@t:/# KDBG:ti"));
    let tc = tp + H_STEP;
    let (k, at) = split_noise_until(&mut r, 0, tc, tc + CAP);
    let record = adopts_split_batch(&mut r, at, k);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    r.assert_tx_only(b"printf X\n");
}

/// 滿 C 的那一批到了，等待者卻在下一批（45 ms 後，或停過 Q 之後）到達才處理：照樣採用滿 C 那一批的內容。
#[test]
fn i474_h16_late_waiter_adopts_the_same_content() {
    for gap in [H_STEP, 2 * Q_115200] {
        let mut r = start_printf(SHELL_PROFILE, Q_115200);
        let tp = r.t0 + MS;
        assert!(!r.publish(tp, b"printf X\r\nX\r\nroot@t:/# KDBG:ti"));
        let tc = tp + H_STEP;
        let (k, at) = split_noise_until(&mut r, 0, tc, tc + CAP);
        // 等待者停在前一批的判定點；放行之前又到了兩批。
        advance_to(&r.h, at);
        r.h.inject_rx_reader_processed(split_noise(k).as_bytes());
        let late = at + gap;
        advance_to(&r.h, late);
        r.h.inject_rx_reader_processed(split_noise(k + 1).as_bytes());
        r.release();
        r.wait_event(LineQuietEvent::Committed { at_ns: late });
        let record = r.h.wait_done(&r.id);
        r.assert_done(&record, &format!("X\n{}", noise_lines(0..=k)), true);
        r.assert_meta("completed", "middle", MIDDLE_STARVED, Q_115200, late, late);
        r.assert_tx_only(b"printf X\n");
    }
}

/// 舊 prompt 不起算 C；shell 重畫之後的 prompt 才起算。
#[test]
fn i474_h17_late_prompt_does_not_start_the_cap() {
    let mut r = start_printf_away_from_prompt();
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nroot@t:/# KDBG:ti"));
    let (k, shown) = split_noise_until(&mut r, 0, tp + H_STEP, tp + CAP - 2 * H_STEP);
    let redrawn = format!("ck:{k}\r\nroot@t:/# printf X\r\nX\r\nroot@t:/# KDBG:ti");
    assert!(!r.publish(shown, redrawn.as_bytes()));
    let tc = shown + H_STEP;
    let (k, at) = split_noise_until(&mut r, k + 1, tc, tc + CAP);
    let record = adopts_split_batch(&mut r, at, k);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i474_h18_redraw_of_a_longer_command_is_not_this_command() {
    let mut r = start_printf_away_from_prompt();
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nroot@t:/# printf XY\r\nXY\r\nroot@t:/# KDBG:ti"));
    split_noise_until_rescued(&mut r, tp + H_STEP, b"printf X");
}

#[test]
fn i474_h19_cancelled_human_input_restarts_the_cap() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    let typing = r.h.rx.begin_human_submit();
    assert!(!r.publish(tp, b"printf X\r\nX\r\nroot@t:/# KDBG:ti"));
    let (k, cancelled) = split_noise_until(&mut r, 0, tp + H_STEP, tp + 200 * MS);
    drop(typing);
    // 讓等待者在下一批到達之前先看到取消。
    r.release();
    advance_to(&r.h, cancelled - 10 * MS);
    let (k, at) = split_noise_until(&mut r, k, cancelled, cancelled + CAP);
    let record = adopts_split_batch(&mut r, at, k);
    r.assert_done(&record, &format!("X\n{}", noise_lines(0..=k)), true);
    r.assert_tx_only(b"printf X\n");
}

#[test]
fn i474_h20_latest_prompt_line_is_the_one_removed() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nX\r\nroot@t:/# A\r\nroot@t:/# KDBG:ti"));
    let (k, at) = split_noise_until(&mut r, 0, tp + H_STEP, tp + CAP);
    let record = adopts_split_batch(&mut r, at, k);
    r.assert_done(&record, &format!("X\nroot@t:/# A\n{}", noise_lines(0..=k)), true);
    r.assert_tx_only(b"printf X\n");
}

/// 只改視窗的連線世代（產品換世代時會換掉整個 `RxShared`）；空轉時靜止等待會逾時而失敗。
#[test]
fn i474_h21_epoch_change_before_adoption_drops_the_cut() {
    let mut r = start_printf(SHELL_PROFILE, Q_115200);
    let tp = r.t0 + MS;
    assert!(!r.publish(tp, b"printf X\r\nX\r\nroot@t:/# KDBG:ti"));
    let tc = tp + H_STEP;
    let (k, at) = split_noise_until(&mut r, 0, tc, tc + CAP);
    let (judged_tx, judged) = bounded(1);
    let rx = Arc::clone(&r.h.rx);
    r.h.rx.set_snapshot_wait_decision_hook_for_test(Some(Arc::new(move |matched, _: &RxSnapshot| {
        rx.set_watermark_epoch_only_for_test(9_999);
        let _ = judged_tx.send(matched);
    })));
    advance_to(&r.h, at);
    r.h.inject_rx_reader_processed(split_noise(k).as_bytes());
    r.release();
    assert!(judged.recv_timeout(SAFETY).expect("滿 C 時已判定"), "世代改變前已有可採用的內容");
    advance_to(&r.h, at + 10 * MS);
    r.assert_running("世代改變之後");
    r.assert_tx_only(b"printf X\n");
}
