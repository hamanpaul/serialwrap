//! P5-T10／T12：UART reader、RX 視窗與 IoWorker。
//!
//! T10 提供 reader thread、RX 視窗及哨兵 fan-out；IoWorker 的啟停與 TX 組裝由 T12 完成。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Receiver, Sender};
use sw_pal::traits::{
    CancelToken, Clock, CloseToken, IoWaker, PalError, PalErrorKind, ReadError, ReadOutcome,
    SerialHandle, SerialReader, SerialWriter, SubmitStep,
};
use sw_proto::pycompat::{clean_text, decode_utf8_replace_cow};
use sw_proto::pyre::PyRegex;

use crate::command_completion::CandidateScreen;
use crate::drain::StopId;
use crate::login_wait::{LoginMatch, LoginWindow};
use crate::mailbox::{ControlEvent, ControlSender, DataEvent};
use crate::tx_writer::{
    spawn_tx_writer_observed, EvidenceGap, Fence, HumanSecretRange, HumanTxWindowSnapshot,
    TxLedger, TxWriterHandle, TxWriterStop,
};
use crate::wal::{WalAppendReq, WalWriter};
use crate::Mono;

#[cfg(feature = "test-fakes")]
type SnapshotWaitHook = Arc<dyn Fn(&RxSnapshot) + Send + Sync>;

/// line 靜置等待的測試事件；產品等待策略由 h4c 接線發出。
#[cfg(feature = "test-fakes")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineQuietEvent {
    Armed { at_ns: u64, due_ns: u64 },
    Deferred { at_ns: u64 },
    Committed { at_ns: u64 },
    DeadlineClassified { at_ns: u64 },
    NoCandidate { at_ns: u64 },
    /// 已有可採用候選，但仍有 raw RX 已讀到、尚未發布，故不採用舊快照。
    PublicationPending { at_ns: u64 },
}

/// 可取消等待的固定交錯點；不攜帶 RX 或憑證內容。
#[cfg(feature = "test-fakes")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancellableWaitEvent {
    Snapshot,
    Judged(bool),
    WakeDrained,
    BeforeSleep,
}

#[cfg(feature = "test-fakes")]
type CancellableWaitHook = Arc<dyn Fn(CancellableWaitEvent) + Send + Sync>;

#[cfg(feature = "test-fakes")]
type LineQuietHook = Arc<dyn Fn(LineQuietEvent) + Send + Sync>;

#[cfg(feature = "test-fakes")]
type SnapshotWaitDecisionHook = Arc<dyn Fn(bool, &RxSnapshot) + Send + Sync>;
#[cfg(feature = "test-fakes")]
type SnapshotWaitEnterHook = Arc<dyn Fn() + Send + Sync>;
#[cfg(feature = "test-fakes")]
type SnapshotWaitDeadlineHook = Arc<dyn Fn() + Send + Sync>;
#[cfg(feature = "test-fakes")]
type ActorDispatchGateHook = Arc<dyn Fn(ActorDispatchGateEvent) + Send + Sync>;

/// 一般 line 命令在 snapshot 線性化點實際採用的靜置觀測。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineDecisionObservation {
    pub quiet_required_ns: u64,
    pub quiet_anchor_mono_ns: u64,
    pub decision_mono_ns: u64,
    pub rx_activity_generation: u64,
}

impl LineDecisionObservation {
    /// 決策時刻是否已滿靜置；`completed` 而未滿者即為飢餓上限採用（`quiet_starved`）。
    pub(crate) fn quiet_settled(&self) -> bool {
        self.decision_mono_ns
            >= self
                .quiet_anchor_mono_ns
                .saturating_add(self.quiet_required_ns)
    }
}

/// 一輪最多吃進幾批 RX。沒處理完的批次留到下一輪，期間不睡眠，但每輪都會重新檢查期限與 human 狀態。
const SCREEN_BATCHES_PER_ROUND: usize = 1024;
/// 一輪的工作量上限；單位為檢查過的字元（或比對狀態）數，見 [`CandidateScreen::work`]。
const SCREEN_WORK_PER_ROUND: u64 = 1_000_000;
/// 期限（或 silence cutoff）結算前補檢查積壓的工作量上限。一般輸出的整個 RX 視窗遠低於此值；
/// 用完就停，不拖住期限；此時無法確定有沒有候選，以 U 結算、不救援（C-1b）。
const SCREEN_WORK_AT_DEADLINE: u64 = 4_000_000;
/// 對整個視窗做一次完成判定，以每字元多少工作量計。
const EVALUATION_WORK_PER_CHAR: u64 = 8;

/// 一次視窗發布：該批結尾的 RX 絕對字元位置、水位與發布時刻。
#[derive(Clone, Copy)]
pub(crate) struct PublishedBatch {
    end_offset: u64,
    watermark: (u64, u64),
    published_at: Mono,
}

/// 尚未檢查的一批發布內容。
struct PendingBatch {
    batch: PublishedBatch,
    start_offset: u64,
    /// raw 收到時刻，以及在它之前最長的無活動時間（前一批之後的靜置）。
    arrived_at: Mono,
    quiet_before: u64,
    text: String,
}

/// 一批內容中截到最後一個換行為止的部分；沒有換行時為 `None`。
fn batch_until_last_newline(start_offset: u64, text: &str, batch: PublishedBatch) -> Option<PublishedBatch> {
    let end = text.rfind('\n')?;
    Some(PublishedBatch { end_offset: start_offset + text[..=end].chars().count() as u64, ..batch })
}

/// 完成判定所依據的 human 與 profile 狀態；改變時要對最新快照重新判定一次。
#[derive(Clone, Copy, PartialEq, Eq)]
struct CompletionGateKey {
    human_tx_state: HumanTxState,
    human_in_flight: usize,
    human_submit_start_count: u64,
    prompt_revision: u64,
}

/// 一筆 line 命令的靜置等待條件（BC-30，issue 363，OD-119）：靜置 Q 加上飢餓上限 C。
///
/// t_c 是命令 TX 邊界之後第一個合格候選出現在已發布批次的時刻，屬於整筆命令：之後出現的候選、
/// silence chunk 到期重入等待都不重設。Q 一直被新 RX 重置時，t_c＋C 之後第一個可採用的快照照 Q=0 的分類採用。
/// Q 滿過一次、當時沒有合格候選且停在完整行時，t_c 作廢，之後的候選重新起算（C-2a）。
///
/// 批次一律依發布順序逐一檢查，t_c 與等待者被排程的早晚無關；是否滿過 Q 也由各批的到達時刻判定。
///
/// 輸出不停時視窗幾乎都停在半行，上述快照可能一直不可採用（issue 474，BC-54）。因此另記「shell 收到本命令之後，
/// 行首為已學到的完整 prompt 字面」的那一行換行的時刻；再過 C 之後第一個帶換行的批次，以截到該換行的內容採用。
/// 期間 RX 靜置滿 Q 就重新起算，所以停在未換行的詢問時不會採用。這些同樣只由各批的內容與時刻決定。
pub(crate) struct LineQuietWait<'a> {
    quiet_ns: u64,
    starvation_cap_ns: u64,
    /// 命令 TX 完整送出的時刻（靜置起算點的下限）。
    tx_at: Mono,
    /// 命令送出前的活動世代；測試事件據此略過命令之前的活動。
    #[cfg_attr(not(feature = "test-fakes"), allow(dead_code))]
    initial_generation: u64,
    /// t_c：第一個合格候選所在的批次。
    candidate: Cell<Option<PublishedBatch>>,
    /// 行首為 prompt 字面的完整行：最近一次滿 Q 之後，第一個看得到它的換行（issue 474）。
    literal_line: Cell<Option<PublishedBatch>>,
    /// 該行滿 C 之後，第一個帶換行的批次；以截到它最後一個換行的內容採用。
    literal_cut: Cell<Option<PublishedBatch>>,
    /// 已檢查到的 RX 絕對字元位置，與最後檢查的批次。
    cursor: Cell<u64>,
    screened: Cell<Option<PublishedBatch>>,
    /// 最近一次到期（期限或 silence cutoff）的補檢查用完工作量上限而沒做完（C-1b）：候選可能在還沒檢查的批次裡。
    scan_unfinished: Cell<bool>,
    screen: RefCell<CandidateScreen<'a>>,
    gate_key: Cell<Option<CompletionGateKey>>,
}

impl<'a> LineQuietWait<'a> {
    /// `from`：本命令 TX 邊界的 RX 絕對字元位置，`screen` 由同一位置開始。
    pub(crate) fn new(
        quiet_ns: u64,
        tx_at: Mono,
        initial_generation: u64,
        from: u64,
        screen: CandidateScreen<'a>,
    ) -> LineQuietWait<'a> {
        LineQuietWait {
            quiet_ns,
            starvation_cap_ns: crate::line_quiet::starvation_cap_ns(quiet_ns),
            tx_at,
            initial_generation,
            candidate: Cell::new(None),
            literal_line: Cell::new(None),
            literal_cut: Cell::new(None),
            cursor: Cell::new(from),
            screened: Cell::new(None),
            scan_unfinished: Cell::new(false),
            screen: RefCell::new(screen),
            gate_key: Cell::new(None),
        }
    }

    pub(crate) fn quiet_ns(&self) -> u64 {
        self.quiet_ns
    }

    /// 仍有效的 t_c 所在批次。連線世代或 profile 已變時由呼叫端判定失效。
    pub(crate) fn candidate(&self) -> Option<PublishedBatch> {
        self.candidate.get()
    }

    /// 到期時補檢查沒做完，無法確定候選是否存在（C-1b）。
    pub(crate) fn scan_unfinished(&self) -> bool {
        self.scan_unfinished.get()
    }

    /// 飢餓上限到期時刻 t_c＋C；沒有有效的 t_c 時為 `None`。
    fn starvation_due(&self) -> Option<Mono> {
        self.candidate
            .get()
            .map(|batch| batch.published_at.saturating_add(self.starvation_cap_ns))
    }

    /// 判定不成立（例如期間有 human 輸入）：之後的字面行重新起算；human 狀態再變時，視窗內的會重新看過。
    fn reject_literal_line(&self) {
        self.literal_line.set(None);
        self.literal_cut.set(None);
    }

    /// 尚未檢查、`until` 以前收到的批次，依發布順序最多 `limit` 批（呼叫端持有視窗鎖）。
    fn pending_batches(&self, window: &RxWindow, until: Mono, limit: usize) -> Vec<PendingBatch> {
        let cursor = self.cursor.get();
        let first = window
            .rx_events
            .partition_point(|event| event.end_offset <= cursor);
        window
            .rx_events
            .range(first..)
            .take_while(|event| event.mono_ns <= until)
            .take(limit)
            .map(|event| PendingBatch {
                batch: PublishedBatch {
                    end_offset: event.end_offset,
                    watermark: event.watermark,
                    published_at: event.published_at,
                },
                start_offset: event.start_offset,
                arrived_at: event.mono_ns,
                quiet_before: event.quiet_before,
                text: event.text.clone(),
            })
            .collect()
    }

    /// 依發布順序檢查批次並維護 t_c。`snapshot` 提供涵蓋這些批次的視窗內容，只在需要整個視窗的判定時取一次。
    /// 工作量達 `work_limit` 就停，其餘批次留在原處；回傳是否全部檢查完。
    fn screen_batches<T>(
        &self,
        batches: &[PendingBatch],
        evidence: Option<&str>,
        work_limit: u64,
        mut snapshot: impl FnMut() -> RxSnapshot,
        matches: &mut impl FnMut(&RxSnapshot) -> Option<T>,
    ) -> bool {
        let mut screen = self.screen.borrow_mut();
        let mut view: Option<RxSnapshot> = None;
        let work_before = screen.work();
        let mut evaluation_work = 0;
        for pending in batches {
            if screen.work() - work_before + evaluation_work >= work_limit {
                return false;
            }
            let mut published = |batch: &PublishedBatch| {
                let snapshot = view.get_or_insert_with(&mut snapshot).as_published_at(batch);
                evaluation_work += EVALUATION_WORK_PER_CHAR * snapshot.text.len() as u64;
                snapshot
            };
            if pending.start_offset > self.cursor.get() {
                screen.restart();
            }
            let quiet_settled = pending
                .quiet_before
                .min(pending.arrived_at.saturating_sub(self.tx_at))
                >= self.quiet_ns;
            if let Some(before) = self.screened.get().filter(|_| quiet_settled) {
                if self.candidate.get().is_some() && self.void_if_settled(&published(&before), matches) {
                    screen.deny();
                }
            }
            if quiet_settled && self.literal_line.take().is_some() {
                screen.recheck_literal_lines();
            }
            self.cursor.set(pending.batch.end_offset);
            self.screened.set(Some(pending.batch));
            if self.candidate.get().is_some() {
                screen.absorb(&pending.text);
            } else if screen.push(&pending.text, evidence) {
                if matches(&published(&pending.batch)).is_some() {
                    self.candidate.set(Some(pending.batch));
                } else {
                    screen.deny();
                }
            }
            if self.literal_cut.get().is_some() {
                continue;
            }
            let Some(line_end) = batch_until_last_newline(pending.start_offset, &pending.text, pending.batch) else {
                continue;
            };
            if let Some(line) = self.literal_line.get() {
                let due = line.published_at.saturating_add(self.starvation_cap_ns);
                if line_end.published_at >= due {
                    self.literal_cut.set(Some(line_end));
                }
            } else if screen.literal_line_completed(evidence) {
                let cut = RxSnapshot { line_cut: true, ..published(&line_end) };
                self.literal_line.set(matches(&cut).map(|_| line_end));
            }
        }
        true
    }

    /// C-2a：`settled` 是滿 Q 當時的快照。沒有合格候選且以完整行結尾時 t_c 作廢，回傳是否作廢；停在半行不作廢。
    fn void_if_settled<T>(
        &self,
        settled: &RxSnapshot,
        matches: &mut impl FnMut(&RxSnapshot) -> Option<T>,
    ) -> bool {
        let void = clean_text(&settled.text).ends_with('\n') && matches(settled).is_none();
        if void {
            self.candidate.set(None);
        }
        void
    }
}

/// actor dispatch 與 timeout 救援判讀之間的線性化事件（測試觀察）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActorDispatchGateEvent {
    ActorWaiting,
    ActorEntered,
    ActorExited,
    DecisionWaiting,
    DecisionEntered,
    DecisionExited,
}

#[derive(Default)]
struct ActorDispatchGateState {
    dispatching: bool,
    decision_waiters: usize,
    decision_active: bool,
    human_enqueue_active: bool,
    rescue_pending: usize,
    human_submit_start_count: u64,
    human_in_flight: usize,
    human_tx_generation: u64,
    human_tx_epoch: Option<u64>,
    last_human_tx_rx_offset: u64,
    human_raw_line_open: bool,
    /// issue 483：UART 上最後一行還沒結束時，最後一次送出的時刻（閘門與完成判定不讀）。
    unfinished_line_at: Option<Mono>,
    pending_human: bool,
    /// D1 性質測試讀取實際結清時刻；不啟用完成擷取時也可觀察，不改產品事件歷史。
    #[cfg(feature = "test-fakes")]
    pending_settled_at_for_test: Option<Mono>,
    /// 最新已寫出 human TX 的 RX epoch 與絕對 RX 字元邊界。
    pending_human_epoch: Option<u64>,
    pending_human_rx_offset: Option<u64>,
    /// G-11：pending_human 邊界之後已確認不含 prompt 候選的完整行終點（續掃起點）。
    pending_human_scan: Option<u64>,
    /// C3：最新 raw human TX 以 Ctrl-U 清行，允許回顯還原同一行上位於 TX 邊界前的 prompt。
    pending_clear_echo: bool,
    /// issue 364（BC-27）：在途 human 行數。raw owner console／回放的 human TX 被 UART 接受時開啟，
    /// 邊界之後每個 prompt 候選依序關閉一條。
    human_lines: usize,
    /// 第一條在途 human 行的 RX 邊界（epoch、絕對字元偏移）；關閉候選時推進到最後一個已結算候選之後，
    /// 但前方仍有被暫緩的中間候選時不推進（R2，見 [`scan_prompt_candidates`]）。
    human_line_boundary: Option<(u64, u64)>,
    /// 邊界之後已確認不含 prompt 候選的完整行終點（續掃起點）；不越過被暫緩的中間候選。
    human_line_scan: Option<u64>,
    /// 前方仍有被暫緩的中間候選時，已先採用（已結掉一條）的候選所在行首偏移；重掃時跳過，同一候選不結掉兩條（R2）。
    human_line_adopted: Vec<u64>,
    /// 開啟目前在途行的 console client（回放沿用原 client）。
    human_line_client: Option<String>,
    /// 目前 human TX 作業的開行記帳（同一作業分多次被接受時沿用）。
    human_line_job: Option<HumanLineJob>,
    /// 最近一次被 UART 接受（或結果不明）的 human TX 時刻。
    last_human_tx_mono: Option<Mono>,
    /// issue 264（BC-27）：`human_raw_line_open`（半行）的輔助欄位，閘門與 BC-22 共用同一個半行狀態。
    half_line: HalfLineAux,
    /// issue 264：進行中的 raw human TX 在 OS submit 之前的脈絡；寫入結果回報後清除。
    raw_human_submit: Option<RawHumanSubmit>,
    /// issue 264：已套用到半行的 raw human TX 次數；用來判斷 lease TX 送出後 human 是否又送了位元組。
    raw_human_tx_seq: u64,
    /// 測試用（issue 264 H7）：閘門忽略半行（human 行照常），`human_raw_line_open` 保留給 BC-22。
    #[cfg(feature = "test-fakes")]
    half_line_gate_ignored_for_test: bool,
    /// issue 415（BC-27）：閘門的靜置 Q（ns），取自 `line_quiet.rs` 的產品值（session 的 UART 設定）；飢餓上限 C 由
    /// [`crate::line_quiet::starvation_cap_ns`] 算出。未設定時為 0（候選當下結案，與 0.5.2 相同）。
    line_quiet_ns: u64,
    /// 測試台的靜置覆寫（與 agent line 命令共用 `RxShared::set_line_quiet_override_for_test` 的值）。
    #[cfg(feature = "test-fakes")]
    line_quiet_override_for_test: Option<u64>,
    /// issue 415（G1～G3）：最後一條 human 行的結案觀察（只在 `human_lines == 1` 時有效）。
    line_quiet: Option<GateQuiet>,
    /// issue 415（G6）：觀察中的候選經重新分類後不足的時刻；原期限落在觀察期內的命令延到此時再判到期。
    line_quiet_rejudged_at: Option<Mono>,
    /// issue 415（G4）：BC-22 `pending_human` 的結清觀察。
    pending_quiet: Option<GateQuiet>,
    /// issue 415（G7）：有結案觀察時為 true（actor 沒有等待命令時以此判斷要不要取鎖補判）。只在持有 state 鎖時寫入。
    quiet_hint: Arc<AtomicBool>,
    prompt_revision: u64,
    /// 此 session 當前接管的 RX window；舊 writer 的晚到回報也在這個 window 線性化。
    active_rx: Option<Weak<RxShared>>,
    active_rx_epoch: Option<u64>,
    completion_capture_op_id: Option<u64>,
    human_state_events: VecDeque<HumanStateEvent>,
    #[cfg(feature = "test-fakes")]
    actor_waits: u64,
    #[cfg(feature = "test-fakes")]
    decision_waits: u64,
}

/// issue 264（BC-27）：半行（`human_raw_line_open`）的輔助欄位；半行結束時一律歸零（H3）。
#[derive(Clone, Debug, Default)]
struct HalfLineAux {
    /// 開啟目前半行的 console client id（H1）。
    client: Option<String>,
    /// 目前半行的位元組是在 human 行在途時送出（給執行中程式的輸入，H3(d)）。
    program_input: bool,
    /// H3(c)／H4：Ctrl-C 所在 TX 的 RX 邊界（epoch、絕對字元偏移）；其後出現 prompt 候選即結束半行。
    ctrl_c: Option<(u64, u64)>,
    /// `ctrl_c` 邊界之後已確認不含 prompt 候選的完整行終點（續掃起點）。
    ctrl_c_scan: Option<u64>,
    /// H3(d)：讓在途 human 行全部結案的 prompt；自其發布時刻起滿 [`HALF_LINE_SETTLE_NS`] 後判定。
    settled: Option<SettledPrompt>,
    /// H3(d)：最近一次判定為「半行仍在途」的判定時刻（原期限落在判定期間者延到此時）。
    settled_at: Option<Mono>,
    /// 已套用到半行狀態的 human TX 作業與位元組數（TX 結束時不重複套用）。
    observed: Option<(u64, usize)>,
}

/// issue 264 H3(d)：human 行結案後判定半行的等待時間（常數，不可設定）。
pub const HALF_LINE_SETTLE_NS: Mono = 200_000_000;

/// issue 264 H3(d)：讓在途 human 行全部結案的 prompt 候選。200 ms 的判定只看它之後的 RX，不再拿 profile 的 prompt
/// regex 比對整個尾行（有行尾錨點的 regex 認不得「prompt 加上重新顯示的半行」）。
#[derive(Clone, Debug)]
struct SettledPrompt {
    epoch: u64,
    /// prompt 字面在 RX 串流中的結束位置（絕對字元偏移）。
    end: u64,
    /// prompt 字面顯示在畫面上的文字（見 [`displayed_line`]）。
    literal: String,
    /// 該 prompt 的 RX 發布時刻。
    published_at: Mono,
    /// 期滿後第一次追加 RX 之前先算好的判定（prompt 之後是否重新顯示了文字）：判定可以延到下一次需要閘門狀態時
    /// 才取用，但結果只能依期滿當下的 RX。
    redisplayed: Option<bool>,
}

impl SettledPrompt {
    fn due(&self) -> Mono {
        self.published_at.saturating_add(HALF_LINE_SETTLE_NS)
    }
}

/// issue 415（BC-27）：候選已足以結案時的結案觀察，與一般 agent line 命令同一套時機（BC-30）：
/// `現在 ≥ 最近一批 RX 的到達時刻＋Q`，或 `現在 ≥ 首個足夠的候選所在批的發布時刻＋C`，才結案。
///
/// C1／C2：連續 RX（相鄰間隔小於 Q）保留 `first_at`，即使候選反覆不足。
/// 候選不足期間靜置滿 Q 後，下一個足夠候選才以自己批次的發布時刻重新起算 C。
#[derive(Clone, Debug)]
struct GateQuiet {
    /// 觀察所屬的 RX 世代。
    epoch: u64,
    /// 首個足夠的候選所在批的發布時刻（飢餓上限 C 的起點）。
    first_at: Mono,
    /// 最近一批 RX 的到達時刻（靜置 Q 的起點）。
    last_rx_at: Mono,
    /// 候選不足時曾靜置滿 Q；等下一個足夠候選重新起算 C。
    restart_cap: bool,
    /// 觀察中的 prompt 身分與目前資格；暫不可採用也保留身分，`None` 表示從未形成候選。
    candidate: Option<QuietCandidate>,
}

#[derive(Clone, Debug)]
struct QuietCandidate {
    /// 實際 prompt 在原始 RX 中的起點（絕對字元偏移，含 E1 的同列重畫）。
    prompt_start: u64,
    /// issue 264 H3(d)：結案時交給半行判定的 prompt（發布時刻為此候選成為可採用的那批發布時刻，G5）。
    settled: Option<SettledPrompt>,
    /// 此候選最近成為可採用的 RX 到達時刻；包含由暫不可採用恢復，結案不得倒填至恢復之前。
    since: Mono,
    /// 可採用方式與 prompt 身分分開；重新分類不改寫半行判定的發布時刻。
    adoption: PromptAdoption,
}

/// D2：同一 prompt 的目前資格；暫不可採用時仍保留身分與半行判定資料。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptAdoption {
    QuietOrCap,
    CapOnly,
    Unavailable,
}

impl QuietCandidate {
    fn update_adoption(&mut self, adoption: PromptAdoption, rx_at: Mono) {
        if self.adoption == PromptAdoption::Unavailable && adoption != PromptAdoption::Unavailable {
            // D2：恢復資格只提高結案時刻下限，不改 prompt 發布時刻或已凍結的半行判定。
            self.since = self.since.max(rx_at);
        }
        self.adoption = adoption;
    }
}

impl GateQuiet {
    fn new(epoch: u64, first_at: Mono, last_rx_at: Mono) -> GateQuiet {
        GateQuiet {
            epoch,
            first_at,
            last_rx_at,
            restart_cap: false,
            candidate: None,
        }
    }

    /// C1／C2：human 行與 pending 共用 RX 連續性記帳。補判同一批不會改變起點。
    fn observe_rx(
        &mut self, rx_at: Mono, published_at: Mono, quiet_ns: u64, sufficient: bool,
    ) {
        if self.candidate.as_ref().is_none_or(|candidate| candidate.adoption != PromptAdoption::QuietOrCap)
            && rx_at.saturating_sub(self.last_rx_at) >= quiet_ns
        {
            self.restart_cap = true;
        }
        if sufficient && self.restart_cap {
            self.first_at = published_at;
            self.restart_cap = false;
        }
        self.last_rx_at = self.last_rx_at.max(rx_at);
    }

    /// 尾端候選等 Q 或 C；被未完成 log 暫緩的中間候選只在 RX 連續到 C 時採用。
    /// 同一行的編輯半行沒有中間候選，仍不排期限。
    fn due(&self, quiet_ns: u64) -> Option<Mono> {
        let candidate = self.candidate.as_ref()?;
        let cap = crate::line_quiet::starvation_cap_ns(quiet_ns);
        if candidate.adoption == PromptAdoption::Unavailable {
            return None;
        }
        if candidate.adoption == PromptAdoption::CapOnly {
            let cap_at = self.first_at.saturating_add(cap);
            // C2：不足期間若先靜置滿 Q 就沒有連續輸出；只在 C 早於該次靜置期限時排 C。
            return (!self.restart_cap && cap_at < self.last_rx_at.saturating_add(quiet_ns)).then_some(cap_at);
        }
        Some(
            self.last_rx_at
                .saturating_add(quiet_ns)
                .min(self.first_at.saturating_add(cap)),
        )
    }
}

/// issue 264：raw human TX 在 OS submit 之前的脈絡。「UART 已接受」與「寫入結果回報」之間可能已有 RX 發布，半行在回報
/// 時必須以送出當下的狀態套用，不能看回報當下（那時在途 human 行可能已經結案）。human 行的開行與邊界不受影響
/// （issue 364：以 submit 返回後的位置為準，submit 期間到達的 prompt 可能早於 Enter，不得拿來結案）。
#[derive(Clone, Debug)]
struct RawHumanSubmit {
    op_id: u64,
    /// 送出前的 RX 邊界（epoch、絕對字元偏移）；送出期間沒有 RX 時等於送出後的邊界。
    boundary: (u64, u64),
    /// 送出當下有 human 行在途（或同一筆 TX 較早的位元組已開行）。
    lines_in_flight: bool,
    /// 送出之後、回報之前讓在途 human 行全部結案的 prompt。此時這些位元組是否送達、有沒有留下半行都還不知道，閘門
    /// 視同半行在途，等回報後再判定。
    closed: Option<SettledPrompt>,
    client: Option<String>,
}

/// issue 264 H4：interactive_send 送出當下的半行脈絡（見 [`RxShared::lease_tx_submit`]）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeaseTxSubmit {
    /// 送出這筆 TX 的連線世代（規則 E，見 [`tx_from_stale_epoch`]）。
    writer_epoch: u64,
    boundary: (u64, u64),
    raw_human_tx_seq: u64,
}

/// issue 364：單一 human TX 作業的開行記帳。
#[derive(Clone, Copy, Debug)]
struct HumanLineJob {
    op_id: u64,
    /// 作業第一次被接受時沒有在途行，此作業的終止符才計入行數（R1）。
    opens: bool,
    /// 已計入的 payload 位元組數。
    counted: usize,
    /// 上一個計入的位元組為 CR（相鄰 CR LF 只算一條）。
    last_cr: bool,
}

/// issue 364：human TX 的開行身分（tx writer 於 OS submit 觀察時提供）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct HumanLineTx<'a> {
    pub(crate) op_id: u64,
    pub(crate) client_id: Option<&'a str>,
    /// 只有 raw owner console 與回放（HumanRaw／HumanReplay）會開啟 human 行。
    pub(crate) opens_lines: bool,
}

/// actor transition 到實際 HumanTx guard 登記之間的排他區段。
///
/// timeout waiter 先發布等待旗標；actor 之後不會插隊開始另一個 dispatch。兩邊只在進入／離開時
/// 短暫持有 `state` mutex，transition 與 timeout 訊號讀取期間不持有該 mutex。
pub struct ActorDispatchGate {
    state: Mutex<ActorDispatchGateState>,
    changed: Condvar,
    prompt_regex: Mutex<Option<Arc<PyRegex>>>,
    event_wakers: Mutex<Vec<Sender<()>>>,
    /// issue 415（G7）：與 `ActorDispatchGateState::quiet_hint` 同一個旗標；沒有結案觀察時不取 state 鎖。
    quiet_hint: Arc<AtomicBool>,
    #[cfg(feature = "test-fakes")]
    hook: Mutex<Option<ActorDispatchGateHook>>,
    /// 測試決定性（二）：每次 `changed` 通知前遞增（RX 快照等待者停放的喚醒條件之一）。
    #[cfg(feature = "test-fakes")]
    settle_gen: Arc<std::sync::atomic::AtomicU64>,
}

impl ActorDispatchGate {
    fn new() -> Arc<Self> {
        let state = ActorDispatchGateState::default();
        let quiet_hint = Arc::clone(&state.quiet_hint);
        Arc::new(Self {
            state: Mutex::new(state),
            changed: Condvar::new(),
            prompt_regex: Mutex::new(None),
            event_wakers: Mutex::new(Vec::new()),
            quiet_hint,
            #[cfg(feature = "test-fakes")]
            hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            settle_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        })
    }

    /// 喚醒 gate 等待者；test-fakes 下先推進靜止判定世代。
    fn notify_changed(&self) {
        #[cfg(feature = "test-fakes")]
        self.settle_gen.fetch_add(1, Ordering::SeqCst);
        self.changed.notify_all();
        self.event_wakers.lock().unwrap_or_else(|e| e.into_inner()).retain(|tx| {
            !matches!(tx.try_send(()), Err(crossbeam_channel::TrySendError::Disconnected(())))
        });
    }

    #[cfg(test)]
    pub(crate) fn new_for_session(prompt_pattern: &str) -> Arc<Self> {
        let gate = Self::new();
        gate.set_prompt_regex(prompt_pattern);
        gate
    }

    /// 同 [`ActorDispatchGate::new_for_session`]，使用 template 已編譯的 prompt（計畫 C2）。
    pub(crate) fn new_for_session_shared(prompt: Arc<PyRegex>) -> Arc<Self> {
        let gate = Self::new();
        gate.set_prompt_regex_shared(prompt);
        gate
    }

    #[cfg(any(test, feature = "test-fakes"))]
    fn set_prompt_regex(&self, pattern: &str) {
        use sw_proto::pyre::{compile, PyFlags};
        let compiled = compile(pattern, PyFlags(0))
            .or_else(|_| compile("(?!)", PyFlags(0)))
            .ok()
            .map(Arc::new);
        *self
            .prompt_regex
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = compiled;
    }

    fn set_prompt_regex_shared(&self, prompt: Arc<PyRegex>) {
        *self
            .prompt_regex
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(prompt);
    }

    fn prompt_regex(&self) -> Option<Arc<PyRegex>> {
        self.prompt_regex
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn event(&self, event: ActorDispatchGateEvent) {
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = self.hook.lock().unwrap_or_else(|error| error.into_inner()).clone() {
            hook(event);
        }
        #[cfg(not(feature = "test-fakes"))]
        let _ = event;
    }

    pub fn enter_actor_dispatch(self: &Arc<Self>) -> ActorDispatchGuard {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.dispatching || state.decision_waiters > 0 || state.decision_active {
            #[cfg(feature = "test-fakes")]
            {
                state.actor_waits = state.actor_waits.saturating_add(1);
            }
            self.event(ActorDispatchGateEvent::ActorWaiting);
        }
        while state.dispatching || state.decision_waiters > 0 || state.decision_active {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        state.dispatching = true;
        self.event(ActorDispatchGateEvent::ActorEntered);
        ActorDispatchGuard {
            gate: Arc::clone(self),
            decision: false,
        }
    }

    fn enter_timeout_decision(self: &Arc<Self>) -> ActorDispatchGuard {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.decision_waiters = state.decision_waiters.saturating_add(1);
        if state.dispatching || state.decision_active || state.human_enqueue_active {
            #[cfg(feature = "test-fakes")]
            {
                state.decision_waits = state.decision_waits.saturating_add(1);
            }
            self.event(ActorDispatchGateEvent::DecisionWaiting);
        }
        while state.dispatching || state.decision_active || state.human_enqueue_active {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        state.decision_waiters = state.decision_waiters.saturating_sub(1);
        state.decision_active = true;
        self.event(ActorDispatchGateEvent::DecisionEntered);
        ActorDispatchGuard {
            gate: Arc::clone(self),
            decision: true,
        }
    }

    fn enter_human_enqueue(self: &Arc<Self>) -> HumanEnqueueGuard {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        while state.decision_waiters > 0
            || state.decision_active
            || state.rescue_pending > 0
            || state.human_enqueue_active
        {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        state.human_enqueue_active = true;
        HumanEnqueueGuard { gate: Arc::clone(self) }
    }

    fn reserve_rescue(self: &Arc<Self>) -> HumanSubmitRescueGuard {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.rescue_pending = state.rescue_pending.saturating_add(1);
        HumanSubmitRescueGuard { gate: Arc::clone(self), active: true }
    }

    fn note_human_in_flight(&self, delta: isize) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if delta >= 0 {
            state.human_in_flight = state.human_in_flight.saturating_add(delta as usize);
        } else {
            state.human_in_flight = state.human_in_flight.saturating_sub(delta.unsigned_abs());
        }
    }

    fn note_human_submit_start(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.human_submit_start_count = state.human_submit_start_count.saturating_add(1);
    }

    #[cfg(feature = "test-fakes")]
    fn human_signals(&self) -> (u64, usize, u64) {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        (state.human_submit_start_count, state.human_in_flight, state.human_tx_generation)
    }

    #[cfg(feature = "test-fakes")]
    fn set_hook(&self, hook: Option<ActorDispatchGateHook>) {
        *self.hook.lock().unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    fn waits_for_test(&self) -> (u64, u64) {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        (state.decision_waits, state.actor_waits)
    }
}

pub struct ActorDispatchGuard {
    gate: Arc<ActorDispatchGate>,
    decision: bool,
}

struct HumanEnqueueGuard {
    gate: Arc<ActorDispatchGate>,
}

impl Drop for HumanEnqueueGuard {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap_or_else(|error| error.into_inner());
        state.human_enqueue_active = false;
        drop(state);
        self.gate.notify_changed();
    }
}

impl Drop for ActorDispatchGuard {
    fn drop(&mut self) {
        let mut state = self
            .gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.decision {
            state.decision_active = false;
            self.gate.event(ActorDispatchGateEvent::DecisionExited);
        } else {
            state.dispatching = false;
            self.gate.event(ActorDispatchGateEvent::ActorExited);
        }
        drop(state);
        self.gate.notify_changed();
    }
}

const IO_POLL: Duration = Duration::from_millis(200);
const RX_RATE_WINDOW_NS: u64 = 10_000_000_000;
const RX_RATE_WINDOW_MAX: usize = 4096;

const DATA_SEND_POLL: Duration = Duration::from_millis(50);
/// issue 361（R361-1）：保留的發布邊界上限。
const LOGIN_PUBLICATIONS_MAX: usize = 1024;
/// 尚未取走的登入等待結果上限；一次登入最多約 10 個等待。
const LOGIN_MATCHES_MAX: usize = 32;

#[derive(Clone)]
struct RxEvent {
    start_offset: u64,
    end_offset: u64,
    /// 收到時刻。
    mono_ns: Mono,
    /// 發布到視窗的時刻。
    published_at: Mono,
    /// 前一批發布之後、本批 raw 到達之前，最長的無活動時間。
    quiet_before: u64,
    watermark: (u64, u64),
    wal_seq: Option<u64>,
    text: String,
}

#[derive(Clone, Copy)]
struct HumanStateEvent {
    mono_ns: Mono,
    state: HumanTxState,
    kind: HumanStateEventKind,
}

/// human pending 狀態結案事件的來源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HumanStateEventKind {
    TxRegistered,
    PromptSettled,
    TimeoutConsumed,
}

/// 哨兵 console（POSIX 內部 PTY）的 I/O 介面：與 PAL 的 `ConsoleIo`（arch §4.7）為同一型別。
pub use sw_pal::traits::ConsoleIo;

#[derive(Default)]
struct RxWindow {
    #[cfg(feature = "test-fakes")]
    c6_scanned: usize,
    max_chars: usize,
    text: String,
    // X4：與 text 同步維護，截斷仍依 Unicode scalar 邊界。
    text_chars: usize,
    prompt_evidence: Option<PromptEvidence>,
    trimmed: u64,
    /// 目前 watermark epoch 在 `text` 中開始的絕對字元偏移。
    epoch_start: u64,
    total_bytes: u64,
    last_rx_mono: Mono,
    /// line 完成判定用的最近 raw RX 或資料發布時間與世代。
    line_activity_mono: Mono,
    line_activity_generation: u64,
    /// 最近一批資料發布到視窗的時刻；飢餓上限的 t_c 取自發布時刻（BC-30）。
    line_published_mono: Mono,
    /// 最近一批發布之後，到目前為止最長的無活動時間（以 raw 到達為界）。
    line_quiet_gap: u64,
    watermark: (u64, u64),
    /// 最近一次重設 prompt evidence 時的絕對 RX 字元 offset。
    prompt_evidence_barrier_offset: u64,
    /// 測試接管 epoch 後，讓同一 fake reader 的後續 RX 使用新 epoch。
    #[cfg(feature = "test-fakes")]
    test_epoch_override: Option<u64>,
    /// 最近 append 到視窗中的 RX WAL 序號。
    last_wal_seq: u64,
    revision: u64,
    rate: VecDeque<(Mono, u64)>,
    passive_epoch: Option<u64>,
    passive_monitoring: bool,
    passive_monitoring_generation: u64,
    passive_rx_seq: u64,
    passive_last_rx_mono: Option<Mono>,
    passive_first_unanswered_tx_mono: Option<Mono>,
    rx_events: VecDeque<RxEvent>,
    rx_event_chars: usize,
    completion_capture_op_id: Option<u64>,
    completion_deadline: Option<Mono>,
    completion_deadline_line_activity: Option<(Mono, u64)>,
    command_tx_boundary: Option<(u64, CommandTxBoundary)>,
    tx_submit_pending: bool,
    tx_submit_pending_started_at: Option<Mono>,
    completion_tx_submit_crossed_deadline: bool,
    /// 已讀到非空 raw RX、尚未完成視窗發布的筆數（不含一般阻塞中的 read）。
    raw_publication_pending: usize,
    /// issue 361（R361-1）：最近 [`LOGIN_PUBLICATIONS_MAX`] 次發布的視窗結束偏移，由舊到新，供登入等待補評估。
    login_publications: VecDeque<u64>,
    /// 因上限被淘汰的最新一筆發布邊界。
    login_publications_lost_to: u64,
}

/// 一筆已讀到非空 raw RX、尚未完成視窗發布的工作（設計 r2f2d6 §2.2）。
/// 正常發布時在同一視窗鎖內結清，使「資料進視窗」與「在途結束」對等待者原子可見；
/// 遮罩後無內容、panic 或 reader 結束而未經發布即釋放時，由 Drop 結清並喚醒等待者。
pub(crate) struct RawPublicationToken {
    rx: Option<Arc<RxShared>>,
}

impl RawPublicationToken {
    fn settle_locked(&mut self, window: &mut RxWindow) {
        if self.rx.take().is_some() {
            window.raw_publication_pending = window.raw_publication_pending.saturating_sub(1);
        }
    }
}

impl Drop for RawPublicationToken {
    fn drop(&mut self) {
        if let Some(rx) = self.rx.take() {
            let mut window = rx.inner.lock().unwrap_or_else(|error| error.into_inner());
            window.raw_publication_pending = window.raw_publication_pending.saturating_sub(1);
            drop(window);
            rx.wake_all();
        }
    }
}

/// h4c6b 測試：模擬一筆 raw 已讀到、尚未發布的工作；drop 時視同發布結束。
#[cfg(feature = "test-fakes")]
pub struct RawPublicationTestGuard {
    rx: Arc<RxShared>,
}

#[cfg(feature = "test-fakes")]
impl Drop for RawPublicationTestGuard {
    fn drop(&mut self) {
        let mut window = self.rx.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.raw_publication_pending = window.raw_publication_pending.saturating_sub(1);
        drop(window);
        self.rx.wake_all();
    }
}

#[derive(Default)]
struct RxReaderGate {
    in_flight: usize,
    #[cfg(feature = "test-fakes")]
    test_idle_waiters: usize,
    finalizing: bool,
    finalize_pending: bool,
    finalize_wake_sent: bool,
    reader_tick: Option<ControlSender>,
}

/// reader 的一筆 RX 發布區段；actor 的終態快照只讀取原子接收序號，不等待此鎖。
pub(crate) struct RxPublicationGuard<'a> {
    rx: &'a RxShared,
    _publication: MutexGuard<'a, ()>,
}

impl RxPublicationGuard<'_> {
    pub(crate) fn next_sequence(&mut self) -> u64 {
        self.rx
            .received_seq
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |seq| seq.checked_add(1))
            .expect("RX 接收序號已耗盡")
            + 1
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TerminalReceiveSnapshot {
    pub receive_seq: u64,
}

#[cfg(feature = "test-fakes")]
pub type BeforeWatermarkHook = Arc<dyn Fn(&[u8]) + Send + Sync>;

impl RxWindow {
    fn advance_line_activity(&mut self, at: Mono) {
        self.line_activity_mono = self.line_activity_mono.max(at);
        self.line_activity_generation = self.line_activity_generation.saturating_add(1);
        if self
            .completion_deadline
            .is_some_and(|deadline| at <= deadline)
        {
            self.completion_deadline_line_activity =
                Some((self.line_activity_mono, self.line_activity_generation));
        }
    }

    /// raw 在 `at` 到達：記下它之前的無活動時間。須在 [`advance_line_activity`](Self::advance_line_activity) 之前呼叫。
    fn note_line_quiet_gap(&mut self, at: Mono) {
        let gap = at.saturating_sub(self.line_activity_mono);
        self.line_quiet_gap = self.line_quiet_gap.max(gap);
    }

    fn reset_passive_evidence(&mut self) {
        self.passive_rx_seq = 0;
        self.passive_last_rx_mono = None;
        self.passive_first_unanswered_tx_mono = None;
    }

    fn text_from(&self, from: u64) -> &str {
        if from <= self.trimmed {
            return &self.text;
        }
        let relative = usize::try_from(from - self.trimmed).unwrap_or(usize::MAX);
        let byte_index = self
            .text
            .char_indices()
            .nth(relative)
            .map_or(self.text.len(), |(index, _)| index);
        &self.text[byte_index..]
    }

    fn trim_to_limit(&mut self) {
        let char_count = self.text_chars;
        let overflow = char_count.saturating_sub(self.max_chars);
        if overflow == 0 {
            return;
        }
        let byte_index = self
            .text
            .char_indices()
            .nth(overflow)
            .map_or(self.text.len(), |(index, _)| index);
        self.text.drain(..byte_index);
        self.text_chars -= overflow;
        #[cfg(feature = "test-fakes")]
        { self.c6_scanned += overflow.saturating_add(1).min(char_count); }
        self.trimmed = self.trimmed.saturating_add(overflow as u64);
    }

    fn push_rx_event(&mut self, event: RxEvent) {
        self.rx_event_chars = self
            .rx_event_chars
            .saturating_add(event.text.chars().count());
        self.rx_events.push_back(event);
        self.trim_rx_events_to_limit();
    }

    fn trim_rx_events_to_limit(&mut self) {
        let overflow = self.rx_event_chars.saturating_sub(self.max_chars);
        let mut remaining = overflow;
        while remaining > 0 {
            let Some(front) = self.rx_events.front_mut() else {
                self.rx_event_chars = 0;
                break;
            };
            let front_chars = front.text.chars().count();
            if remaining >= front_chars {
                remaining -= front_chars;
                self.rx_event_chars = self.rx_event_chars.saturating_sub(front_chars);
                self.rx_events.pop_front();
                continue;
            }
            let byte_index = front
                .text
                .char_indices()
                .nth(remaining)
                .map_or(front.text.len(), |(index, _)| index);
            front.text.drain(..byte_index);
            front.start_offset = front.start_offset.saturating_add(remaining as u64);
            self.rx_event_chars = self.rx_event_chars.saturating_sub(remaining);
            remaining = 0;
        }
    }

    /// issue 361（R361-1）：記下一次發布的視窗結束偏移；超過上限時只保留最新的。
    fn push_login_publication(&mut self, end: u64) {
        if self.login_publications.len() >= LOGIN_PUBLICATIONS_MAX {
            if let Some(lost) = self.login_publications.pop_front() {
                self.login_publications_lost_to = lost;
            }
        }
        self.login_publications.push_back(end);
    }

    fn clear_rx_events(&mut self) {
        self.rx_events.clear();
        self.rx_event_chars = 0;
    }

    fn prune_rate(&mut self, now: Mono) {
        while self
            .rate
            .front()
            .is_some_and(|(at, _)| now.saturating_sub(*at) > RX_RATE_WINDOW_NS)
        {
            self.rate.pop_front();
        }
    }

    fn cap_rate(&mut self) {
        if self.rate.len() <= RX_RATE_WINDOW_MAX {
            return;
        }
        let Some((first_at, first_bytes)) = self.rate.pop_front() else {
            return;
        };
        let Some((second_at, second_bytes)) = self.rate.pop_front() else {
            self.rate.push_front((first_at, first_bytes));
            return;
        };
        self.rate.push_front((
            first_at.max(second_at),
            first_bytes.saturating_add(second_bytes),
        ));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PassiveTxStart {
    epoch: u64,
    monitoring_generation: u64,
    rx_seq: u64,
}

/// RX 視窗（絕對偏移；跨 epoch 的 watermark 以 `(epoch, rx_seq)` 表示）。
pub struct RxShared {
    #[cfg(feature = "test-fakes")]
    c6_notifies: AtomicU64,
    inner: Mutex<RxWindow>,
    /// 測試決定性（二）：每次喚醒 RX 等待者前遞增（快照等待者停放的喚醒條件）。
    #[cfg(feature = "test-fakes")]
    settle_gen: Arc<std::sync::atomic::AtomicU64>,
    /// 測試決定性（二）：觀察者「戳」到期等待者時用的自身弱參照。
    #[cfg(feature = "test-fakes")]
    settle_self: std::sync::OnceLock<Weak<RxShared>>,
    /// 測試台每個 RX 實例的 line 靜置覆寫；None 保留產品值，尚待 h4c 接線。
    #[cfg(feature = "test-fakes")]
    line_quiet_override_ns: Mutex<Option<u64>>,
    #[cfg(feature = "test-fakes")]
    line_quiet_hook: Mutex<Option<LineQuietHook>>,
    /// 測試交錯：採用檢查完成且解鎖後，發布事件之前執行。
    #[cfg(feature = "test-fakes")]
    line_quiet_before_commit_event: Mutex<Option<SnapshotWaitEnterHook>>,
    actor_dispatch_gate: Arc<ActorDispatchGate>,
    changed: RxChanged,
    /// reader 的 read→WAL→watermark 區段與 capture 收尾互斥。
    reader_gate: Mutex<RxReaderGate>,
    reader_gate_changed: Condvar,
    /// P7 Task 3：`wait_for_regex_cancellable` 的喚醒通道（append／clear／`RunCancel::trigger` 時 `try_send`）。
    wakers: Mutex<Vec<Sender<()>>>,
    /// P7 Task 3：測試替身固定 `rx_stats` 的 bytes（`ScriptedBridge.rx_stats`）；`u64::MAX` 為未設定。
    stats_override: AtomicU64,
    /// reader 收到 RX 時發出的單調序號；終態以此和 RX 接收事件共同排序。
    received_seq: AtomicU64,
    /// 序列化 reader 的接收時間、接收序號與 WAL append；終態序號快照不取得此鎖。
    receive_publication: Mutex<()>,
    /// C9：低速接收時尚未發布的小段與 actor 的合併許可。
    pub(crate) hold: crate::rx_hold::RxHold,
    /// P7 Task 10：agent log 的 reader 端寫入者（`append` 內同步呼叫；Python `_on_bridge_rx` 於 reader 執行緒寫檔）。
    capture: Mutex<Option<Arc<crate::capture::CaptureObserver>>>,
    #[cfg(feature = "test-fakes")]
    before_watermark_hook: Mutex<Option<BeforeWatermarkHook>>,
    #[cfg(feature = "test-fakes")]
    before_op_finished_watermark_hook: Mutex<Option<BeforeWatermarkHook>>,
    #[cfg(feature = "test-fakes")]
    before_wal_hook: Mutex<Option<BeforeWatermarkHook>>,
    #[cfg(feature = "test-fakes")]
    reader_snapshot_wait_hook: Mutex<Option<SnapshotWaitEnterHook>>,
    #[cfg(feature = "test-fakes")]
    before_receive_sequence_hook: Mutex<Option<BeforeWatermarkHook>>,
    #[cfg(feature = "test-fakes")]
    before_terminal_snapshot_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(feature = "test-fakes")]
    after_terminal_snapshot_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// 測試同步：RX 已寫入共享視窗，與 raw 接收活動區分。
    #[cfg(feature = "test-fakes")]
    after_line_publication_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// 登入 FSM 提前武裝的內容遮罩器；reader 在任何出口前套用同一遮罩。
    secret_echo: Mutex<SecretEchoWindow>,
    /// secret 暫存改變時也喚醒 prompt waiter；RX 視窗不含尚未判定的前綴。
    secret_echo_revision: AtomicU64,
    /// 測試交錯（issue 361）：log 不停時的重探已開始、第一個 TX 之前的 human 行檢查之前執行一次。
    #[cfg(feature = "test-fakes")]
    before_busy_login_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// issue 361：登入等待的命中來源（步驟與規則名稱），由登入執行緒寫入、取走。
    login_matches: Mutex<Vec<LoginMatch>>,
    #[cfg(feature = "test-fakes")]
    cancellable_wait_hook: Mutex<Option<CancellableWaitHook>>,
    /// 密碼提示狀態追蹤器；reader 在推給 console 前即更新，不依賴 actor 佇列時序。
    password_prompt: Mutex<PasswordPromptTracker>,
    /// TX writer 開啟手動密碼窗口前，要求唯一 RX reader 排空已到達的 bytes。
    reader_drain: Mutex<Option<RxReaderDrain>>,
    #[cfg(feature = "test-fakes")]
    post_line_drain_wait_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// r2f4 測試觀察：主 reader 已處理一次有效空讀後通知等待者。
    #[cfg(feature = "test-fakes")]
    r2f4_idle_read_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(feature = "test-fakes")]
    r2f4_idle_probe_requested: AtomicBool,
    /// r2f4 測試同步：暫停在非空 RX 遮罩前，且只觸發一次。
    #[cfg(feature = "test-fakes")]
    r2f4_before_mask_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// P7 Task 7（SC-30）：login run 取消世代。`RunCancel` 建立時記下當時值，之後遞增即視為已取消
    /// （actor 在 quiet arm 的同一事件內呼叫 `cancel_login_runs`，不需新增 Effect 變體）。
    run_cancel_gen: AtomicU64,
    /// P8 Task 5：檔案傳輸等待的取消世代。drain Phase 1（`SessionCore::begin_stop`，所有 `StopKind`）遞增；
    /// 只影響以 [`RunCancel::watching_transfers`] 建立的取消旗標，login run（SC-30）不受影響。
    transfer_cancel_gen: AtomicU64,
    /// issue 297：daemon Shutdown 專用、單向的 RX 等待取消狀態；不與 login／transfer 世代共用。
    shutdown_waits_cancelled: AtomicBool,
    /// issue 468（BC-55）：已證實板子重開、應中止等待的前景命令 op id（0＝無；op id 從 1 起且不重用）。
    aborted_command_op: AtomicU64,
    /// 測試觀察：記錄 regex 等待入口，供 self-test nonce／prompt 等待的決定性同步。
    #[cfg(feature = "test-fakes")]
    regex_wait_starts: AtomicU64,
    /// 測試觀察：regex 等待實際檢查 RX snapshot 的次數。
    #[cfg(feature = "test-fakes")]
    regex_wait_checks: AtomicU64,
    /// 測試觀察：regex 等待已檢查的最後一個 RX 絕對字元位置。
    #[cfg(feature = "test-fakes")]
    regex_wait_snapshot_end: AtomicU64,
    /// 測試觀察：snapshot predicate 已檢查的次數與絕對尾端，用於 reader／evaluator processed barrier。
    #[cfg(feature = "test-fakes")]
    snapshot_wait_checks: AtomicU64,
    #[cfg(feature = "test-fakes")]
    snapshot_wait_end: AtomicU64,
    #[cfg(feature = "test-fakes")]
    command_tx_line_origin_unproven_for_test: AtomicBool,
    /// 測試交錯：命中 completion snapshot 後、waiter 收到結果前暫停。
    #[cfg(feature = "test-fakes")]
    snapshot_wait_match_hook: Mutex<Option<SnapshotWaitHook>>,
    /// 測試交錯：外層 deadline 已計算、內層等待器尚未建立期限時暫停。
    #[cfg(feature = "test-fakes")]
    snapshot_wait_enter_hook: Mutex<Option<SnapshotWaitEnterHook>>,
    /// 一次性觀察實際交給 Condvar 的等待長度；回呼只可傳送數值，不可回讀 RX。
    #[cfg(feature = "test-fakes")]
    snapshot_wait_sleep_hook: Mutex<Option<Arc<dyn Fn(Mono, Duration) + Send + Sync>>>,
    /// 每次命令等待返回時是否收到時鐘通知；用來分辨通知與真實逾時。
    #[cfg(feature = "test-fakes")]
    clock_wakes_for_test: Mutex<Vec<bool>>,
    /// 測試交錯：predicate 已依 snapshot 完成評估、等待器尚未重取 RX 鎖時暫停。
    #[cfg(feature = "test-fakes")]
    snapshot_wait_evaluated_hook: Mutex<Option<SnapshotWaitHook>>,
    /// 測試同步：在明確暴露 predicate 命中／未命中後，允許測試推進注入時鐘。
    #[cfg(feature = "test-fakes")]
    snapshot_wait_decision_hook: Mutex<Option<SnapshotWaitDecisionHook>>,
    /// 測試同步：未滿 Q 時一批發布資料已完成純分類、尚未提交。
    #[cfg(feature = "test-fakes")]
    line_quiet_batch_hook: Mutex<Option<SnapshotWaitDecisionHook>>,
    /// 最近一次期限（或 silence cutoff）結算前，補檢查積壓批次所用的工作量。
    #[cfg(feature = "test-fakes")]
    line_quiet_deadline_work: AtomicU64,
    /// 測試交錯：snapshot 已通過 revision／human 狀態檢查，等待器尚未採取結果時暫停。
    #[cfg(feature = "test-fakes")]
    snapshot_wait_accepted_hook: Mutex<Option<SnapshotWaitHook>>,
    /// 測試專用：writer 已走完被動 TX witness 結算（含不合資格結果）的次數。
    #[cfg(feature = "test-fakes")]
    passive_tx_finishes: AtomicU64,
    /// 測試交錯：evaluator 已辨識新 prompt、證據寫回與完成 stale recheck 前暫停。
    #[cfg(feature = "test-fakes")]
    prompt_evidence_before_write_hook: Mutex<Option<SnapshotWaitHook>>,
    /// 測試交錯：snapshot wait 確認逾時後、呼叫端收回結果前暫停。
    #[cfg(feature = "test-fakes")]
    snapshot_wait_deadline_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(feature = "test-fakes")]
    regex_wait_enter_hook: Mutex<Option<SnapshotWaitEnterHook>>,
    /// 測試交錯：期限已到、deadline snapshot 尚未取得 RX 鎖時暫停。
    #[cfg(feature = "test-fakes")]
    snapshot_wait_before_deadline_snapshot_hook: Mutex<Option<SnapshotWaitDeadlineHook>>,
    /// 測試交錯：timeout 已判定無 human、尚未送第一個救援鍵時暫停。
    #[cfg(feature = "test-fakes")]
    timeout_rescue_decision_hook: Mutex<Option<SnapshotWaitDeadlineHook>>,
    /// 測試交錯：human writer 已建立最終 report、尚未交給 submitter 前暫停。
    #[cfg(feature = "test-fakes")]
    human_tx_report_hook: Mutex<Option<SnapshotWaitDeadlineHook>>,
    /// 測試交錯：actor transition 已產生 HumanTx effect、executor 尚未處理 effect 前暫停。
    #[cfg(feature = "test-fakes")]
    human_tx_before_effect_hook: Mutex<Option<SnapshotWaitEnterHook>>,
    /// 測試交錯：transition 已回傳 effects、實際 HumanTx guard 尚未登記前暫停。
    #[cfg(feature = "test-fakes")]
    dispatch_before_guard_registration_hook: Mutex<Option<SnapshotWaitEnterHook>>,
    /// 測試觀察：timeout 已開始取得救援判讀線性化點。
    #[cfg(feature = "test-fakes")]
    timeout_rescue_attempt_hook: Mutex<Option<SnapshotWaitEnterHook>>,
    /// 測試觀察：timeout 已讀取完整 human tuple、即將離開 dispatch gate。
    #[cfg(feature = "test-fakes")]
    timeout_rescue_read_hook: Mutex<Option<SnapshotWaitEnterHook>>,
    /// 測試交錯：timeout 已辨識 human TX、即將回傳 CompletionUncertain 前暫停。
    #[cfg(feature = "test-fakes")]
    human_timeout_decision_hook: Mutex<Option<SnapshotWaitEnterHook>>,
    /// 測試交錯：human pump 在取件前與取件後分別暫停。
    #[cfg(feature = "test-fakes")]
    human_pump_before_take_hook: Mutex<Option<SnapshotWaitDeadlineHook>>,
    #[cfg(feature = "test-fakes")]
    human_pump_after_take_hook: Mutex<Option<SnapshotWaitDeadlineHook>>,
    /// 測試觀察：human pump 已開始 submit、正等待 rescue gate 或 writer queue。
    #[cfg(feature = "test-fakes")]
    human_submit_attempts: AtomicU64,
    /// 測試觀察：human job 已成功進入 pump channel 的數量。
    #[cfg(feature = "test-fakes")]
    human_pump_submissions: AtomicU64,
}

struct RxReaderDrain {
    epoch: u64,
    requests: Sender<Sender<bool>>,
    requests_rx: Receiver<Sender<bool>>,
    waker: Arc<dyn IoWaker>,
}

#[derive(Default)]
struct SecretEchoWindow {
    armed: Option<ArmedSecretEcho>,
    released: VecDeque<ReleasedSecretByte>,
    /// 手動密碼 RX 窗口只保留固定大小的狀態，不保存密碼內容。
    human_input_open: bool,
    human_input_written: bool,
    human_writes_in_flight: usize,
    human_rx_newlines_pending: u32,
    human_rx_newline_can_end: bool,
    human_rx_resync_extra_newline: bool,
    human_window_deadline: Option<u64>,
    /// 避免 read 開始後才建立的新窗口被舊的讀空結果結算。
    human_window_generation: u64,
    human_last_rx_cr: bool,
    /// writer 尚未回報時已讀到的 RX 行尾數；只供 completion prompt 候選定位。
    human_rx_early_newlines: u32,
    /// 等待 prompt regex 判定的行，或已命中 prompt 後用來檢查尾隨空白；不進任何外部 sink。
    human_prompt_candidate: Vec<u8>,
    human_prompt_candidate_closed: bool,
    human_prompt_seen: bool,
}

impl SecretEchoWindow {
    /// daemon 或人工送出密碼後，仍在判定或遮罩回顯。
    fn is_open(&self) -> bool {
        self.armed.is_some()
            || !self.released.is_empty()
            || self.human_input_open
            || self.human_writes_in_flight > 0
            || self.human_rx_newlines_pending > 0
    }
}

#[derive(Clone)]
struct HumanSecretMaskState {
    human_input_open: bool,
    human_input_written: bool,
    human_writes_in_flight: usize,
    human_rx_newlines_pending: u32,
    human_rx_newline_can_end: bool,
    human_rx_resync_extra_newline: bool,
    human_window_deadline: Option<u64>,
    human_last_rx_cr: bool,
    human_rx_early_newlines: u32,
    human_prompt_candidate: Vec<u8>,
    human_prompt_candidate_closed: bool,
    human_prompt_seen: bool,
}

impl From<&SecretEchoWindow> for HumanSecretMaskState {
    fn from(window: &SecretEchoWindow) -> Self {
        Self {
            human_input_open: window.human_input_open,
            human_input_written: window.human_input_written,
            human_writes_in_flight: window.human_writes_in_flight,
            human_rx_newlines_pending: window.human_rx_newlines_pending,
            human_rx_newline_can_end: window.human_rx_newline_can_end,
            human_rx_resync_extra_newline: window.human_rx_resync_extra_newline,
            human_window_deadline: window.human_window_deadline,
            human_last_rx_cr: window.human_last_rx_cr,
            human_rx_early_newlines: window.human_rx_early_newlines,
            human_prompt_candidate: window.human_prompt_candidate.clone(),
            human_prompt_candidate_closed: window.human_prompt_candidate_closed,
            human_prompt_seen: window.human_prompt_seen,
        }
    }
}

struct ReleasedSecretByte {
    byte: u8,
}

struct ArmedSecretEcho {
    secret: Vec<u8>,
    pending: Vec<u8>,
    /// 登入 FSM 開始送出 secret 後，逐筆遮罩 RX 才可立即進 WAL。
    tx_started: bool,
    /// secret 送出後是否已看到第一個非 CR/LF 的 RX byte（判定 DUT 是否回顯）。
    post_tx_content_seen: bool,
}

#[derive(Default)]
struct PasswordPromptTracker {
    password_regex: Option<Arc<sw_proto::pyre::PyRegex>>,
    unlock_env: Option<String>,
    pending_bytes: Vec<u8>,
    current_line: String,
    active: bool,
    generation: u64,
    rx_end_generation: u64,
    tx_consumed_generation: u64,
}

impl PasswordPromptTracker {
    fn observe_bytes(&mut self, data: &[u8]) {
        if self.password_regex.is_none() && self.unlock_env.is_none() {
            return;
        }
        let mut slice = data;
        while !slice.is_empty() {
            if let Some(pos) = slice.iter().position(|&b| b == b'\r' || b == b'\n') {
                let part = &slice[..pos];
                if !part.is_empty() {
                    self.append_line_bytes(part);
                }
                self.pending_bytes.clear();
                self.current_line.clear();
                self.active = false;
                self.rx_end_generation = self.rx_end_generation.max(self.generation);
                slice = &slice[pos + 1..];
            } else {
                self.append_line_bytes(slice);
                break;
            }
        }
    }

    fn append_line_bytes(&mut self, bytes: &[u8]) {
        self.pending_bytes.extend_from_slice(bytes);
        loop {
            match std::str::from_utf8(&self.pending_bytes) {
                Ok(s) => {
                    self.current_line.push_str(s);
                    self.pending_bytes.clear();
                    self.trim_line_and_check();
                    break;
                }
                Err(e) => {
                    let valid_up_to = e.valid_up_to();
                    if valid_up_to > 0 {
                        let valid_str = unsafe {
                            std::str::from_utf8_unchecked(&self.pending_bytes[..valid_up_to])
                        };
                        self.current_line.push_str(valid_str);
                        self.pending_bytes.drain(..valid_up_to);
                        self.trim_line_and_check();
                    }
                    if let Some(err_len) = e.error_len() {
                        self.pending_bytes.drain(..err_len);
                        continue;
                    }
                    break;
                }
            }
        }
    }

    fn trim_line_and_check(&mut self) {
        if self.current_line.len() > 4096 {
            let trim = self.current_line.len() - 4096;
            let boundary = self
                .current_line
                .char_indices()
                .find_map(|(i, _)| (i >= trim).then_some(i))
                .unwrap_or(self.current_line.len());
            self.current_line.drain(..boundary);
        }
        self.check_prompt();
    }

    fn check_prompt(&mut self) {
        let uncolored = sw_proto::pycompat::strip_ansi(&self.current_line);
        let profile_match = self.password_regex.as_ref().is_some_and(|re| {
            re.search(&uncolored).is_some() || re.search(&self.current_line).is_some()
        });
        let unlock_match = self.unlock_env.as_deref().is_some_and(|env| {
            if env.is_empty() {
                return false;
            }
            let line = uncolored.trim_end().to_ascii_lowercase();
            let prompt_end = line.ends_with(':') || line.ends_with('?') || line.ends_with('>');
            prompt_end
                && ["password", "passphrase", "unlock"]
                    .iter()
                    .any(|word| line.contains(word))
        });
        let matched = profile_match || unlock_match;
        if matched && !self.active {
            self.generation = self.generation.saturating_add(1);
        }
        self.active |= matched;
    }
}

struct MaskedRxChunk {
    bytes: Vec<u8>,
    rx_window: Vec<u8>,
    wal_ready: bool,
    /// 尚未解決且只在 reader 停止時丟棄的尾端前綴長度。
    unresolved_suffix_len: usize,
    /// C9：這一段到達之前或之後，密碼回顯窗口仍開啟；此時不合併發布。
    secret_open: bool,
}

/// 記錄 secret 啟用時的 RX 起點；遮罩由整個登入流程的 cleanup 結束。
pub struct SecretEchoGuard {
    start_from: u64,
}

impl SecretEchoGuard {
    pub(crate) fn start_from(&self) -> u64 {
        self.start_from
    }
}

impl RxShared {
    pub fn new(max_chars: usize, created_mono: u64) -> Arc<RxShared> {
        Self::new_with_actor_dispatch_gate(max_chars, created_mono, ActorDispatchGate::new())
    }

    /// 僅保存測試台選擇；不改變目前產品的完成判定。
    ///
    /// issue 415：人機仲裁閘門的 Q 與 agent line 命令同源，同一個覆寫也套用到 session 共用的閘門（同一 session 的各
    /// RX 實例由測試台以同一個值設定）。
    #[cfg(feature = "test-fakes")]
    pub fn set_line_quiet_override_for_test(&self, value: Option<u64>) {
        *self.line_quiet_override_ns.lock().unwrap() = value;
        self.actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .line_quiet_override_for_test = value;
    }

    /// issue 415（BC-27）：設定閘門的靜置 Q（session 的 UART 設定經 `line_quiet::product_quiet_ns_for_uart` 算出）。
    pub(crate) fn set_human_gate_line_quiet_ns(&self, quiet_ns: u64) {
        self.actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .line_quiet_ns = quiet_ns;
    }

    /// 供測試台與後續 line 等待策略讀取每實例的覆寫值。
    #[cfg(feature = "test-fakes")]
    pub fn line_quiet_override_for_test(&self) -> Option<u64> {
        *self.line_quiet_override_ns.lock().unwrap()
    }

    #[cfg(feature = "test-fakes")]
    fn observe_snapshot_sleep_for_test(&self, at: Mono, wait_for: Duration) {
        let hook = self.snapshot_wait_sleep_hook.lock().unwrap().take();
        if let Some(hook) = hook {
            hook(at, wait_for);
        }
    }

    /// 設定一次性 RX 視窗發布完成事件。
    #[cfg(feature = "test-fakes")]
    pub fn set_after_line_publication_hook_for_test(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.after_line_publication_hook.lock().unwrap() = hook;
    }

    /// 最近一次期限結算前補檢查積壓批次所用的工作量（單位見 `CandidateScreen::work`）。
    #[cfg(feature = "test-fakes")]
    pub fn line_quiet_deadline_work_for_test(&self) -> u64 {
        self.line_quiet_deadline_work.load(Ordering::Acquire)
    }

    /// 設定單一 session 的靜置測試事件觀察者。
    #[cfg(feature = "test-fakes")]
    pub fn set_line_quiet_hook_for_test(&self, hook: Option<LineQuietHook>) {
        *self.line_quiet_hook.lock().unwrap() = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_line_quiet_before_commit_event_for_test(&self, hook: Option<SnapshotWaitEnterHook>) {
        *self.line_quiet_before_commit_event.lock().unwrap() = hook;
    }

    /// 供後續產品靜置等待策略在各決策點發送測試事件。
    #[cfg(feature = "test-fakes")]
    pub fn emit_line_quiet_event_for_test(&self, event: LineQuietEvent) {
        let hook = self.line_quiet_hook.lock().unwrap().clone();
        if let Some(hook) = hook { hook(event); }
    }

    /// 建立同一 session 的新 epoch RX；actor dispatch 與 timeout 決策沿用 session gate。
    pub fn new_with_actor_dispatch_gate(
        max_chars: usize,
        created_mono: u64,
        actor_dispatch_gate: Arc<ActorDispatchGate>,
    ) -> Arc<RxShared> {
        let rx = Arc::new(RxShared {
            #[cfg(feature = "test-fakes")]
            c6_notifies: AtomicU64::new(0),
            inner: Mutex::new(RxWindow {
                max_chars,
                last_rx_mono: created_mono,
                ..RxWindow::default()
            }),
            #[cfg(feature = "test-fakes")]
            settle_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            #[cfg(feature = "test-fakes")]
            settle_self: std::sync::OnceLock::new(),
            #[cfg(feature = "test-fakes")]
            line_quiet_override_ns: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            line_quiet_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            line_quiet_before_commit_event: Mutex::new(None),
            actor_dispatch_gate: actor_dispatch_gate.clone(),
            changed: RxChanged::new(),
            reader_gate: Mutex::new(RxReaderGate::default()),
            reader_gate_changed: Condvar::new(),
            wakers: Mutex::new(Vec::new()),
            stats_override: AtomicU64::new(u64::MAX),
            received_seq: AtomicU64::new(0),
            hold: crate::rx_hold::RxHold::default(),
            receive_publication: Mutex::new(()),
            capture: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            before_watermark_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            before_op_finished_watermark_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            before_wal_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            reader_snapshot_wait_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            before_receive_sequence_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            before_terminal_snapshot_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            after_terminal_snapshot_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            after_line_publication_hook: Mutex::new(None),
            secret_echo: Mutex::new(SecretEchoWindow::default()),
            secret_echo_revision: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            before_busy_login_hook: Mutex::new(None),
            login_matches: Mutex::new(Vec::new()),
            #[cfg(feature = "test-fakes")]
            cancellable_wait_hook: Mutex::new(None),
            password_prompt: Mutex::new(PasswordPromptTracker::default()),
            reader_drain: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            post_line_drain_wait_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            r2f4_idle_read_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            r2f4_idle_probe_requested: AtomicBool::new(false),
            #[cfg(feature = "test-fakes")]
            r2f4_before_mask_hook: Mutex::new(None),
            run_cancel_gen: AtomicU64::new(0),
            transfer_cancel_gen: AtomicU64::new(0),
            shutdown_waits_cancelled: AtomicBool::new(false),
            aborted_command_op: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            regex_wait_starts: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            regex_wait_checks: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            regex_wait_snapshot_end: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_checks: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_end: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            command_tx_line_origin_unproven_for_test: AtomicBool::new(false),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_match_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_enter_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_sleep_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            clock_wakes_for_test: Mutex::new(Vec::new()),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_evaluated_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_decision_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            line_quiet_batch_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            line_quiet_deadline_work: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_accepted_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            passive_tx_finishes: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            prompt_evidence_before_write_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_deadline_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            regex_wait_enter_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            snapshot_wait_before_deadline_snapshot_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            timeout_rescue_decision_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            human_tx_report_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            human_tx_before_effect_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            dispatch_before_guard_registration_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            timeout_rescue_attempt_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            timeout_rescue_read_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            human_timeout_decision_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            human_pump_before_take_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            human_pump_after_take_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            human_submit_attempts: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            human_pump_submissions: AtomicU64::new(0),
        });
        {
            let mut state = actor_dispatch_gate
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if state.active_rx.as_ref().and_then(Weak::upgrade).is_none() {
                state.active_rx = Some(Arc::downgrade(&rx));
            }
        }
        #[cfg(feature = "test-fakes")]
        let _ = rx.settle_self.set(Arc::downgrade(&rx));
        rx
    }

    /// 測試決定性（二）：RX 等待者在阻塞前停放（只在 test-fakes；目前執行緒沒有綁定單位時是空操作）。
    ///
    /// 必須在持有 gate 狀態與視窗鎖、完成條件檢查之後呼叫：之後的任何狀態變更都會推進世代（[`RxShared::wake_all`]、
    /// gate 的 `notify_changed`）；假時鐘只要比判定時刻 `now` 前進即視為待喚醒（觀察者會戳醒它重新判定），
    /// 不必逐一理解各種期限的計算。
    #[cfg(feature = "test-fakes")]
    fn settle_park(&self, what: &'static str, now: Mono) -> sw_pal::fakes::settle::ParkGuard {
        self.settle_park_seen(what, now, self.settle_seen())
    }

    /// 測試決定性（二）：判定時刻的（RX 世代, gate 世代）；須在持有 gate 狀態與視窗鎖時讀取。
    #[cfg(feature = "test-fakes")]
    fn settle_seen(&self) -> (u64, u64) {
        (
            self.settle_gen.load(Ordering::SeqCst),
            self.actor_dispatch_gate.settle_gen.load(Ordering::SeqCst),
        )
    }

    /// [`RxShared::settle_park`] 的變體：以先前（判定時刻）讀到的世代停放；判定之後、停放之前曾放掉鎖時使用，
    /// 期間的任何變更都會讓停放立即視為待喚醒。
    #[cfg(feature = "test-fakes")]
    fn settle_park_seen(
        &self,
        what: &'static str,
        now: Mono,
        (rx_seen, gate_seen): (u64, u64),
    ) -> sw_pal::fakes::settle::ParkGuard {
        use sw_pal::fakes::settle::{park, ParkSpec};
        let weak = self.settle_self.get().cloned();
        park(
            ParkSpec::new(what)
                .wake_at(now.saturating_add(1))
                .gen(&self.settle_gen, rx_seen)
                .gen(&self.actor_dispatch_gate.settle_gen, gate_seen)
                .poke(move || {
                    // 戳記可能由自推假時鐘的產品執行緒呼叫：只嘗試取鎖，取不到也照常通知；
                    // 漏掉的通知由觀察者下一次掃描再戳。
                    if let Some(rx) = weak.as_ref().and_then(Weak::upgrade) {
                        let _window = rx.inner.try_lock();
                        rx.changed.notify_all();
                        rx.wakers.lock().unwrap_or_else(|e| e.into_inner()).retain(|tx| {
                            !matches!(tx.try_send(()), Err(crossbeam_channel::TrySendError::Disconnected(())))
                        });
                    }
                }),
        )
    }

    /// 測試決定性（二）：reader 進入讀取等待前的附加喚醒條件。
    ///
    /// reader 在被喚醒後處理兩種由「讀取以外」觸發的工作：human 密碼窗口到期（假時鐘期限）與延後交付的
    /// secret echo RX（TX 開始或窗口解除後交付）。兩者存在時，假時鐘到期或 RX 世代前進即視為待喚醒，
    /// 觀察者等 reader 下一次讀取逾時處理完才算靜止。
    #[cfg(feature = "test-fakes")]
    pub(crate) fn reader_settle_hint_for_test(
        &self,
        deferred_rx: bool,
    ) -> Option<sw_pal::fakes::settle::HintGuard> {
        use sw_pal::fakes::settle::{hint, ParkSpec};
        let seen = self.settle_gen.load(Ordering::SeqCst);
        let deadline = {
            let window = self.secret_echo.lock().unwrap_or_else(|error| error.into_inner());
            window.human_window_deadline
                .filter(|_| !window.human_input_open && window.human_writes_in_flight == 0)
        };
        if deadline.is_none() && !deferred_rx {
            return None;
        }
        let mut spec = ParkSpec::new("reader 附加條件").gen(&self.settle_gen, seen);
        if let Some(deadline) = deadline {
            spec = spec.wake_at(deadline);
        }
        let weak = self.settle_self.get().cloned();
        Some(hint(spec.poke(move || {
            if let Some(rx) = weak.as_ref().and_then(Weak::upgrade) {
                rx.wake_reader();
            }
        })))
    }

    #[doc(hidden)]
    pub fn actor_dispatch_gate(&self) -> Arc<ActorDispatchGate> {
        Arc::clone(&self.actor_dispatch_gate)
    }

    /// issue 364／264：目前在途 human 行數、半行、開行 client 與最近一次 human TX 時刻（session 共用 gate）。
    ///
    /// H3(d)：半行正在等 200 ms 判定且 `now` 已滿期時，於此惰性判定（沒有命令等待時不排計時器，下一次需要閘門
    /// 狀態時才判定）。
    pub(crate) fn human_line_snapshot(&self, now: Mono) -> HumanLineSnapshot {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.settle_due_quiet_if_due(&mut human, now) || self.judge_half_line_if_due(&mut human, now) {
            drop(human);
            self.wake_all();
            return self.human_line_snapshot(now);
        }
        // 在途 human 行已結案、而當時正在送出的按鍵還沒回報：視同半行在途。
        let submitting = human
            .raw_human_submit
            .as_ref()
            .and_then(|submit| Some((submit.client.as_ref(), submit.closed.as_ref()?)));
        let settle_due = human
            .half_line
            .settled
            .as_ref()
            .or(submitting.map(|(_, closed)| closed))
            .map(SettledPrompt::due);
        #[cfg(feature = "test-fakes")]
        let gate_ignored = human.half_line_gate_ignored_for_test;
        #[cfg(not(feature = "test-fakes"))]
        let gate_ignored = false;
        let half_line = (human.human_raw_line_open || submitting.is_some()) && !gate_ignored;
        let settling = half_line && human.human_lines == 0;
        // issue 415（G6）：最後一條 human 行在結案觀察中：判定時刻為觀察的到期時刻（尚未發布的 raw 讓到期延後時不排）。
        let observing = observing_last_line(&human);
        let settle_due = if observing {
            line_quiet_due(&human)
        } else {
            settle_due.filter(|_| settling)
        };
        let rejudged_at = human
            .line_quiet_rejudged_at
            .filter(|_| human.human_lines > 0);
        let half_line_settled_at = human.half_line.settled_at.filter(|_| half_line);
        HumanLineSnapshot {
            lines: human.human_lines,
            half_line,
            observing,
            client_id: if human.human_lines > 0 {
                human.human_line_client.clone()
            } else if half_line {
                let submit_client = submitting.and_then(|(client, _)| client);
                human.half_line.client.as_ref().or(submit_client).cloned()
            } else {
                None
            },
            last_human_tx_mono: human.last_human_tx_mono,
            settle_due: settle_due.filter(|due| now < *due),
            settled_at: half_line_settled_at.max(rejudged_at),
        }
    }

    /// issue 415：`now` 已到期的結案觀察在到期時刻結案；沒有到期的觀察時不取 RX window。回傳狀態是否改變。
    fn settle_due_quiet_if_due(&self, human: &mut ActorDispatchGateState, now: Mono) -> bool {
        let due = line_quiet_due(human)
            .into_iter()
            .chain(pending_quiet_due(human))
            .min();
        if due.is_none_or(|due| now < due) {
            return false;
        }
        let active_rx = human.active_rx.as_ref().and_then(Weak::upgrade);
        let mut window = active_rx
            .as_deref()
            .unwrap_or(self)
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let changed = settle_due_quiet_locked(human, &window, now);
        if changed {
            window.revision = window.revision.saturating_add(1);
        }
        changed
    }

    /// issue 415（G8）：連線結束（detach／release／flash／停止）時，結案觀察（human 行、pending_human）一起作廢，不得以
    /// 舊連線的 prompt 在之後結案或結清。BC-22 的 pending_human 本身不變（照舊等之後的 prompt 或逾時取用）。
    pub(crate) fn drop_human_quiet_observations(&self) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        human.line_quiet = None;
        human.line_quiet_rejudged_at = None;
        human.pending_quiet = None;
        sync_quiet_hint(&human);
    }

    /// issue 415（G4、G7）：actor 沒有等待命令時，於事件結尾補判已到期的結案觀察（沒有觀察時只讀一個旗標）。
    pub(crate) fn settle_due_human_quiet(&self, now: Mono) {
        if !self.actor_dispatch_gate.quiet_hint.load(Ordering::Acquire) {
            return;
        }
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.settle_due_quiet_if_due(&mut human, now) {
            drop(human);
            self.wake_all();
        }
    }

    /// D1 性質測試：BC-22 最近一次實際結清時刻（不是輪詢看見狀態的時刻）。
    #[cfg(feature = "test-fakes")]
    pub fn pending_settled_at_for_test(&self) -> Option<Mono> {
        self.actor_dispatch_gate.state.lock().unwrap_or_else(|error| error.into_inner())
            .pending_settled_at_for_test
    }

    /// 測試用（test-fakes，issue 415）：目前的結案觀察（human 行、pending_human）：
    /// （首個足夠候選的發布時刻，最近一批 RX 的到達時刻，到期時刻；候選不足時為 `None`）。
    #[cfg(feature = "test-fakes")]
    pub fn human_gate_quiet_for_test(&self) -> [Option<(Mono, Mono, Option<Mono>)>; 2] {
        let human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let line = human
            .line_quiet
            .as_ref()
            .map(|quiet| (quiet.first_at, quiet.last_rx_at, line_quiet_due(&human)));
        let pending = human
            .pending_quiet
            .as_ref()
            .map(|quiet| (quiet.first_at, quiet.last_rx_at, pending_quiet_due(&human)));
        [line, pending]
    }

    /// 測試用（test-fakes）：目前在途 human 行數（issue 364）。
    #[cfg(feature = "test-fakes")]
    pub fn human_lines_open_for_test(&self) -> usize {
        self.actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .human_lines
    }

    /// 測試用（test-fakes）：把在途 human 行歸零而不動 BC-22 的 pending_human 與半行（模擬 R3 歸零事件，
    /// 讓既有 BC-22 測試在 agent 命令開始前保留 human TX 脈絡）。呼叫端須另送事件讓 actor 重新判定。
    #[cfg(feature = "test-fakes")]
    pub fn zero_human_lines_for_test(&self) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        clear_human_lines_locked(&mut human);
    }

    /// 測試用（test-fakes，issue 264 H7）：閘門忽略目前（與之後）的半行，但保留 BC-22 的 `human_raw_line_open`，
    /// 讓既有 BC-22 測試在半行在途時提交 agent 命令（比照 [`Self::zero_human_lines_for_test`]）。human 行的閘門、
    /// 半行的開啟與結束都不受影響；呼叫端須另送事件讓 actor 重新判定。
    #[cfg(feature = "test-fakes")]
    pub fn ignore_half_line_for_gate_for_test(&self) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        human.half_line_gate_ignored_for_test = true;
    }

    /// issue 364 R3／issue 264 H3(e)：登入／READY 再確認成功、明示 recover、輸入上下文失效、連線世代變更時所有
    /// 在途 human 行歸零，半行同時結束。
    pub(crate) fn clear_human_lines(&self) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        human.unfinished_line_at = None;
        clear_human_lines_locked(&mut human);
        if human.human_raw_line_open {
            end_half_line_locked(&mut human);
            let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            window.revision = window.revision.saturating_add(1);
            drop(window);
            drop(human);
            self.wake_all();
        } else {
            end_half_line_locked(&mut human);
        }
    }

    /// issue 483：每筆 TX 寫入後記錄最後一行是否結束。`opens`：console 與 interactive_send 的位元組才會開出未結束的行。
    pub(crate) fn note_line_tx(&self, epoch: u64, payload: &[u8], confirmed: usize, unknown: bool, opens: bool, now: Mono) {
        let accepted = &payload[..confirmed.min(payload.len())];
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if tx_from_stale_epoch(&human, epoch) {
            return;
        }
        let end = accepted
            .iter()
            .rposition(|byte| is_half_line_clear_byte(*byte) || *byte == CTRL_C);
        let tail = end.map_or(accepted.len(), |index| accepted.len() - index - 1);
        if opens && (unknown || tail > 0) {
            human.unfinished_line_at = Some(now);
        } else if end.is_some() {
            human.unfinished_line_at = None;
        }
    }

    pub(crate) fn unfinished_line_at(&self) -> Option<Mono> {
        self.actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .unfinished_line_at
    }

    /// issue 264 H4：interactive_send（`TxClass::LeaseOwner`）送出前的半行脈絡：RX 邊界（Ctrl-C 之後的 prompt 候選由此
    /// 起算）與 human 位元組的次序。沒有半行在途時為 `None`，之後不必處理。
    pub(crate) fn lease_tx_submit(&self, writer_epoch: u64) -> Option<LeaseTxSubmit> {
        let human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        human.human_raw_line_open.then(|| LeaseTxSubmit {
            writer_epoch,
            boundary: human_boundary_after_submit(self, &human, writer_epoch),
            raw_human_tx_seq: human.raw_human_tx_seq,
        })
    }

    /// issue 264 H4：interactive_send 被接受的位元組只清不開：含 CR、LF 或 Ctrl-U 立即結束半行；含 Ctrl-C 時
    /// 等送出前邊界之後的 prompt 候選（H3(c)），回報前已發布者立即採用。不開 human 行、不開半行、不更新最後一次
    /// human TX。寫入結果不明的位元組不採用（保守維持半行）。送出之後連線世代已變，或 human 又送了位元組時，目前的
    /// 半行與這筆 TX 無關，不處理。
    pub(crate) fn finish_lease_tx(&self, accepted: &[u8], submit: Option<LeaseTxSubmit>) {
        let Some(submit) = submit.filter(|_| !accepted.is_empty()) else {
            return;
        };
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !human.human_raw_line_open
            || human.raw_human_tx_seq != submit.raw_human_tx_seq
            || tx_from_stale_epoch(&human, submit.writer_epoch)
        {
            return;
        }
        if accepted.iter().any(|byte| is_half_line_clear_byte(*byte)) {
            end_half_line_locked(&mut human);
        } else if accepted.contains(&CTRL_C) {
            human.half_line.ctrl_c = Some(submit.boundary);
            human.half_line.ctrl_c_scan = None;
        } else {
            return;
        }
        self.resettle_after_tx_report(human);
    }

    /// issue 264：寫入結果回報時的補判，三條回報路徑共用（[`Self::observe_tx_submit`]、[`Self::finish_human_raw_tx`]、
    /// [`Self::finish_lease_tx`]）。
    ///
    /// UART 接受位元組之後、結果回報之前發布的 RX，結算時還不知道有這筆 TX；在此以現行連線的視窗補做同一套結算，
    /// 不等下一批 RX。在途 human 行同樣補看（結果不明的 Enter 到回報時才開行，邊界卻在更早的位置）；此時不知道 prompt
    /// 的確切發布時刻，以最近一次 RX 的時刻代替，只會多等、不會提早。200 ms 的判定由下一次取用閘門狀態時處理。
    ///
    /// 鎖序為 gate state → prompt regex → RX window，呼叫端不得持有 RX window；結束時釋放 gate state 並喚醒等待者。
    fn resettle_after_tx_report(&self, mut human: MutexGuard<'_, ActorDispatchGateState>) {
        let prompt_regex = self.actor_dispatch_gate.prompt_regex();
        let active_rx = human.active_rx.as_ref().and_then(Weak::upgrade);
        let mut window = active_rx
            .as_deref()
            .unwrap_or(self)
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let prompt = prompt_regex.as_deref();
        let epoch = human.active_rx_epoch.unwrap_or(window.watermark.0);
        let rx_at = window.last_rx_mono;
        settle_human_lines_locked(&mut human, &window, prompt, epoch, rx_at, window.line_published_mono);
        settle_due_quiet_locked(&mut human, &window, rx_at);
        settle_half_line_ctrl_c_locked(&mut human, &window, prompt, epoch);
        window.revision = window.revision.saturating_add(1);
        drop(window);
        drop(human);
        self.wake_all();
        if let Some(active_rx) = active_rx {
            if !std::ptr::eq(Arc::as_ptr(&active_rx), self) {
                active_rx.wake_all();
            }
        }
    }

    /// issue 264 H3(d)：滿 200 ms 時判定：prompt 之後重新顯示了文字時半行仍在途（之後只由 H3(a)(b)(c)(e) 結束），
    /// 否則半行結束。沒有到期的判定時不取 RX window。回傳狀態是否改變。
    fn judge_half_line_if_due(&self, human: &mut ActorDispatchGateState, now: Mono) -> bool {
        if !human.human_raw_line_open || human.human_lines > 0 {
            return false;
        }
        let Some(settled) = human
            .half_line
            .settled
            .take_if(|settled| now >= settled.due())
        else {
            return false;
        };
        let active_rx = human.active_rx.as_ref().and_then(Weak::upgrade);
        let mut window = active_rx
            .as_deref()
            .unwrap_or(self)
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if settled
            .redisplayed
            .unwrap_or_else(|| half_line_redisplayed(&window, &settled))
        {
            human.half_line.program_input = false;
            human.half_line.settled_at = Some(settled.due());
        } else {
            end_half_line_locked(human);
        }
        window.revision = window.revision.saturating_add(1);
        true
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_human_prompt_regex_for_test(&self, pattern: &str) {
        self.set_human_prompt_regex(pattern);
    }

    /// 同步更新 session gate 使用的 prompt 身分。鎖序為 gate state → prompt regex → RX window，
    /// 與 RX append／epoch 接管一致，避免 append 以舊 regex 配對已切換的 profile。
    #[cfg(feature = "test-fakes")]
    pub(crate) fn set_human_prompt_regex(&self, pattern: &str) {
        self.replace_human_prompt_regex(|gate| gate.set_prompt_regex(pattern));
    }

    /// 同 [`RxShared::set_human_prompt_regex`]，使用 template 已編譯的 prompt（計畫 C2；不可編譯時呼叫端傳 `(?!)`）。
    pub(crate) fn set_human_prompt_regex_shared(&self, prompt: Arc<PyRegex>) {
        self.replace_human_prompt_regex(|gate| gate.set_prompt_regex_shared(prompt));
    }

    fn replace_human_prompt_regex(&self, set: impl FnOnce(&ActorDispatchGate)) {
        let mut state = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        set(&self.actor_dispatch_gate);
        state.prompt_revision = state.prompt_revision.saturating_add(1);
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.prompt_evidence = None;
        window.prompt_evidence_barrier_offset = window
            .trimmed
            .saturating_add(window.text_chars as u64);
        window.revision = window.revision.saturating_add(1);
        drop(window);
        drop(state);
        self.actor_dispatch_gate.notify_changed();
    }

    /// 將 session gate 的 active window 線性化到已接管的 bridge epoch。
    pub(crate) fn activate_epoch(self: &Arc<Self>, epoch: u64) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        human.active_rx = Some(Arc::downgrade(self));
        human.active_rx_epoch = Some(epoch);
        human.unfinished_line_at = None;
        // R3：連線世代變更時所有在途 human 行歸零；issue 264 H3(e)：半行同時結束。
        clear_human_lines_locked(&mut human);
        end_half_line_locked(&mut human);
        drop_stale_quiet_locked(&mut human, epoch);
        if human.pending_human {
            let (boundary_epoch, boundary_offset) =
                advance_pending_human_boundary(&mut human, epoch, 0);
            human.human_tx_epoch = Some(boundary_epoch);
            human.last_human_tx_rx_offset = boundary_offset;
        }
        let prompt_regex = self.actor_dispatch_gate.prompt_regex();
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let end_offset = window
            .trimmed
            .saturating_add(window.text_chars as u64);
        window.epoch_start = end_offset;
        window.watermark.0 = epoch;
        window.prompt_evidence = None;
        window.prompt_evidence_barrier_offset = end_offset;
        window.revision = window.revision.saturating_add(1);
        let now = window.last_rx_mono;
        let published_at = window.line_published_mono;
        settle_pending_human_locked(&mut human, &window, prompt_regex.as_deref(), epoch, now, published_at);
        settle_due_quiet_locked(&mut human, &window, now);
        drop(window);
        drop(human);
        self.wake_all();
    }

    #[cfg(feature = "test-fakes")]
    pub fn activate_epoch_for_test(self: &Arc<Self>, epoch: u64) {
        self.activate_epoch(epoch);
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.test_epoch_override = Some(epoch);
    }

    /// human line submit 的在途 guard；實際成功排入 TX writer 後才更新 submit 起點計數。
    #[doc(hidden)]
    pub fn begin_human_submit(self: &Arc<Self>) -> HumanInFlightGuard {
        #[cfg(feature = "test-fakes")]
        self.human_submit_attempts.fetch_add(1, Ordering::AcqRel);
        self.register_human_in_flight();
        self.new_human_in_flight_guard(false)
    }

    /// actor 只為 transition 實際產生的每個 HumanTx effect 建立 guard。
    #[doc(hidden)]
    pub fn begin_human_tx_effect(self: &Arc<Self>) -> HumanInFlightGuard {
        self.register_human_in_flight();
        self.new_human_in_flight_guard(false)
    }

    /// 對 writer enqueue 與 timeout rescue 決策互斥。計數只在 enqueue 成功後更新；guard 已提供
    /// 在途訊號，故 writer 可在計數更新前開始處理而不會被誤判為無 human。
    pub(crate) fn with_human_submit_gate<T>(
        &self,
        in_flight: &mut HumanInFlightGuard,
        mut job: T,
        mut try_enqueue: impl FnMut(T) -> Result<(), crate::tx_writer::QueueEnqueueError<T>>,
        mut capacity_generation: impl FnMut() -> u64,
        mut wait_for_capacity: impl FnMut(u64),
    ) -> Result<(), ()> {
        loop {
            // gate 內只執行非阻塞 try_send。
            let enqueue_guard = self.actor_dispatch_gate.enter_human_enqueue();
            let observed_capacity = capacity_generation();
            match try_enqueue(job) {
                Ok(()) => {
                    in_flight.mark_human_submit_started();
                    drop(enqueue_guard);
                    return Ok(());
                }
                Err(crate::tx_writer::QueueEnqueueError::Full(returned)) => {
                    job = *returned;
                    drop(enqueue_guard);
                    // 等待 writer 容量時不持有救援 gate 或 dispatch gate。
                    wait_for_capacity(observed_capacity);
                }
                Err(crate::tx_writer::QueueEnqueueError::Disconnected) => {
                    drop(enqueue_guard);
                    return Err(());
                }
            }
        }
    }

    fn register_human_in_flight(&self) {
        self.actor_dispatch_gate.note_human_in_flight(1);
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.revision = window.revision.saturating_add(1);
        drop(window);
        self.wake_all();
    }

    fn unregister_human_in_flight(&self) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        human.human_in_flight = human.human_in_flight.saturating_sub(1);
        let prompt_regex = self.actor_dispatch_gate.prompt_regex();
        let active_rx = human.active_rx.as_ref().and_then(Weak::upgrade);
        let active_window = active_rx.as_deref().unwrap_or(self);
        let mut window = active_window
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        window.revision = window.revision.saturating_add(1);
        let now = window.last_rx_mono;
        let epoch = human.active_rx_epoch.unwrap_or(window.watermark.0);
        let published_at = window.line_published_mono;
        settle_pending_human_locked(
            &mut human,
            &window,
            prompt_regex.as_deref(),
            epoch,
            now,
            published_at,
        );
        settle_due_quiet_locked(&mut human, &window, now);
        drop(window);
        drop(human);
        self.wake_all();
        if let Some(active_rx) = active_rx {
            if !std::ptr::eq(Arc::as_ptr(&active_rx), self) {
                active_rx.wake_all();
            }
        }
    }

    fn register_human_submit_start(&self) {
        self.actor_dispatch_gate.note_human_submit_start();
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.revision = window.revision.saturating_add(1);
        drop(window);
        self.wake_all();
    }

    fn new_human_in_flight_guard(self: &Arc<Self>, submit_started: bool) -> HumanInFlightGuard {
        HumanInFlightGuard {
            rx: Arc::clone(self),
            submit_started,
        }
    }

    /// Timeout 決策與第一個救援鍵排入 writer 之間，阻止新的 human submit 起點插入。
    pub(crate) fn begin_timeout_rescue(
        self: &Arc<Self>,
        command_start_count: u64,
        command_human_generation: u64,
    ) -> (HumanSubmitRescueGuard, bool) {
        #[cfg(feature = "test-fakes")]
        self.timeout_rescue_attempt_hook_for_test();
        // 等待 dispatch 或 human enqueue 前先發布 timeout 意圖；後續 human producer 必須讓此決策先選定結果。
        let dispatch_guard = self.actor_dispatch_gate.enter_timeout_decision();
        // 全 session human counters 與目前 RX 的 submit pending 在 gate → RX 鎖序中一次讀取。
        let state = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let human_submit_seen = state.human_submit_start_count > command_start_count
            || state.human_in_flight > 0
            || window.tx_submit_pending
            || state.human_tx_generation > command_human_generation;
        drop(window);
        drop(state);
        let rescue_guard = if human_submit_seen {
            HumanSubmitRescueGuard { gate: Arc::clone(&self.actor_dispatch_gate), active: false }
        } else {
            self.actor_dispatch_gate.reserve_rescue()
        };
        drop(dispatch_guard);
        #[cfg(feature = "test-fakes")]
        self.timeout_rescue_read_hook_for_test();
        (rescue_guard, human_submit_seen)
    }

    /// 決定 echo timeout 是否走 human partial；穩定的舊 pending 只在此決策點消耗一次。
    pub(crate) fn begin_timeout_decision(
        self: &Arc<Self>,
        command_start_count: u64,
        command_human_before: HumanTxState,
        pending_human_before: bool,
        mono_ns: Mono,
    ) -> (HumanSubmitRescueGuard, bool) {
        #[cfg(feature = "test-fakes")]
        self.timeout_rescue_attempt_hook_for_test();
        let dispatch_guard = self.actor_dispatch_gate.enter_timeout_decision();
        let mut state = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let active_rx = state.active_rx.as_ref().and_then(Weak::upgrade);
        let active_window_rx = active_rx.as_deref().unwrap_or(self);
        let mut window = active_window_rx
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // issue 415（G4）：決策前先結清已到期的 pending_human 觀察（事件時間為到期時刻）。
        settle_due_quiet_locked(&mut state, &window, mono_ns);
        let current_boundary = state
            .pending_human_epoch
            .zip(state.pending_human_rx_offset);
        let start_boundary = command_human_before
            .epoch
            .map(|epoch| (epoch, command_human_before.rx_offset));
        let no_new_boundary = state.human_tx_generation == command_human_before.generation
            && current_boundary == start_boundary;
        let human_submit_seen = state.human_submit_start_count > command_start_count
            || state.human_in_flight > 0
            || window.tx_submit_pending
            || state.human_tx_generation > command_human_before.generation;
        let mut pending_consumed = false;
        if pending_human_before
            && state.pending_human
            && state.human_submit_start_count == command_start_count
            && no_new_boundary
            && state.human_in_flight == 0
            && !window.tx_submit_pending
        {
            state.pending_human = false;
            state.pending_human_epoch = None;
            state.pending_human_rx_offset = None;
            state.pending_quiet = None;
            sync_quiet_hint(&state);
            push_human_state_event(&mut state, mono_ns, HumanStateEventKind::TimeoutConsumed);
            window.revision = window.revision.saturating_add(1);
            pending_consumed = true;
        }
        drop(window);
        let rescue_guard = if pending_human_before || human_submit_seen {
            HumanSubmitRescueGuard {
                gate: Arc::clone(&self.actor_dispatch_gate),
                active: false,
            }
        } else {
            state.rescue_pending = state.rescue_pending.saturating_add(1);
            HumanSubmitRescueGuard {
                gate: Arc::clone(&self.actor_dispatch_gate),
                active: true,
            }
        };
        drop(state);
        drop(dispatch_guard);
        if pending_consumed {
            active_window_rx.wake_all();
            if !std::ptr::eq(active_window_rx, self.as_ref()) {
                self.wake_all();
            }
        }
        #[cfg(feature = "test-fakes")]
        self.timeout_rescue_read_hook_for_test();
        (rescue_guard, human_submit_seen)
    }

    /// 以正式 timeout 線性化讀取器驗證任一 bridge epoch 的 session 訊號。
    #[cfg(feature = "test-fakes")]
    pub fn timeout_rescue_human_seen_for_test(
        self: &Arc<Self>,
        command_start_count: u64,
        command_human_generation: u64,
    ) -> bool {
        let (rescue_guard, human_seen) =
            self.begin_timeout_rescue(command_start_count, command_human_generation);
        drop(rescue_guard);
        human_seen
    }

    pub(crate) fn human_submit_start_count(&self) -> u64 {
        self.actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .human_submit_start_count
    }

    #[cfg(test)]
    pub(crate) fn tx_submit_pending(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .tx_submit_pending
    }

    #[cfg(feature = "test-fakes")]
    pub fn human_submit_attempts_for_test(&self) -> u64 {
        self.human_submit_attempts.load(Ordering::Acquire)
    }

    #[cfg(feature = "test-fakes")]
    pub fn human_submit_start_count_for_test(&self) -> u64 {
        self.actor_dispatch_gate.human_signals().0
    }

    #[cfg(feature = "test-fakes")]
    pub fn human_in_flight_for_test(&self) -> usize {
        self.actor_dispatch_gate.human_signals().1
    }

    #[cfg(feature = "test-fakes")]
    pub fn human_pump_submissions_for_test(&self) -> u64 {
        self.human_pump_submissions.load(Ordering::Acquire)
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_human_pump_before_take_hook_for_test(
        &self,
        hook: Option<SnapshotWaitDeadlineHook>,
    ) {
        *self
            .human_pump_before_take_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_human_pump_after_take_hook_for_test(
        &self,
        hook: Option<SnapshotWaitDeadlineHook>,
    ) {
        *self
            .human_pump_after_take_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub(crate) fn note_human_pump_submission_for_test(&self) {
        self.human_pump_submissions.fetch_add(1, Ordering::AcqRel);
    }

    #[cfg(feature = "test-fakes")]
    pub(crate) fn human_pump_before_take_for_test(&self) {
        if let Some(hook) = self
            .human_pump_before_take_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub(crate) fn human_pump_after_take_for_test(&self) {
        if let Some(hook) = self
            .human_pump_after_take_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn submit_human_job_for_test(
        self: &Arc<Self>,
        tx: &crate::tx_writer::TxWriterHandle,
        job: crate::tx_writer::TxJob,
    ) -> Option<((), HumanInFlightGuard)> {
        let mut guard = self.begin_human_submit();
        self.with_human_submit_gate(
            &mut guard,
            job,
            |job| tx.try_enqueue_job(job),
            || tx.capacity_generation(),
            |generation| tx.wait_for_capacity(generation),
        )
        .ok()
        .map(|()| ((), guard))
    }

    #[cfg(feature = "test-fakes")]
    pub fn timeout_rescue_gate_available_for_test(&self) -> bool {
        let state = self.actor_dispatch_gate.state.lock().unwrap_or_else(|e| e.into_inner());
        !state.human_enqueue_active && state.rescue_pending == 0
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_snapshot_wait_before_deadline_snapshot_hook_for_test(
        &self,
        hook: Option<SnapshotWaitDeadlineHook>,
    ) {
        *self
            .snapshot_wait_before_deadline_snapshot_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_timeout_rescue_decision_hook_for_test(
        &self,
        hook: Option<SnapshotWaitDeadlineHook>,
    ) {
        *self
            .timeout_rescue_decision_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_human_tx_before_effect_hook_for_test(
        &self,
        hook: Option<SnapshotWaitEnterHook>,
    ) {
        *self
            .human_tx_before_effect_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_dispatch_before_guard_registration_hook_for_test(
        &self,
        hook: Option<SnapshotWaitEnterHook>,
    ) {
        *self
            .dispatch_before_guard_registration_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn dispatch_before_guard_registration_hook_for_test(&self) {
        if let Some(hook) = self
            .dispatch_before_guard_registration_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_actor_dispatch_gate_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn(ActorDispatchGateEvent) + Send + Sync>>,
    ) {
        self.actor_dispatch_gate.set_hook(hook);
    }

    #[cfg(feature = "test-fakes")]
    pub fn actor_dispatch_gate_waits_for_test(&self) -> (u64, u64) {
        self.actor_dispatch_gate.waits_for_test()
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_timeout_rescue_attempt_hook_for_test(&self, hook: Option<SnapshotWaitEnterHook>) {
        *self
            .timeout_rescue_attempt_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    fn timeout_rescue_attempt_hook_for_test(&self) {
        if let Some(hook) = self
            .timeout_rescue_attempt_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_timeout_rescue_read_hook_for_test(&self, hook: Option<SnapshotWaitEnterHook>) {
        *self
            .timeout_rescue_read_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    fn timeout_rescue_read_hook_for_test(&self) {
        if let Some(hook) = self
            .timeout_rescue_read_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn human_tx_before_effect_hook_for_test(&self) {
        if let Some(hook) = self
            .human_tx_before_effect_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_human_timeout_decision_hook_for_test(
        &self,
        hook: Option<SnapshotWaitEnterHook>,
    ) {
        *self
            .human_timeout_decision_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn human_timeout_decision_hook_for_test(&self) {
        if let Some(hook) = self
            .human_timeout_decision_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn timeout_rescue_decision_hook_for_test(&self) {
        if let Some(hook) = self
            .timeout_rescue_decision_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_human_tx_report_hook_for_test(&self, hook: Option<SnapshotWaitDeadlineHook>) {
        *self
            .human_tx_report_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub(crate) fn human_tx_report_hook_for_test(&self) {
        if let Some(hook) = self
            .human_tx_report_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn regex_wait_starts_for_test(&self) -> u64 {
        self.regex_wait_starts.load(Ordering::Acquire)
    }

    /// 將 snapshot-based 一般命令完成等待納入既有 prompt waiter 起點屏障。
    #[cfg(feature = "test-fakes")]
    pub fn prompt_completion_wait_started_for_test(&self) {
        self.regex_wait_starts.fetch_add(1, Ordering::AcqRel);
    }

    #[cfg(feature = "test-fakes")]
    pub fn regex_wait_checks_for_test(&self) -> u64 {
        self.regex_wait_checks.load(Ordering::Acquire)
    }

    #[cfg(feature = "test-fakes")]
    pub fn regex_wait_snapshot_end_for_test(&self) -> u64 {
        self.regex_wait_snapshot_end.load(Ordering::Acquire)
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_before_watermark_hook_for_test(&self, hook: Option<BeforeWatermarkHook>) {
        *self
            .before_watermark_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_before_op_finished_watermark_hook_for_test(
        &self,
        hook: Option<BeforeWatermarkHook>,
    ) {
        *self
            .before_op_finished_watermark_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub(crate) fn pause_before_op_finished_watermark_for_test(&self) {
        let hook = self
            .before_op_finished_watermark_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(hook) = hook {
            hook(&[]);
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_before_wal_hook_for_test(&self, hook: Option<BeforeWatermarkHook>) {
        *self
            .before_wal_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_before_receive_sequence_hook_for_test(&self, hook: Option<BeforeWatermarkHook>) {
        *self
            .before_receive_sequence_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_before_terminal_snapshot_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *self
            .before_terminal_snapshot_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_after_terminal_snapshot_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *self
            .after_terminal_snapshot_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn received_sequence_for_test(&self) -> u64 {
        self.received_seq.load(Ordering::SeqCst)
    }

    pub(crate) fn lock_receive_publication(&self) -> RxPublicationGuard<'_> {
        RxPublicationGuard {
            rx: self,
            _publication: self
                .receive_publication
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        }
    }

    pub(crate) fn terminal_receive_snapshot(&self) -> TerminalReceiveSnapshot {
        #[cfg(feature = "test-fakes")]
        {
            let hook = self
                .before_terminal_snapshot_hook
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(hook) = hook {
                hook();
            }
        }

        // 只記終態時 reader 已發出的最後接收序號；last_seq 由 capture 收錄 RX 時更新。
        let receive_seq = self.received_seq.load(Ordering::SeqCst);
        let snapshot = TerminalReceiveSnapshot { receive_seq };
        self.pause_after_terminal_snapshot_for_test();
        snapshot
    }

    pub(crate) fn observe_received_sequence(&self, seq: u64) {
        self.received_seq.fetch_max(seq, Ordering::SeqCst);
    }

    #[cfg(feature = "test-fakes")]
    pub fn reader_finalize_waiting_for_test(&self) -> bool {
        let gate = self
            .reader_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        gate.finalizing && gate.in_flight > 0
    }

    #[cfg(feature = "test-fakes")]
    pub fn reader_finalize_pending_for_test(&self) -> bool {
        self.reader_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .finalize_pending
    }

    #[cfg(feature = "test-fakes")]
    pub fn wait_for_reader_idle_for_test(&self, timeout: Duration) -> bool {
        self.with_reader_quiescent_for_test(timeout, |_| ()).is_some()
    }

    #[cfg(feature = "test-fakes")]
    pub fn wait_for_reader_finalize_for_test(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut gate = self
            .reader_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while gate.finalizing {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, result) = self
                .reader_gate_changed
                .wait_timeout(gate, remaining)
                .unwrap_or_else(|error| error.into_inner());
            gate = next;
            if result.timed_out() && gate.finalizing {
                return false;
            }
        }
        true
    }

    fn pause_after_wal_before_watermark_for_test(&self, data: &[u8]) {
        #[cfg(feature = "test-fakes")]
        {
            let hook = self
                .before_watermark_hook
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(hook) = hook {
                hook(data);
            }
        }
        #[cfg(not(feature = "test-fakes"))]
        let _ = data;
    }

    fn pause_before_wal_for_test(&self, data: &[u8]) {
        #[cfg(feature = "test-fakes")]
        {
            let hook = self
                .before_wal_hook
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(hook) = hook {
                hook(data);
            }
        }
        #[cfg(not(feature = "test-fakes"))]
        let _ = data;
    }

    fn pause_before_receive_sequence_for_test(&self, data: &[u8]) {
        #[cfg(feature = "test-fakes")]
        {
            let hook = self
                .before_receive_sequence_hook
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(hook) = hook {
                hook(data);
            }
        }
        #[cfg(not(feature = "test-fakes"))]
        let _ = data;
    }

    fn pause_after_terminal_snapshot_for_test(&self) {
        #[cfg(feature = "test-fakes")]
        {
            let hook = self
                .after_terminal_snapshot_hook
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(hook) = hook {
                hook();
            }
        }
    }

    fn begin_reader_read(&self) -> RxReaderInFlight<'_> {
        let mut gate = self
            .reader_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loop {
            let blocked = gate.finalizing;
            #[cfg(feature = "test-fakes")]
            let blocked = blocked || gate.test_idle_waiters > 0;
            if !blocked { break; }
            gate = self
                .reader_gate_changed
                .wait(gate)
                .unwrap_or_else(|error| error.into_inner());
        }
        gate.in_flight = gate.in_flight.saturating_add(1);
        RxReaderInFlight { rx: self }
    }

    fn set_reader_tick_sender(&self, sender: ControlSender) {
        self.reader_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .reader_tick = Some(sender);
    }

    /// reader 有在途 read 時先封住下一筆 read，讓 actor 稍後重試，不在 actor 執行緒等待 I/O。
    pub(crate) fn try_with_reader_quiescent<T>(
        &self,
        f: impl FnOnce((u64, u64)) -> T,
    ) -> Option<T> {
        let mut gate = self
            .reader_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        gate.finalizing = true;
        if gate.in_flight > 0 {
            gate.finalize_pending = true;
            gate.finalize_wake_sent = false;
            drop(gate);
            // 無資料時 read 可永久停放；結算要求本身必須解除在途 read。
            self.wake_reader();
            return None;
        }
        gate.finalize_pending = false;
        gate.finalize_wake_sent = false;
        drop(gate);

        let release_gate = RxReaderFinalizeGate { rx: self };
        let watermark = self.watermark();
        let result = f(watermark);
        drop(release_gate);
        Some(result)
    }

    /// 測試用：產品的封口區是否已結束，下一筆 read 可以開始。
    #[cfg(all(test, feature = "test-fakes"))]
    pub(crate) fn reader_gate_open_for_test(&self) -> bool {
        !self.reader_gate.lock().unwrap_or_else(|error| error.into_inner()).finalizing
    }

    /// 測試用：先封住下一筆 read、喚醒在途 read，再觀察已發布水位；不排程產品 finalize。
    #[cfg(feature = "test-fakes")]
    pub(crate) fn with_reader_quiescent_for_test<T>(
        &self,
        timeout: Duration,
        f: impl FnOnce((u64, u64)) -> T,
    ) -> Option<T> {
        let deadline = Instant::now() + timeout;
        {
            let mut gate = self.reader_gate.lock().unwrap_or_else(|error| error.into_inner());
            gate.test_idle_waiters += 1;
        }
        let pause = RxTestReaderPause { rx: self };
        self.wake_reader();
        let mut gate = self.reader_gate.lock().unwrap_or_else(|error| error.into_inner());
        while gate.in_flight > 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return None; }
            let (next, _) = self.reader_gate_changed.wait_timeout(gate, remaining)
                .unwrap_or_else(|error| error.into_inner());
            gate = next;
        }
        drop(gate);
        let result = f(self.watermark());
        drop(pause);
        Some(result)
    }

    /// 停止 bridge 時解除尚未完成的非阻塞收尾預約，讓 reader 能觀察 stop 並退出。
    pub(crate) fn cancel_pending_reader_finalize(&self) {
        let mut gate = self
            .reader_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        gate.finalizing = false;
        gate.finalize_pending = false;
        gate.finalize_wake_sent = false;
        self.reader_gate_changed.notify_all();
    }

    #[cfg(feature = "test-fakes")]
    pub fn passive_tx_finish_count_for_test(&self) -> u64 {
        self.passive_tx_finishes.load(Ordering::Acquire)
    }

    #[cfg(feature = "test-fakes")]
    pub fn snapshot_wait_progress_for_test(&self) -> (u64, u64) {
        (
            self.snapshot_wait_checks.load(Ordering::Acquire),
            self.snapshot_wait_end.load(Ordering::Acquire),
        )
    }

    #[cfg(feature = "test-fakes")]
    pub fn wait_for_reader_bytes_for_test(&self, expected: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        while window.total_bytes < expected {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, timed_out) = self
                .changed
                .wait_timeout(window, deadline.saturating_duration_since(now))
                .unwrap_or_else(|error| error.into_inner());
            window = next;
            if timed_out.timed_out() && window.total_bytes < expected {
                return false;
            }
        }
        true
    }

    /// issue 383：等待 RX 發布前的單次事件，供測試固定 reader 與 RPC 的先後順序。
    #[cfg(feature = "test-fakes")]
    pub fn set_reader_snapshot_wait_hook_for_test(&self, hook: Option<SnapshotWaitEnterHook>) {
        *self.reader_snapshot_wait_hook.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn wait_for_reader_snapshot_for_test(
        &self,
        expected_total_bytes: u64,
        expected_snapshot_end: u64,
        timeout: Duration,
    ) -> bool {
        let hook = self.reader_snapshot_wait_hook.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(hook) = hook {
            hook();
        }
        let deadline = Instant::now() + timeout;
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            let snapshot_end = window
                .trimmed
                .saturating_add(window.text_chars as u64);
            if window.total_bytes >= expected_total_bytes && snapshot_end >= expected_snapshot_end {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, timed_out) = self
                .changed
                .wait_timeout(window, deadline.saturating_duration_since(now))
                .unwrap_or_else(|error| error.into_inner());
            window = next;
            if timed_out.timed_out() {
                let snapshot_end = window
                    .trimmed
                    .saturating_add(window.text_chars as u64);
                return window.total_bytes >= expected_total_bytes
                    && snapshot_end >= expected_snapshot_end;
            }
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn wait_for_snapshot_wait_progress_for_test(
        &self,
        after_checks: u64,
        expected_end: u64,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            if self.snapshot_wait_checks.load(Ordering::Acquire) > after_checks
                && self.snapshot_wait_end.load(Ordering::Acquire) >= expected_end
            {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, timed_out) = self
                .changed
                .wait_timeout(window, deadline.saturating_duration_since(now))
                .unwrap_or_else(|error| error.into_inner());
            window = next;
            if timed_out.timed_out()
                && (self.snapshot_wait_checks.load(Ordering::Acquire) <= after_checks
                    || self.snapshot_wait_end.load(Ordering::Acquire) < expected_end)
            {
                return false;
            }
        }
    }

    /// 測試觀察者註冊後要求重看目前 snapshot；不依賴週期輪詢。
    #[cfg(feature = "test-fakes")]
    pub fn wake_snapshot_observer_for_test(&self) { self.wake_all(); }

    #[cfg(feature = "test-fakes")]
    pub fn set_snapshot_wait_match_hook_for_test(
        &self,
        hook: Option<SnapshotWaitHook>,
    ) {
        *self
            .snapshot_wait_match_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_snapshot_wait_enter_hook_for_test(
        &self,
        hook: Option<SnapshotWaitEnterHook>,
    ) {
        *self
            .snapshot_wait_enter_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_snapshot_wait_evaluated_hook_for_test(
        &self,
        hook: Option<SnapshotWaitHook>,
    ) {
        *self
            .snapshot_wait_evaluated_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_snapshot_wait_decision_hook_for_test(
        &self,
        hook: Option<SnapshotWaitDecisionHook>,
    ) {
        *self
            .snapshot_wait_decision_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    /// 未滿 Q 的每一批：該批已完成純分類（hook 第一個參數為是否有候選）、尚未提交時呼叫。
    /// 不觸發 decision／evaluated hook、不寫 evidence。產品為 t_c 所做的逐批檢查（BC-30）在本 hook 之前完成；
    /// hook 安裝時每批另行分類，只供觀察。
    #[cfg(feature = "test-fakes")]
    pub fn set_line_quiet_batch_hook_for_test(&self, hook: Option<SnapshotWaitDecisionHook>) {
        *self.line_quiet_batch_hook.lock().unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_snapshot_wait_accepted_hook_for_test(
        &self,
        hook: Option<SnapshotWaitHook>,
    ) {
        *self
            .snapshot_wait_accepted_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_prompt_evidence_before_write_hook_for_test(
        &self,
        hook: Option<SnapshotWaitHook>,
    ) {
        *self
            .prompt_evidence_before_write_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub(crate) fn prompt_evidence_before_write_hook_for_test(&self, snapshot: &RxSnapshot) {
        if let Some(hook) = self
            .prompt_evidence_before_write_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook(snapshot);
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_snapshot_wait_deadline_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *self
            .snapshot_wait_deadline_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_regex_wait_enter_hook_for_test(&self, hook: Option<SnapshotWaitEnterHook>) {
        *self
            .regex_wait_enter_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    pub fn set_password_prompt_matcher(
        &self,
        password_regex: Option<Arc<sw_proto::pyre::PyRegex>>,
        unlock_env: Option<String>,
    ) {
        let mut tracker = self.password_prompt.lock().unwrap_or_else(|e| e.into_inner());
        tracker.password_regex = password_regex;
        tracker.unlock_env = unlock_env;
        tracker.pending_bytes.clear();
        tracker.current_line.clear();
        tracker.active = false;
    }

    pub fn is_password_prompt_active(&self) -> bool {
        self.password_prompt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
    }

    pub fn password_prompt_snapshot(&self) -> (bool, u64) {
        let tracker = self.password_prompt.lock().unwrap_or_else(|e| e.into_inner());
        (tracker.active, tracker.generation)
    }

    pub fn observe_password_prompt_bytes(&self, data: &[u8]) {
        let mut tracker = self.password_prompt.lock().unwrap_or_else(|e| e.into_inner());
        tracker.observe_bytes(data);
    }

    /// P8 Task 5：取消本 bridge 上進行中的檔案傳輸等待（watching_transfers 的 `RunCancel` 轉真）並喚醒等待者。
    /// 不動 login run 的取消世代（P7 SC-30 行為不變）。
    pub fn cancel_transfer_runs(&self) {
        self.transfer_cancel_gen.fetch_add(1, Ordering::AcqRel);
        self.wake_all();
    }

    /// SC-30：取消本 bridge 上所有既存的 login run（其 `RunCancel::is_triggered` 轉真）並喚醒等待者。
    pub fn cancel_login_runs(&self) {
        self.run_cancel_gen.fetch_add(1, Ordering::AcqRel);
        self.wake_all();
    }

    /// issue 468（BC-55）：中止前景命令 `op_id` 的結果等待並喚醒它；只影響這一個 op，不送任何位元組。
    pub(crate) fn abort_command_wait(&self, op_id: u64) {
        self.aborted_command_op.store(op_id, Ordering::Release);
        self.wake_all();
    }

    pub(crate) fn command_wait_aborted(&self, op_id: u64) -> bool {
        self.aborted_command_op.load(Ordering::Acquire) == op_id
    }

    /// issue 297：Phase 1 凍結 Shutdown RX 等待；狀態只會由 false 轉為 true。
    pub fn cancel_shutdown_waits(&self) {
        self.shutdown_waits_cancelled.store(true, Ordering::Release);
        self.wake_all();
    }

    /// P7 Task 10：掛上／卸下 agent log 寫入者（SessionCore 於 log_start／stop／bridge 交接時呼叫）。
    pub fn set_capture(&self, capture: Option<Arc<crate::capture::CaptureObserver>>) {
        *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = capture;
    }

    /// 安裝 reader 專用的 drain request，供人類密碼 TX 前排空 UART。
    /// 測試用：不經 `IoWorker` 直接啟動 reader 時裝上喚醒來源。
    #[cfg(feature = "test-fakes")]
    pub fn install_reader_drain_for_test(&self, epoch: u64, waker: Arc<dyn IoWaker>) {
        self.install_reader_drain(epoch, waker);
    }

    fn install_reader_drain(&self, epoch: u64, waker: Arc<dyn IoWaker>) {
        let (requests, requests_rx) = bounded(1);
        *self.reader_drain.lock().unwrap_or_else(|e| e.into_inner()) = Some(RxReaderDrain {
            epoch,
            requests,
            requests_rx,
            waker,
        });
    }

    fn clear_reader_drain(&self, epoch: u64) {
        let mut drain = self.reader_drain.lock().unwrap_or_else(|e| e.into_inner());
        if drain.as_ref().is_some_and(|current| current.epoch == epoch) {
            *drain = None;
        }
    }

    pub(crate) fn wake_reader(&self) {
        if let Some(drain) = self.reader_drain.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            drain.waker.wake();
        }
    }

    fn reader_wait(&self, now: Mono) -> Option<Duration> {
        let window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = window.human_window_deadline
            .filter(|_| !window.human_input_open && window.human_writes_in_flight == 0)
            .map(|at| Duration::from_nanos(at.saturating_sub(now)));
        match (deadline, sw_pal::clock::idle_safety_interval()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn reader_needs_idle_confirmation(&self, now: Mono) -> bool {
        let window = self.secret_echo.lock().unwrap_or_else(|error| error.into_inner());
        window.human_input_open || window.human_writes_in_flight > 0
            || window.human_window_deadline.is_some_and(|at| now >= at)
    }

    fn take_reader_drain_requests(&self, epoch: u64) -> Vec<Sender<bool>> {
        let requests_rx = self
            .reader_drain
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|drain| drain.epoch == epoch)
            .map(|drain| drain.requests_rx.clone());
        requests_rx
            .map(|receiver| receiver.try_iter().collect())
            .unwrap_or_default()
    }

    fn drain_reader_before_human_secret(&self, epoch: u64, post_line: bool) -> bool {
        let drain = self
            .reader_drain
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|drain| drain.epoch == epoch)
            .map(|drain| (drain.requests.clone(), Arc::clone(&drain.waker)));
        let Some((requests, waker)) = drain else {
            return true;
        };
        let (reply, reply_rx) = bounded(1);
        if requests.try_send(reply).is_err() {
            return false;
        }
        waker.wake();
        if post_line {
            #[cfg(feature = "test-fakes")]
            if let Some(hook) = self
                .post_line_drain_wait_hook
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
            {
                hook();
            }
        }
        reply_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or(false)
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_post_line_drain_wait_hook_for_test(
        &self,
        hook: Option<Box<dyn FnOnce() + Send>>,
    ) {
        *self
            .post_line_drain_wait_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    fn reader_drain_succeeded(&self) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        // 成功排空只恢復行尾結算；待遮行數只能由實際 RX 行尾消耗，空 drain 不能抵掉保護行。
        window.human_rx_newline_can_end = true;
        if window.human_rx_newlines_pending == 0 {
            window.human_window_deadline = None;
        }
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_all();
    }

    /// 從目前 RX 偏移啟用內容遮罩；不依賴 TX 提交或 reader 時序。
    pub fn arm_secret_echo(&self, secret: &[u8]) -> SecretEchoGuard {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        let start_from = self.snapshot_len();
        if let Some(mut previous) = window.armed.take() {
            Self::mask_pending(&mut window, &mut previous);
            previous.secret.fill(0);
        }
        if !secret.is_empty() {
            window.armed = Some(ArmedSecretEcho {
                secret: secret.to_vec(),
                pending: Vec::with_capacity(secret.len().saturating_sub(1)),
                tx_started: false,
                post_tx_content_seen: false,
            });
        }
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_reader();
        self.wake_all();
        SecretEchoGuard { start_from }
    }

    /// Secret 尚未送往 UART 時，不把仍可能是 secret 前綴的 RX 列寫入 WAL。
    pub(crate) fn begin_secret_echo_tx(&self) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(armed) = window.armed.as_mut() {
            armed.tx_started = true;
        }
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_reader();
        self.wake_all();
    }

    /// 登入 FSM 送出 secret 前記下當時的密碼提示世代，供寫出完成後只消耗這一代。
    pub(crate) fn password_prompt_generation(&self) -> u64 {
        self.password_prompt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation
    }

    /// 登入 FSM 的 secret（含換行）已完整寫出：送出當下的那一代密碼提示已由 daemon 回答，
    /// human 窗口不再沿用這一代。只消耗呼叫端記下的世代；寫出期間 RX 若出現新的密碼提示，
    /// 新的一代照常啟用 human 窗口。
    pub(crate) fn consume_password_prompt_after_secret_tx(&self, generation: u64) {
        let mut tracker = self.password_prompt.lock().unwrap_or_else(|e| e.into_inner());
        tracker.tx_consumed_generation = tracker.tx_consumed_generation.max(generation);
    }

    /// 測試輔助：在呼叫當下拍一次判定，再沿正式 writer 路徑套用。
    #[cfg(test)]
    pub(crate) fn with_human_tx_window<T>(
        &self,
        payload: &[u8],
        clock: &dyn Clock,
        write: impl FnOnce(usize) -> (T, usize, bool),
    ) -> (T, usize, usize) {
        self.with_human_tx_window_snapshot(
            payload,
            0,
            clock,
            self.human_password_window_snapshot(),
            None,
            write,
        )
    }

    pub(crate) fn with_human_tx_window_snapshot<T>(
        &self,
        payload: &[u8],
        epoch: u64,
        clock: &dyn Clock,
        snapshot: HumanTxWindowSnapshot,
        classified_range: Option<HumanSecretRange>,
        write: impl FnOnce(usize) -> (T, usize, bool),
    ) -> (T, usize, usize) {
        let (generation, secret_range, started_window_write) = {
            let generation = snapshot.generation().unwrap_or(0);
            let secret_range = if generation == 0 {
                HumanSecretRange::default()
            } else if let Some(range) = classified_range {
                HumanSecretRange {
                    secret_len: range.secret_len.min(payload.len()),
                    line_end: range.line_end.filter(|end| *end <= payload.len()),
                }
            } else {
                let line_end = payload
                    .iter()
                    .position(|byte| matches!(byte, b'\r' | b'\n'));
                HumanSecretRange {
                    secret_len: line_end.unwrap_or(payload.len()),
                    line_end: line_end.map(|end| end + 1),
                }
            };
            let started_window_write = if secret_range.secret_len > 0 {
                Some(self.begin_human_secret_window_write(epoch))
            } else {
                None
            };
            (generation, secret_range, started_window_write)
        };

        let (result, confirmed, unknown) = write(secret_range.secret_len);
        let confirmed = confirmed.min(payload.len());
        let line_finished = secret_range.line_end.is_some_and(|end| end <= confirmed);
        if let Some(started_new_line) = started_window_write {
            self.finish_human_secret_window_write(
                started_new_line,
                confirmed,
                unknown,
                line_finished,
                clock,
            );
        } else if generation > 0 && line_finished {
            self.finish_human_secret_window_line(clock.mono_ns());
        }
        if generation > 0 && line_finished {
            let mut tracker = self.password_prompt.lock().unwrap_or_else(|e| e.into_inner());
            tracker.tx_consumed_generation = tracker.tx_consumed_generation.max(generation);
        }
        if generation > 0 && line_finished {
            // 先公布輸入換行已寫出的邊界，再要求 reader 排空。DUT 可在 writer 返回前回顯，
            // 這些 RX 仍由窗口遮罩；排空時遇到的第一個 RX 換行則能結束窗口並顯示後續 prompt。
            let _ = self.drain_reader_before_human_secret(epoch, true);
        }
        (result, secret_range.secret_len, confirmed)
    }

    fn begin_human_secret_window_write(&self, epoch: u64) -> bool {
        let needs_drain = !self
            .secret_echo
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .human_input_open;
        let reader_drained = !needs_drain || self.drain_reader_before_human_secret(epoch, false);
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        let started_new_line = !window.human_input_open;
        if started_new_line {
            window.human_window_generation = window.human_window_generation.saturating_add(1);
            window.human_input_written = false;
            window.human_rx_newline_can_end = true;
            window.human_rx_early_newlines = 0;
            window.human_prompt_candidate.clear();
            window.human_prompt_candidate_closed = false;
            window.human_prompt_seen = false;
            if !reader_drained {
                // drain 逾時時仍可能有一行舊 RX；追上前額外遮一行，避免錯把舊行尾當作本次 echo。
                window.human_rx_resync_extra_newline = true;
            }
        }
        window.human_input_open = true;
        window.human_writes_in_flight = window.human_writes_in_flight.saturating_add(1);
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_reader();
        self.wake_all();
        started_new_line
    }

    /// 測試用：人工密碼送出中（回顯窗口開啟）。
    #[cfg(feature = "test-fakes")]
    pub fn open_human_secret_window_for_test(&self, epoch: u64) {
        self.begin_human_secret_window_write(epoch);
    }

    fn finish_human_secret_window_write(
        &self,
        started_new_line: bool,
        confirmed: usize,
        unknown: bool,
        line_finished: bool,
        clock: &dyn Clock,
    ) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        window.human_writes_in_flight = window.human_writes_in_flight.saturating_sub(1);
        window.human_window_generation = window.human_window_generation.saturating_add(1);
        if confirmed > 0 || unknown {
            window.human_input_written = true;
        }
        if line_finished && window.human_writes_in_flight == 0 {
            Self::finish_human_secret_window_line_locked(&mut window, clock.mono_ns());
        } else if started_new_line
            && confirmed == 0
            && !unknown
            && window.human_writes_in_flight == 0
            && !window.human_input_written
        {
            window.human_input_open = false;
            if window.human_rx_newlines_pending == 0 {
                window.human_rx_newline_can_end = false;
                window.human_rx_resync_extra_newline = false;
                window.human_rx_early_newlines = 0;
                window.human_prompt_candidate.clear();
                window.human_prompt_candidate_closed = false;
                window.human_prompt_seen = false;
            }
        }
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_reader();
        self.wake_all();
    }

    fn finish_human_secret_window_line(&self, now_mono_ns: u64) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        if window.human_writes_in_flight == 0 {
            Self::finish_human_secret_window_line_locked(&mut window, now_mono_ns);
        }
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_reader();
        self.wake_all();
    }

    fn finish_human_secret_window_line_locked(window: &mut SecretEchoWindow, now_mono_ns: u64) {
        if !window.human_input_open {
            return;
        }
        window.human_input_open = false;
        window.human_window_generation = window.human_window_generation.saturating_add(1);
        if window.human_prompt_seen {
            // reader 已在 writer 回報前看到完成 prompt；內部窗口已取得結案證據，不再把後續 RX 遮住。
            window.human_rx_newlines_pending = 0;
            window.human_rx_newline_can_end = false;
            window.human_rx_resync_extra_newline = false;
            window.human_window_deadline = None;
            window.human_rx_early_newlines = 0;
            window.human_prompt_candidate.clear();
            window.human_prompt_candidate_closed = false;
            window.human_prompt_seen = false;
        } else if window.human_input_written {
            let pending = 1 + u32::from(window.human_rx_resync_extra_newline);
            window.human_rx_newlines_pending =
                window.human_rx_newlines_pending.saturating_add(pending);
            window.human_window_deadline = Some(now_mono_ns.saturating_add(5_000_000_000));
        }
        window.human_input_written = false;
    }

    fn reset_human_secret_window(window: &mut SecretEchoWindow) {
        window.human_window_generation = window.human_window_generation.saturating_add(1);
        window.human_input_open = false;
        window.human_input_written = false;
        window.human_writes_in_flight = 0;
        window.human_rx_newlines_pending = 0;
        window.human_rx_newline_can_end = false;
        window.human_rx_resync_extra_newline = false;
        window.human_window_deadline = None;
        window.human_last_rx_cr = false;
        window.human_rx_early_newlines = 0;
        window.human_prompt_candidate.clear();
        window.human_prompt_candidate_closed = false;
        window.human_prompt_seen = false;
    }

    fn mask_human_secret_window(
        window: &mut SecretEchoWindow,
        data: &[u8],
        prompt_regex: Option<&PyRegex>,
    ) -> MaskedRxChunk {
        let mut state = HumanSecretMaskState::from(&*window);
        let masked = Self::mask_human_secret_state(&mut state, data, prompt_regex);
        window.human_input_open = state.human_input_open;
        window.human_input_written = state.human_input_written;
        window.human_writes_in_flight = state.human_writes_in_flight;
        window.human_rx_newlines_pending = state.human_rx_newlines_pending;
        window.human_rx_newline_can_end = state.human_rx_newline_can_end;
        window.human_rx_resync_extra_newline = state.human_rx_resync_extra_newline;
        window.human_window_deadline = state.human_window_deadline;
        window.human_last_rx_cr = state.human_last_rx_cr;
        window.human_rx_early_newlines = state.human_rx_early_newlines;
        window.human_prompt_candidate = state.human_prompt_candidate;
        window.human_prompt_candidate_closed = state.human_prompt_candidate_closed;
        window.human_prompt_seen = state.human_prompt_seen;
        masked
    }

    fn mask_human_secret_state(
        state: &mut HumanSecretMaskState,
        data: &[u8],
        prompt_regex: Option<&PyRegex>,
    ) -> MaskedRxChunk {
        const PROMPT_CANDIDATE_MAX: usize = 4096;
        let mut rx_window = Vec::with_capacity(data.len());
        let prompt_candidate_matches = |candidate: &[u8]| {
            std::str::from_utf8(candidate)
                .ok()
                .map(clean_text)
                .is_some_and(|candidate| {
                    prompt_regex.is_some_and(|prompt| {
                        prompt.search(&candidate).is_some_and(|matched| {
                            matched.start == 0 && matched.end == candidate.chars().count()
                        })
                    })
                })
        };
        let mut visible = Vec::with_capacity(data.len());
        for &byte in data {
            match byte {
                b'\r' => {
                    visible.push(byte);
                    state.human_last_rx_cr = true;
                    if state.human_input_open {
                        state.human_rx_early_newlines =
                            state.human_rx_early_newlines.saturating_add(1);
                    }
                    if state.human_rx_newline_can_end && state.human_rx_newlines_pending > 0 {
                        state.human_rx_newlines_pending -= 1;
                        state.human_rx_resync_extra_newline = false;
                        if state.human_rx_newlines_pending == 0 {
                            state.human_window_deadline = None;
                            state.human_rx_newline_can_end = false;
                            state.human_rx_early_newlines = 0;
                            state.human_prompt_candidate_closed = false;
                            state.human_prompt_seen = false;
                        }
                    }
                    if !state.human_prompt_candidate.is_empty()
                        && !state.human_prompt_candidate_closed
                    {
                        rx_window.resize(
                            rx_window
                                .len()
                                .saturating_add(state.human_prompt_candidate.len()),
                            b'*',
                        );
                        state.human_prompt_candidate.clear();
                        state.human_prompt_candidate_closed = true;
                    }
                    state.human_prompt_candidate.clear();
                    if !state.human_prompt_seen {
                        // 非 prompt 行仍完全遮罩，但不阻止後續行成為完成判定候選。
                        state.human_prompt_candidate_closed = false;
                    }
                    rx_window.push(byte);
                }
                b'\n' => {
                    visible.push(byte);
                    if state.human_input_open && !state.human_last_rx_cr {
                        state.human_rx_early_newlines =
                            state.human_rx_early_newlines.saturating_add(1);
                    }
                    if state.human_rx_newline_can_end
                        && !state.human_last_rx_cr
                        && state.human_rx_newlines_pending > 0
                    {
                        state.human_rx_newlines_pending -= 1;
                        state.human_rx_resync_extra_newline = false;
                        if state.human_rx_newlines_pending == 0 {
                            state.human_window_deadline = None;
                            state.human_rx_newline_can_end = false;
                            state.human_rx_early_newlines = 0;
                            state.human_prompt_candidate_closed = false;
                            state.human_prompt_seen = false;
                        }
                    }
                    state.human_last_rx_cr = false;
                    if !state.human_prompt_candidate.is_empty()
                        && !state.human_prompt_candidate_closed
                    {
                        rx_window.resize(
                            rx_window
                                .len()
                                .saturating_add(state.human_prompt_candidate.len()),
                            b'*',
                        );
                        state.human_prompt_candidate.clear();
                        state.human_prompt_candidate_closed = true;
                    }
                    state.human_prompt_candidate.clear();
                    if !state.human_prompt_seen {
                        // 非 prompt 行仍完全遮罩，但不阻止後續行成為完成判定候選。
                        state.human_prompt_candidate_closed = false;
                    }
                    rx_window.push(byte);
                }
                _ => {
                    state.human_last_rx_cr = false;
                    let active = state.human_input_open || state.human_rx_newlines_pending > 0;
                    let candidate_eligible = active
                        && !state.human_prompt_candidate_closed
                        && state.human_rx_early_newlines
                            >= 1 + u32::from(state.human_rx_resync_extra_newline);
                    visible.push(if active { b'*' } else { byte });
                    if candidate_eligible {
                        if state.human_prompt_candidate.len() < PROMPT_CANDIDATE_MAX {
                            state.human_prompt_candidate.push(byte);
                        } else {
                            rx_window.resize(
                                rx_window
                                    .len()
                                    .saturating_add(state.human_prompt_candidate.len()),
                                b'*',
                            );
                            state.human_prompt_candidate.clear();
                            state.human_prompt_candidate_closed = true;
                            rx_window.push(b'*');
                        }

                        let prompt_matched =
                            prompt_candidate_matches(&state.human_prompt_candidate);
                        if prompt_matched {
                            rx_window.extend_from_slice(&state.human_prompt_candidate);
                            state.human_prompt_candidate_closed = true;
                            state.human_prompt_seen = true;
                            if !state.human_input_open {
                                state.human_rx_newlines_pending = 0;
                                state.human_rx_newline_can_end = false;
                                state.human_rx_resync_extra_newline = false;
                                state.human_window_deadline = None;
                                state.human_rx_early_newlines = 0;
                                state.human_prompt_candidate.clear();
                                state.human_prompt_candidate_closed = false;
                                state.human_prompt_seen = false;
                            }
                        } else if state.human_prompt_candidate_closed {
                            // 上限溢位時已以遮罩資料追上 RxWindow。
                        } else {
                            // 候選尚未判定；只保留於 reader 內存，命中後只交給完成判定窗口。
                        }
                    } else {
                        let preserve_prompt_tail = state.human_prompt_seen
                            && !state.human_prompt_candidate.is_empty()
                            && state.human_prompt_candidate.len() < PROMPT_CANDIDATE_MAX
                            && matches!(byte, b' ' | b'\t');
                        let preserve_prompt_tail = if preserve_prompt_tail {
                            state.human_prompt_candidate.push(byte);
                            if prompt_candidate_matches(&state.human_prompt_candidate) {
                                true
                            } else {
                                state.human_prompt_candidate.clear();
                                false
                            }
                        } else {
                            if state.human_prompt_seen {
                                state.human_prompt_candidate.clear();
                            }
                            false
                        };
                        rx_window.push(if active && !preserve_prompt_tail {
                            b'*'
                        } else {
                            byte
                        });
                    }
                }
            }
        }
        MaskedRxChunk {
            rx_window,
            bytes: visible,
            wal_ready: true,
            unresolved_suffix_len: 0,
            secret_open: false,
        }
    }

    fn settle_human_secret_state(
        state: &mut HumanSecretMaskState,
        now_mono_ns: u64,
    ) -> Option<Vec<u8>> {
        if state.human_input_open || state.human_writes_in_flight > 0 {
            return None;
        }
        if !state
            .human_window_deadline
            .is_some_and(|deadline| now_mono_ns >= deadline)
        {
            return None;
        }

        let mut rx_window = Vec::with_capacity(state.human_prompt_candidate.len());
        if !state.human_prompt_seen {
            rx_window.resize(state.human_prompt_candidate.len(), b'*');
        }
        state.human_prompt_candidate.clear();
        state.human_prompt_candidate_closed = true;
        state.human_prompt_seen = false;
        state.human_rx_newlines_pending = 0;
        state.human_rx_newline_can_end = false;
        state.human_rx_resync_extra_newline = false;
        state.human_rx_early_newlines = 0;
        state.human_window_deadline = None;
        Some(rx_window)
    }

    fn human_window_generation(&self) -> u64 {
        self.secret_echo
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .human_window_generation
    }

    fn settle_human_window_if_idle(
        &self,
        read_generation: u64,
        now_mono_ns: u64,
    ) -> Option<MaskedRxChunk> {
        let mut window = self.secret_echo.lock().unwrap_or_else(|error| error.into_inner());
        if window.human_window_generation != read_generation {
            return None;
        }
        let mut state = HumanSecretMaskState::from(&*window);
        let rx_window = Self::settle_human_secret_state(&mut state, now_mono_ns)?;
        window.human_input_open = state.human_input_open;
        window.human_input_written = state.human_input_written;
        window.human_writes_in_flight = state.human_writes_in_flight;
        window.human_rx_newlines_pending = state.human_rx_newlines_pending;
        window.human_rx_newline_can_end = state.human_rx_newline_can_end;
        window.human_rx_resync_extra_newline = state.human_rx_resync_extra_newline;
        window.human_window_deadline = state.human_window_deadline;
        window.human_last_rx_cr = state.human_last_rx_cr;
        window.human_rx_early_newlines = state.human_rx_early_newlines;
        window.human_prompt_candidate = state.human_prompt_candidate;
        window.human_prompt_candidate_closed = state.human_prompt_candidate_closed;
        window.human_prompt_seen = state.human_prompt_seen;
        window.human_window_generation = window.human_window_generation.saturating_add(1);
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_all();
        Some(MaskedRxChunk {
            bytes: Vec::new(),
            rx_window,
            wal_ready: true,
            unresolved_suffix_len: 0,
            secret_open: false,
        })
    }

    pub(crate) fn human_password_window_active(&self) -> bool {
        self.human_password_window_snapshot()
            .generation()
            .is_some()
    }

    pub(crate) fn human_password_window_snapshot(&self) -> HumanTxWindowSnapshot {
        let tracker = self.password_prompt.lock().unwrap_or_else(|e| e.into_inner());
        let active = tracker.generation > tracker.rx_end_generation
            && tracker.generation > tracker.tx_consumed_generation;
        HumanTxWindowSnapshot::new(active.then_some(tracker.generation))
    }

    fn mask_pending(window: &mut SecretEchoWindow, armed: &mut ArmedSecretEcho) {
        let pending_len = armed.pending.len();
        armed.pending.fill(0);
        for _ in 0..pending_len {
            window
                .released
                .push_back(ReleasedSecretByte { byte: b'*' });
        }
        armed.pending.clear();
    }

    /// reader 專用：只發布未構成 secret 的 bytes；已比對前綴若失配或遇行尾一律遮罩，完整命中後停用。
    fn mask_secret_echo(&self, data: &[u8]) -> MaskedRxChunk {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        let open_before = window.is_open();
        let mut immediate = data.to_vec();
        let mut visible = Vec::new();
        let mut rx_window = Vec::new();
        for released in window.released.drain(..) {
            visible.push(released.byte);
            rx_window.push(released.byte);
        }
        let mut index = 0;
        while index < data.len() {
            let byte = data[index];
            let Some(mut armed) = window.armed.take() else {
                visible.extend_from_slice(&data[index..]);
                rx_window.extend_from_slice(&data[index..]);
                break;
            };
            if armed.tx_started && !armed.post_tx_content_seen && !matches!(byte, b'\r' | b'\n') {
                armed.post_tx_content_seen = true;
                if armed.pending.is_empty() && armed.secret.first() != Some(&byte) {
                    // DUT 的回顯只會從 secret 送出後的第一個非換行 RX byte 開始；該 byte 不是 secret 開頭，
                    // 代表 DUT 未回顯，結束內容比對。之前只遇到換行（可能是送出前已緩衝的 CRLF）時不判定。
                    // 否則後續 prompt 中與密碼前綴相同的字元會被遮掉，使 prompt 判定失敗（PR 344 的 P7 黑箱）。
                    armed.secret.fill(0);
                    visible.extend_from_slice(&data[index..]);
                    rx_window.extend_from_slice(&data[index..]);
                    break;
                }
            }

            let mut prior_prefix_len = armed.pending.len();
            armed.pending.push(byte);
            while !armed.secret.starts_with(&armed.pending) {
                let released = armed.pending.remove(0);
                if prior_prefix_len > 0 {
                    prior_prefix_len -= 1;
                    visible.push(b'*');
                    rx_window.push(b'*');
                } else {
                    visible.push(released);
                    rx_window.push(released);
                }
            }
            if !armed.pending.is_empty() {
                // WAL/event/log/console 依實體 read 發布等長遮罩資料；只有 prompt 視窗等待前綴判定。
                immediate[index] = b'*';
            }
            if armed.pending.len() == armed.secret.len() {
                let matched_len = armed.secret.len();
                visible.resize(visible.len().saturating_add(matched_len), b'*');
                rx_window.resize(rx_window.len().saturating_add(matched_len), b'*');
                armed.pending.clear();
                armed.secret.fill(0);
                visible.extend_from_slice(&data[index + 1..]);
                rx_window.extend_from_slice(&data[index + 1..]);
                index = data.len();
                continue;
            }
            window.armed = Some(armed);
            index += 1;
        }

        let prompt_regex = (window.human_input_open || window.human_rx_newlines_pending > 0)
            .then(|| self.actor_dispatch_gate.prompt_regex())
            .flatten();
        let mut immediate_human_state = HumanSecretMaskState::from(&*window);
        immediate = Self::mask_human_secret_state(
            &mut immediate_human_state,
            &immediate,
            prompt_regex.as_deref(),
        )
        .bytes;
        let human_masked = Self::mask_human_secret_window(
            &mut window,
            &visible,
            prompt_regex.as_deref(),
        );
        rx_window = human_masked.rx_window;
        let (wal_ready, unresolved_suffix_len) = window.armed.as_ref().map_or((true, 0), |armed| {
            (
                armed.tx_started || armed.pending.is_empty(),
                armed.pending.len(),
            )
        });

        let secret_open = open_before || window.is_open();
        drop(window);
        if !data.is_empty() {
            self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
            self.wake_all();
        }
        MaskedRxChunk {
            bytes: immediate,
            rx_window,
            wal_ready,
            unresolved_suffix_len,
            secret_open,
        }
    }

    /// guard 結束時未決前綴只以遮罩排出；不依逾時判定或發布原文。
    fn take_ready_secret_echo(&self) -> MaskedRxChunk {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        let wal_ready = window
            .armed
            .as_ref()
            .is_none_or(|armed| armed.tx_started || armed.pending.is_empty());
        if !wal_ready {
            return MaskedRxChunk {
                bytes: Vec::new(),
                rx_window: Vec::new(),
                wal_ready: false,
                unresolved_suffix_len: window
                    .armed
                    .as_ref()
                    .map_or(0, |armed| armed.pending.len()),
                secret_open: false,
            };
        }
        let mut rx_window = Vec::new();
        for released in window.released.drain(..) {
            rx_window.push(released.byte);
        }
        drop(window);
        if !rx_window.is_empty() {
            self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
            self.wake_all();
        }
        MaskedRxChunk {
            bytes: Vec::new(),
            rx_window,
            wal_ready: true,
            unresolved_suffix_len: 0,
            secret_open: false,
        }
    }

    /// reader 停止時捨棄未決前綴並回報明確 RX evidence gap；不得以原文排出。
    fn finish_secret_echo_for_reader_exit(&self) -> (MaskedRxChunk, bool) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        let mut unresolved = false;
        if let Some(mut armed) = window.armed.take() {
            unresolved = !armed.pending.is_empty();
            armed.secret.fill(0);
            armed.pending.clear();
        }
        Self::reset_human_secret_window(&mut window);
        let mut rx_window = Vec::new();
        for released in window.released.drain(..) {
            rx_window.push(released.byte);
        }
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_all();
        (
            MaskedRxChunk {
                bytes: Vec::new(),
                rx_window,
                wal_ready: true,
                unresolved_suffix_len: 0,
                secret_open: false,
            },
            unresolved,
        )
    }

    pub(crate) fn disarm_secret_echo_for_login_end(&self) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut armed) = window.armed.take() {
            Self::mask_pending(&mut window, &mut armed);
            armed.secret.fill(0);
        }
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_reader();
        self.wake_all();
    }

    #[cfg(test)]
    pub(crate) fn issue311_test_mask_secret_echo(&self, data: &[u8]) -> Vec<u8> {
        self.mask_secret_echo(data).bytes
    }

    #[cfg(feature = "test-fakes")]
    pub fn issue311_test_disarm_secret_echo_for_login_end(&self) {
        self.disarm_secret_echo_for_login_end();
    }

    #[cfg(feature = "test-fakes")]
    pub fn issue311_test_pending_secret_echo_len(&self) -> usize {
        self.secret_echo
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .armed
            .as_ref()
            .map_or(0, |armed| armed.pending.len())
    }

    /// r2f4 reader 整合測試：建立「writer 已確認密碼行尾」後的窗口狀態。
    ///
    /// 這只存在於 test-fakes build；測試仍以正式 reader 發布 RX，不能用此方法代替 reader。
    #[cfg(feature = "test-fakes")]
    pub fn r2f4_set_human_window_for_test(
        &self,
        _now_mono_ns: u64,
        deadline_mono_ns: Option<u64>,
        input_open: bool,
        pending_newlines: u32,
    ) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        window.human_input_open = input_open;
        window.human_input_written = input_open || pending_newlines > 0;
        window.human_writes_in_flight = usize::from(input_open);
        window.human_rx_newlines_pending = pending_newlines;
        window.human_rx_newline_can_end = !input_open && pending_newlines > 0;
        window.human_rx_resync_extra_newline = false;
        window.human_window_deadline = deadline_mono_ns;
        window.human_window_generation = window.human_window_generation.saturating_add(1);
        window.human_last_rx_cr = false;
        window.human_rx_early_newlines = 0;
        window.human_prompt_candidate.clear();
        window.human_prompt_candidate_closed = false;
        window.human_prompt_seen = false;
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_reader();
        self.wake_all();
    }

    /// r2f4 交錯測試：在同一窗口中重新設定 idle deadline。
    #[cfg(feature = "test-fakes")]
    pub fn r2f4_set_human_deadline_for_test(&self, _now_mono_ns: u64, deadline_mono_ns: u64) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        window.human_window_deadline = Some(deadline_mono_ns);
        window.human_window_generation = window.human_window_generation.saturating_add(1);
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_reader();
        self.wake_all();
    }

    #[cfg(feature = "test-fakes")]
    pub fn r2f4_set_human_resync_for_test(&self) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        window.human_rx_newline_can_end = false;
        window.human_rx_resync_extra_newline = true;
    }

    /// r2f4 ServiceRig：通知測試主 reader 已處理有效空讀（TimedOut 或 Data(0)）。
    #[cfg(feature = "test-fakes")]
    pub fn r2f4_set_idle_read_hook_for_test(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        let request = hook.is_some();
        *self
            .r2f4_idle_read_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
        self.r2f4_idle_probe_requested.store(request, Ordering::Release);
        // 註冊讀空觀察點本身是控制事件；事件化 reader 不會為測試鉤子週期輪詢。
        self.wake_reader();
    }

    #[cfg(feature = "test-fakes")]
    pub fn r2f4_set_before_mask_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *self
            .r2f4_before_mask_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    fn r2f4_before_mask_for_test(&self) {
        let hook = self
            .r2f4_before_mask_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(hook) = hook {
            hook();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn r2f4_install_reader_drain_for_test(&self, epoch: u64, waker: Arc<dyn IoWaker>) {
        self.install_reader_drain(epoch, waker);
    }

    #[cfg(feature = "test-fakes")]
    pub fn r2f4_request_reader_drain_for_test(&self, epoch: u64, post_line: bool) -> bool {
        self.drain_reader_before_human_secret(epoch, post_line)
    }

    #[cfg(feature = "test-fakes")]
    fn r2f4_observe_idle_read_for_test(&self) {
        self.r2f4_idle_probe_requested.store(false, Ordering::Release);
        let hook = self
            .r2f4_idle_read_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// r2f4 ServiceRig：以實際 writer 完成函式結束測試中的 human line。
    #[cfg(feature = "test-fakes")]
    pub fn r2f4_finish_human_line_for_test(&self, now_mono_ns: u64) {
        let mut window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        window.human_writes_in_flight = 0;
        Self::finish_human_secret_window_line_locked(&mut window, now_mono_ns);
        drop(window);
        self.secret_echo_revision.fetch_add(1, Ordering::AcqRel);
        self.wake_reader();
        self.wake_all();
    }

    #[cfg(feature = "test-fakes")]
    pub fn r2f4_settle_human_idle_for_test(&self, now_mono_ns: u64) -> Option<Vec<u8>> {
        let generation = self.human_window_generation();
        self.settle_human_window_if_idle(generation, now_mono_ns)
            .map(|chunk| chunk.rx_window)
    }

    #[cfg(feature = "test-fakes")]
    pub fn r2f4_human_prompt_seen_for_test(&self) -> bool {
        self.secret_echo
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .human_prompt_seen
    }

    #[cfg(feature = "test-fakes")]
    pub fn r2f4_human_state_for_test(&self) -> (bool, usize, u32, bool) {
        let window = self.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
        (
            window.human_input_open,
            window.human_writes_in_flight,
            window.human_rx_newlines_pending,
            window.human_prompt_seen,
        )
    }

    #[cfg(test)]
    /// 手動 echo 窗口不保存 secret bytes；回報其可變長內容儲存量。
    pub(crate) fn issue311_test_human_secret_echo_storage_len(&self) -> usize {
        0
    }

    /// 喚醒所有 `wait_for_regex_cancellable` 等待者（容量 1、滿則略過；已斷線者移除）。
    fn wake_all(&self) {
        #[cfg(feature = "test-fakes")]
        self.settle_gen.fetch_add(1, Ordering::SeqCst);
        let notified = self.changed.notify_all();
        #[cfg(feature = "test-fakes")]
        if notified { self.c6_notifies.fetch_add(1, Ordering::Relaxed); }
        #[cfg(not(feature = "test-fakes"))]
        let _ = notified;
        let mut wakers = self
            .wakers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        wakers.retain(|tx| {
            !matches!(
                tx.try_send(()),
                Err(crossbeam_channel::TrySendError::Disconnected(()))
            )
        });
    }

    pub fn append(&self, data: &[u8], now: Mono, epoch: u64, rx_seq: u64) {
        self.append_with_time(data, data, data.len(), || now, epoch, rx_seq, true, None, || now, None);
    }

    /// 使用同一 monotonic clock 在 RX 視窗鎖內記錄追加時間與 watermark。
    pub(crate) fn append_with_clock(
        &self,
        data: &[u8],
        clock: &dyn Clock,
        epoch: u64,
        rx_seq: u64,
    ) {
        self.append_with_time(data, data, data.len(), || clock.mono_ns(), epoch, rx_seq, true, None, || clock.mono_ns(), None);
    }

    /// Reader 已於 WAL append 前記錄原始 RX 時，追加一般視窗但不覆寫被動觀測時間。
    pub(crate) fn append_with_clock_after_passive_observation(
        &self,
        data: &[u8],
        clock: &dyn Clock,
        epoch: u64,
        rx_seq: u64,
    ) {
        self.append_with_time(data, data, data.len(), || clock.mono_ns(), epoch, rx_seq, false, None, || clock.mono_ns(), None);
    }

    /// reader 已記錄原始活動並完成遮罩後，將可發布位元組與登入視窗位元組線性化追加。
    /// `publication` 為該筆 raw 的發布在途 token，於同一視窗鎖內結清。
    #[allow(clippy::too_many_arguments)]
    fn append_sanitized_after_passive_observation(
        &self,
        data: &[u8],
        window_data: &[u8],
        received_at: Mono,
        epoch: u64,
        rx_seq: u64,
        wal_seq: Option<u64>,
        clock: &dyn Clock,
        publication: Option<&mut RawPublicationToken>,
    ) {
        self.append_with_time(
            data,
            window_data,
            0,
            || received_at,
            epoch,
            rx_seq,
            false,
            wal_seq,
            || clock.mono_ns(),
            publication,
        );
    }

    /// C9：合併發布的一段寫入視窗；發布時刻記為這一段的到達時間，靜置與飢餓的起算點與逐段發布相同。
    pub(crate) fn append_held(
        &self,
        data: &[u8],
        at: Mono,
        epoch: u64,
        rx_seq: u64,
        wal_seq: u64,
        publication: Option<&mut RawPublicationToken>,
    ) {
        self.append_with_time(
            data,
            data,
            0,
            || at,
            epoch,
            rx_seq,
            false,
            Some(wal_seq),
            || at,
            publication,
        );
    }

    /// 有執行緒正在等 RX 視窗變化。
    pub(crate) fn has_rx_waiters(&self) -> bool {
        self.changed.waiters.load(Ordering::SeqCst) > 0
            || !self.wakers.lock().unwrap_or_else(|error| error.into_inner()).is_empty()
    }

    /// C9：沒有 human 輸入在途、半行、待結清或結案觀察；這些狀態依每段 RX 的時刻結算，期間不合併。
    pub(crate) fn human_gate_idle(&self) -> bool {
        let human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        human.human_in_flight == 0
            && human.rescue_pending == 0
            && human.human_lines == 0
            && !human.human_raw_line_open
            && !human.pending_human
            && human.raw_human_submit.is_none()
            && human.half_line.ctrl_c.is_none()
            && human.half_line.settled.is_none()
            && human.line_quiet.is_none()
            && human.pending_quiet.is_none()
            && human.completion_capture_op_id.is_none()
    }

    /// raw RX 活動統計保留原始 byte 數與到達時間，即使 secret 前綴仍在 matcher 暫存中。
    /// 非空 raw 同時登記一筆發布在途，回傳的 token 須在該筆視窗發布時結清。
    fn record_rx_activity(self: &Arc<Self>, count: usize, now: Mono) -> Option<RawPublicationToken> {
        if count == 0 {
            return None;
        }
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.total_bytes = window.total_bytes.saturating_add(count as u64);
        window.last_rx_mono = now;
        window.note_line_quiet_gap(now);
        window.advance_line_activity(now);
        window.raw_publication_pending = window.raw_publication_pending.saturating_add(1);
        window.prune_rate(now);
        window.rate.push_back((now, count as u64));
        window.cap_rate();
        drop(window);
        self.wake_all();
        Some(RawPublicationToken { rx: Some(Arc::clone(self)) })
    }

    pub(crate) fn line_activity_generation(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|error| error.into_inner()).line_activity_generation
    }

    /// 測試使用同一個 RX 活動世代，驗證決策記錄未引用過期快照。
    #[cfg(feature = "test-fakes")]
    pub fn line_activity_generation_for_test(&self) -> u64 {
        self.line_activity_generation()
    }

    /// h4c6b 採用前重驗：只推進 raw 活動世代；視窗 revision、活動時間、epoch、發布狀態皆不變。
    #[cfg(feature = "test-fakes")]
    pub fn bump_line_activity_generation_only_for_test(&self) {
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.line_activity_generation = window.line_activity_generation.saturating_add(1);
        drop(window);
        self.wake_all();
    }

    /// h4c6b 採用前重驗：只推進視窗 revision；文字、活動世代、epoch 與 evidence 皆不變。
    #[cfg(feature = "test-fakes")]
    pub fn bump_rx_revision_only_for_test(&self) {
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.revision = window.revision.saturating_add(1);
        drop(window);
        self.wake_all();
    }

    /// h4c6b 採用前重驗：只改視窗 watermark 的 epoch；revision、序號、evidence 與 active RX 皆不變。
    /// 產品的 epoch 接管必同時推進 revision，此單欄狀態只用於證明 epoch 本身也被重驗。
    #[cfg(feature = "test-fakes")]
    pub fn set_watermark_epoch_only_for_test(&self, epoch: u64) {
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.watermark.0 = epoch;
        drop(window);
        self.wake_all();
    }

    /// h4c6b 採用前重驗：只推進 profile（prompt）revision；regex、視窗 revision 與 evidence 皆不變。
    /// 產品切換 profile 必同時推進視窗 revision，此單欄狀態只用於證明 profile revision 本身也被重驗。
    #[cfg(feature = "test-fakes")]
    pub fn bump_prompt_revision_only_for_test(&self) {
        let mut state = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.prompt_revision = state.prompt_revision.saturating_add(1);
        drop(state);
        self.actor_dispatch_gate.notify_changed();
        self.wake_all();
    }

    /// h4c6b 採用前重驗：只登記一筆 human 在途（gate 狀態）；視窗 revision、活動世代、epoch 與發布狀態皆不變。
    /// 產品登記 human 在途必同時推進視窗 revision，此單欄狀態只用於證明 human 狀態本身也被重驗。
    /// 回傳的 guard 釋放時走產品的 human 在途結束路徑。
    #[cfg(feature = "test-fakes")]
    pub fn begin_human_in_flight_only_for_test(self: &Arc<Self>) -> HumanInFlightGuard {
        self.actor_dispatch_gate.note_human_in_flight(1);
        self.wake_all();
        self.new_human_in_flight_guard(false)
    }

    /// h4c6b 採用前重驗：建立一筆「raw 已讀到、尚未發布」的在途狀態；不改活動世代、時間與視窗。
    /// 回傳的 guard 釋放時視同該筆發布結束（無可見內容）。
    #[cfg(feature = "test-fakes")]
    pub fn begin_raw_publication_only_for_test(self: &Arc<Self>) -> RawPublicationTestGuard {
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.raw_publication_pending = window.raw_publication_pending.saturating_add(1);
        drop(window);
        self.wake_all();
        RawPublicationTestGuard { rx: Arc::clone(self) }
    }

    /// 測試讀取目前「raw 已讀到、尚未發布」的筆數。
    #[cfg(feature = "test-fakes")]
    pub fn raw_publication_pending_for_test(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .raw_publication_pending
    }

    #[allow(clippy::too_many_arguments)]
    fn append_with_time(
        &self,
        data: &[u8],
        window_data: &[u8],
        raw_activity_count: usize,
        event_time: impl FnOnce() -> Mono,
        epoch: u64,
        rx_seq: u64,
        record_passive_rx: bool,
        wal_seq: Option<u64>,
        publication_time: impl FnOnce() -> Mono,
        publication: Option<&mut RawPublicationToken>,
    ) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let prompt_regex = self.actor_dispatch_gate.prompt_regex();
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        #[cfg(feature = "test-fakes")]
        let epoch = window.test_epoch_override.unwrap_or(epoch);
        if human.active_rx_epoch.is_none()
            && human
                .active_rx
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|active| std::ptr::eq(Arc::as_ptr(&active), self))
        {
            human.active_rx_epoch = Some(epoch);
        }
        let now = event_time();
        let mut line_published_at = now;
        if !data.is_empty() || !window_data.is_empty() {
            let published_at = publication_time();
            line_published_at = published_at;
            // 有在途登記者，到達時已記過無活動時間；讀到與發布之間不算靜置。
            if publication.is_none() {
                window.note_line_quiet_gap(published_at);
            }
            window.advance_line_activity(published_at);
            window.line_published_mono = published_at;
        }
        // 新資料與在途結清在同一視窗鎖內可見，等待者不會看到「已進視窗但仍在途」或反之。
        if let Some(publication) = publication {
            publication.settle_locked(&mut window);
        }
        if raw_activity_count > 0 {
            window.total_bytes = window.total_bytes.saturating_add(raw_activity_count as u64);
            window.last_rx_mono = now;
            window.prune_rate(now);
            window.rate.push_back((now, raw_activity_count as u64));
            window.cap_rate();
        }
        let epoch_changed = window.watermark.0 != epoch;
        if epoch_changed {
            drop_stale_quiet_locked(&mut human, epoch);
        }
        window.watermark = (epoch, rx_seq);
        if let Some(wal_seq) = wal_seq {
            window.last_wal_seq = wal_seq;
        }
        window.revision = window.revision.saturating_add(1);
        if !window_data.is_empty() {
            // issue 415：到期的結案觀察先以到期時刻結案（依追加前的 RX），再定下已期滿的半行判定。
            settle_due_quiet_locked(&mut human, &window, now);
            freeze_due_half_line_judgement_locked(&mut human, &window, now);
            let decoded = decode_utf8_replace_cow(window_data);
            let start_offset = window
                .trimmed
                .saturating_add(window.text_chars as u64);
            if epoch_changed {
                window.epoch_start = start_offset;
            }
            append_human_gate_segments_locked(
                &mut human, &mut window, &decoded, prompt_regex.as_deref(), epoch, now, line_published_at,
            );
            window.push_login_publication(start_offset.saturating_add(decoded.chars().count() as u64));
            if record_passive_rx {
                Self::record_passive_rx_locked(&mut window, now, epoch);
            }
            if window.completion_capture_op_id.is_some()
                && window
                    .completion_deadline
                    .is_none_or(|deadline| now <= deadline)
            {
                let end_offset = start_offset.saturating_add(decoded.chars().count() as u64);
                let watermark = window.watermark;
                let published_at = window.line_published_mono;
                let quiet_before = std::mem::take(&mut window.line_quiet_gap);
                window.push_rx_event(RxEvent {
                    start_offset,
                    end_offset,
                    mono_ns: now,
                    published_at,
                    quiet_before,
                    watermark,
                    wal_seq,
                    text: decoded.into_owned(),
                });
            }
        }
        drop(window);
        drop(human);
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = self.after_line_publication_hook.lock().unwrap().take() {
            hook();
        }
        if !data.is_empty() {
            let capture = self
                .capture
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(capture) = capture {
                capture.write_rx(data);
            }
        }
        self.wake_all();
    }

    /// 原始 reader 已讀到非空 RX：只記錄被動診斷證據，供 WAL／observer 尚未返回時查詢。
    pub(crate) fn observe_passive_rx(&self, now: Mono, epoch: u64) {
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        Self::record_passive_rx_locked(&mut window, now, epoch);
    }

    fn record_passive_rx_locked(window: &mut RxWindow, now: Mono, epoch: u64) {
        if !window.passive_monitoring || window.passive_epoch != Some(epoch) {
            return;
        }
        window.passive_rx_seq = window.passive_rx_seq.saturating_add(1);
        window.passive_last_rx_mono = Some(now);
        window.passive_first_unanswered_tx_mono = None;
    }

    pub fn watermark(&self) -> (u64, u64) {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .watermark
    }

    /// 在阻止 reader 更新 RX watermark 的區段內檢查收尾條件。
    /// 回呼不可再次呼叫 `RxShared` 方法，以免重入同一把鎖。
    pub fn with_watermark<T>(&self, f: impl FnOnce((u64, u64)) -> T) -> T {
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let result = f(window.watermark);
        drop(window);
        result
    }

    pub fn clear(&self) {
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.trimmed = window
            .trimmed
            .saturating_add(window.text_chars as u64);
        window.text.clear();
        window.text_chars = 0;
        window.login_publications.clear();
        window.prompt_evidence = None;
        window.prompt_evidence_barrier_offset = window.trimmed;
        window.clear_rx_events();
        window.revision = window.revision.saturating_add(1);
        drop(window);
        self.wake_all();
    }

    /// READY probe 的獨立 nonce 輸出後、以完整清理尾行確認 prompt；只記錄，不改登入判準。
    pub(crate) fn observe_ready_prompt_evidence(
        &self,
        prompt: &PyRegex,
        probe: &str,
        marker: &str,
        before_probe: &str,
        before_probe_offset: u64,
    ) {
        let state = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let prompt_revision = state.prompt_revision;
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.prompt_evidence = None;
        window.prompt_evidence_barrier_offset = window
            .trimmed
            .saturating_add(window.text_chars as u64);
        let probe_output = (before_probe_offset >= window.trimmed)
            .then(|| window.text_from(before_probe_offset).to_string());
        let Some(probe_output) = probe_output else {
            return;
        };
        if let Some(literal) = ready_prompt_literal_after_marker(
            &probe_output,
            probe,
            marker,
            before_probe,
            prompt,
        ) {
            window.prompt_evidence = Some(PromptEvidence {
                literal,
                watermark: window.watermark,
                prompt_revision,
            });
        }
    }

    pub fn snapshot_len(&self) -> u64 {
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window
            .trimmed
            .saturating_add(window.text_chars as u64)
    }

    /// 這條連線目前已學到的完整提示符。
    pub(crate) fn learned_prompt(&self) -> Option<String> {
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.prompt_evidence.as_ref().map(|evidence| evidence.literal.clone())
    }

    pub fn text_from(&self, from: u64) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .text_from(from)
            .to_string()
    }

    /// issue 326（BC-37 U7 改版 L3）：鎖定期間的解除判斷讀取。同一個視窗鎖下回傳自 `from`（絕對字元 offset）起的文字，
    /// 以及視窗最後一行（可能是還沒換行的半行）的絕對起點；下一塊 RX 從這個起點重新判斷，被切開的一行因此以完整的一行
    /// 判斷。`from` 已被裁掉時自視窗開頭起算。
    pub(crate) fn text_since_last_line(&self, from: u64) -> (String, u64) {
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let text = window.text_from(from);
        let base = from.max(window.trimmed);
        let next = match text.rfind('\n') {
            Some(index) => base.saturating_add(text[..=index].chars().count() as u64),
            None => base,
        };
        (text.to_string(), next)
    }

    /// issue 326（BC-37 U7 改版 L1）：鎖定當下視窗最後一行的絕對起點（之前的歷史行不參與解除判斷）。
    pub(crate) fn last_line_start(&self) -> u64 {
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let head = window
            .text
            .rfind('\n')
            .map_or(0, |index| window.text[..=index].chars().count() as u64);
        window.trimmed.saturating_add(head)
    }

    /// 以同一個 RX 視窗快照取得輸出文字與其最後一筆 WAL 序號。
    pub(crate) fn text_snapshot_from(
        &self,
        from: u64,
        after_wal_seq: u64,
    ) -> (String, Option<u64>) {
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let text = window.text_from(from).to_string();
        let wal_seq = (window.last_wal_seq > after_wal_seq).then_some(window.last_wal_seq);
        (text, wal_seq)
    }

    /// 同一個 RX 視窗鎖下讀取 capture 起點的絕對文字 offset 與 WAL watermark。
    pub(crate) fn capture_cursor(&self) -> (u64, u64) {
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let offset = window
            .trimmed
            .saturating_add(window.text_chars as u64);
        (offset, window.last_wal_seq)
    }

    /// 取得同一個 RX watermark 下的 snapshot；若窗口已修剪會把 `base` 推進到保留資料起點。
    pub fn snapshot_from(&self, from: u64) -> RxSnapshot {
        let human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let active_prompt_regex = self.actor_dispatch_gate.prompt_regex();
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        snapshot_from_window(&window, from, &human, active_prompt_regex)
    }

    #[cfg(feature = "test-fakes")]
    pub fn prompt_evidence_literal_for_test(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .prompt_evidence
            .as_ref()
            .map(|evidence| evidence.literal.clone())
    }

    /// 測試專用：建立明示人工 evidence，不宣稱其來自 READY probe。
    #[cfg(feature = "test-fakes")]
    pub fn inject_prompt_evidence_for_test(&self, literal: &str) {
        assert!(prompt_evidence_literal_is_identifiable(literal));
        let state = self.actor_dispatch_gate.state.lock().unwrap_or_else(|error| error.into_inner());
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.prompt_evidence = Some(PromptEvidence {
            literal: literal.to_string(),
            watermark: window.watermark,
            prompt_revision: state.prompt_revision,
        });
        window.revision = window.revision.saturating_add(1);
        drop(window);
        drop(state);
        self.wake_all();
    }

    #[cfg(feature = "test-fakes")]
    pub fn clear_prompt_evidence_for_test(&self) {
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.prompt_evidence = None;
        window.prompt_evidence_barrier_offset = window
            .trimmed
            .saturating_add(window.text_chars as u64);
        window.revision = window.revision.saturating_add(1);
        drop(window);
        self.wake_all();
    }

    /// 回傳最近可信 human TX 世代、其 TX 前 RX offset 與目前 raw 輸入是否仍是半行。
    pub fn human_tx_state(&self) -> HumanTxState {
        let human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        human_tx_state(&human, window.watermark.0)
    }

    #[cfg(feature = "test-fakes")]
    pub fn last_human_state_event_kind_for_test(&self) -> Option<HumanStateEventKind> {
        self.actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .human_state_events
            .back()
            .map(|event| event.kind)
    }

    /// 測試用（test-fakes，issue 415 G4）：human 狀態事件（事件時間、種類），依記錄順序。
    #[cfg(feature = "test-fakes")]
    pub fn human_state_events_for_test(&self) -> Vec<(Mono, HumanStateEventKind)> {
        self.actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .human_state_events
            .iter()
            .map(|event| (event.mono_ns, event.kind))
            .collect()
    }

    /// 測試控制尚未完成的 submit 窗口；用於重現 OS submit 與 human TX observer 登錄間的交錯。
    #[cfg(feature = "test-fakes")]
    pub fn set_tx_submit_pending_for_test(&self, pending: bool) {
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.tx_submit_pending = pending;
        window.revision = window.revision.saturating_add(1);
        drop(window);
        self.wake_all();
    }

    #[cfg(feature = "test-fakes")]
    pub fn record_human_tx_for_test(self: &Arc<Self>, payload: &[u8], clock: &dyn Clock) {
        let mut submit_guard = self.begin_human_submit();
        submit_guard.mark_human_submit_started();
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let event_mono = clock.mono_ns();
        settle_due_quiet_locked(&mut human, &window, event_mono);
        let epoch = human.active_rx_epoch.unwrap_or(window.watermark.0);
        let rx_offset = window
            .trimmed
            .saturating_add(window.text_chars as u64);
        record_human_tx_locked(&mut human, rx_offset, epoch, event_mono);
        if !payload.is_empty() {
            let submit = raw_human_submit_locked(&human, None, (epoch, rx_offset));
            apply_half_line_bytes_locked(&mut human, payload, None, &submit);
        }
        push_human_state_event(&mut human, event_mono, HumanStateEventKind::TxRegistered);
        window.revision = window.revision.saturating_add(1);
        drop(window);
        drop(human);
        drop(submit_guard);
        self.wake_all();
    }

    /// agent command 邊界於 OS submit 前候選擷取；human TX 邊界則在成功 submit 返回後取 active RX watermark。
    /// WouldBlock／NotSubmitted 不建立 human TX 邊界，也不固定 command 起點，下一次實際提交會重新取 watermark。
    pub(crate) fn observe_tx_submit(
        &self,
        command_op_id: Option<u64>,
        command_boundary_recorded: bool,
        writer_epoch: u64,
        human_payload: Option<(&[u8], bool, usize)>,
        human_line: Option<HumanLineTx<'_>>,
        clock: &dyn Clock,
        submit: &mut dyn FnMut() -> SubmitStep,
    ) -> (SubmitStep, bool) {
        // agent command 的候選起點在 submit 前取值；human 的有效邊界稍後在 submit 成功返回後取值。
        // 此處先發布 submit-pending，隨即釋放鎖再呼叫 OS。human guard／submit-pending 使交錯 RX
        // 不能在 write 結果確定前清除 pending；OS write 可能等待 RX reader，因此不可跨 write closure
        // 持有 gate 或 RX mutex。
        // issue 264 規則 E：以下的接受與 Pending 分支不另外判斷世代。本函式全程在 Fence 鎖內執行（tx writer 的
        // submit gate），而停止舊 bridge 與接手新 bridge 都要先以同一把鎖改掉 `active_epoch`，之後才 `activate_epoch`，
        // 所以送出與登記期間世代不會改變；只有寫入結果可能跨世代回報，由 `finish_*` 判斷。
        // issue 264：raw human 位元組另記下送出當下的 RX 邊界與在途 human 行，供寫入結果回報時套用。
        let raw_human_line = human_line.filter(|_| matches!(human_payload, Some((_, true, _))));
        let candidate_boundary = {
            let mut human = self
                .actor_dispatch_gate
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(line) = raw_human_line {
                human.raw_human_submit = Some(RawHumanSubmit {
                    op_id: line.op_id,
                    boundary: human_boundary_after_submit(self, &human, writer_epoch),
                    lines_in_flight: lines_open_for_tx(&human) > 0,
                    closed: None,
                    client: line.client_id.map(str::to_string),
                });
            }
            let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            // issue 415（G4）：命令邊界的 human 狀態以送出當下為準，已到期的結案觀察先結案。
            settle_due_quiet_locked(&mut human, &window, clock.mono_ns());
            let boundary = command_op_id.filter(|_| !command_boundary_recorded).map(|_| {
                command_boundary(&human, &window)
            });
            // 只有 test-fakes 的邊界反證測試需要修改，正式組態維持不可變。
            #[cfg(feature = "test-fakes")]
            let mut boundary = boundary;
            #[cfg(feature = "test-fakes")]
            if self
                .command_tx_line_origin_unproven_for_test
                .load(Ordering::Acquire)
            {
                if let Some(boundary) = boundary.as_mut() {
                    boundary.line_prefix_before_from = None;
                    boundary.line_prefix_fresh_for_evidence = false;
                }
            }
            window.tx_submit_pending = true;
            window.tx_submit_pending_started_at = Some(clock.mono_ns());
            drop(window);
            boundary
        };
        let mut pending_guard = TxSubmitPendingGuard {
            rx: self,
            clock,
            human_submit: human_payload.is_some(),
            accepted_or_pending: false,
        };
        let step = submit();
        let accepted = matches!(&step, SubmitStep::Accepted(count) if *count > 0);
        let submitted = accepted || matches!(&step, SubmitStep::Pending);
        pending_guard.accepted_or_pending = submitted;
        let mut boundary_recorded = command_boundary_recorded;

        if submitted {
            let mut human = self
                .actor_dispatch_gate
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let human_boundary = human_payload
                .map(|_| human_boundary_after_submit(self, &human, writer_epoch));
            if raw_human_line.is_some() {
                // 前一個半行的 200 ms 判定若已期滿，先判定再套用新的位元組。
                self.judge_half_line_if_due(&mut human, clock.mono_ns());
            }
            {
                let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
                let event_mono = clock.mono_ns();
                // issue 415：登記這筆 TX 之前，已到期的結案觀察先以到期時刻結案（事件依時間排序）。
                settle_due_quiet_locked(&mut human, &window, event_mono);
                if let (Some(op_id), Some(boundary)) = (command_op_id, candidate_boundary) {
                    if !command_boundary_recorded {
                        window.command_tx_boundary = Some((op_id, boundary));
                        boundary_recorded = true;
                        #[cfg(feature = "test-fakes")]
                        self.command_tx_line_origin_unproven_for_test
                            .store(false, Ordering::Release);
                    }
                }
                match (human_payload, &step) {
                    (Some((payload, raw_input, offset)), SubmitStep::Accepted(count)) if *count > 0 => {
                        let start = offset.min(payload.len());
                        let end = start.saturating_add(*count).min(payload.len());
                        if end > start {
                            let (epoch, rx_offset) = human_boundary
                                .expect("human submit 成功返回後應擷取 RX watermark");
                            record_human_tx_locked(
                                &mut human,
                                rx_offset,
                                epoch,
                                event_mono,
                            );
                            if let Some(line) = human_line {
                                note_human_line_bytes_locked(
                                    &mut human,
                                    line,
                                    &payload[start..end],
                                    (epoch, rx_offset),
                                );
                            }
                            if raw_input {
                                let submit =
                                    raw_human_submit_locked(&human, human_line, (epoch, rx_offset));
                                apply_half_line_bytes_locked(
                                    &mut human,
                                    &payload[start..end],
                                    human_line.and_then(|line| line.client_id),
                                    &submit,
                                );
                                if let Some(line) = human_line {
                                    human.half_line.observed = Some((line.op_id, end));
                                }
                            }
                            push_human_state_event(
                                &mut human,
                                event_mono,
                                HumanStateEventKind::TxRegistered,
                            );
                        }
                    }
                    (Some((payload, raw_input, offset)), SubmitStep::Pending) => {
                        let (epoch, rx_offset) = human_boundary
                            .expect("human submit 成功返回後應擷取 RX watermark");
                        record_human_tx_unknown_locked(
                            &mut human,
                            raw_input,
                            human_line.and_then(|line| line.client_id),
                            rx_offset,
                            epoch,
                            event_mono,
                        );
                        if let Some(line) = human_line {
                            // 結果不明視同已接受（fail closed）：其餘 payload 的終止符全部計入。
                            let start = offset.min(payload.len());
                            note_human_line_bytes_locked(
                                &mut human,
                                line,
                                &payload[start..],
                                (epoch, rx_offset),
                            );
                            // 同一筆 TX 自己開了行：其後的位元組是給該行所啟動程式的輸入。
                            let in_flight = lines_open_for_tx(&human) > 0;
                            if let Some(submit) = human
                                .raw_human_submit
                                .as_mut()
                                .filter(|submit| submit.op_id == line.op_id)
                            {
                                submit.lines_in_flight |= in_flight;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if raw_human_line.is_some() {
                // 補判在狀態事件之後：BC-22 的事件紀錄保留這筆 TX 登記當下的半行狀態。
                self.resettle_after_tx_report(human);
            }
        }

        drop(pending_guard);
        (step, boundary_recorded)
    }

    /// TX writer 完成後以確認的 human raw bytes 校正半行；結果不明時保持保守開啟。
    ///
    /// issue 264 規則 E：`writer_epoch` 是送出這筆 TX 的連線世代。已經換成新連線時，在途 human 行、半行與最後一次
    /// human TX 都屬於新連線，這筆回報不改動；BC-22 的事件也保留登記當下的狀態。
    pub(crate) fn finish_human_raw_tx(
        &self,
        writer_epoch: u64,
        payload: &[u8],
        confirmed: usize,
        unknown: bool,
        human_line: Option<HumanLineTx<'_>>,
    ) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if tx_from_stale_epoch(&human, writer_epoch) {
            clear_raw_human_submit_locked(&mut human, human_line);
            return;
        }
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let reported = (
            human.human_tx_epoch.unwrap_or(window.watermark.0),
            human.last_human_tx_rx_offset,
        );
        let mut corrected = false;
        if unknown {
            if let Some(line) = human_line {
                // R1：寫入結果不明視同已接受（fail closed）；尚未計入的 payload 終止符全部計入。
                let counted = human
                    .human_line_job
                    .filter(|job| job.op_id == line.op_id)
                    .map_or(0, |job| job.counted)
                    .min(payload.len());
                note_human_line_bytes_locked(&mut human, line, &payload[counted..], reported);
            }
            open_half_line_unknown_locked(&mut human, human_line.and_then(|line| line.client_id));
            corrected = true;
        } else {
            // 已於 OS submit 觀察點套用的位元組不重複套用（RX 可能已在其間結束半行，H3）。
            let accepted = confirmed.min(payload.len());
            let observed = human_line
                .and_then(|line| {
                    human
                        .half_line
                        .observed
                        .filter(|(op_id, _)| *op_id == line.op_id)
                })
                .map_or(0, |(_, count)| count)
                .min(accepted);
            if accepted > observed {
                let submit = raw_human_submit_locked(&human, human_line, reported);
                apply_half_line_bytes_locked(
                    &mut human,
                    &payload[observed..accepted],
                    human_line.and_then(|line| line.client_id),
                    &submit,
                );
                if let Some(line) = human_line {
                    human.half_line.observed = Some((line.op_id, accepted));
                }
                corrected = true;
            }
        }
        let state = human_tx_state(&human, window.watermark.0);
        if let Some(event) = human.human_state_events.back_mut() {
            if event.state.generation == state.generation {
                // 沒有要更正的位元組時，登記之後才由 RX 結束的半行不改寫登記當下的狀態（BC-22）。
                let raw_line_open = if corrected {
                    state.raw_line_open
                } else {
                    event.state.raw_line_open
                };
                event.state = HumanTxState {
                    raw_line_open,
                    ..state
                };
            }
        }
        clear_raw_human_submit_locked(&mut human, human_line);
        window.revision = window.revision.saturating_add(1);
        drop(window);
        // 補判在狀態事件之後，理由同 `observe_tx_submit`。
        self.resettle_after_tx_report(human);
    }

    /// agent 命令確實送到換行時，該換行已結束由 human 開啟的板端半行。`writer_epoch` 之後已換成新連線時，目前的
    /// 半行是新連線上打的，不清（issue 264 規則 E）。
    pub(crate) fn finish_command_tx(&self, writer_epoch: u64, payload: &[u8], confirmed: usize) {
        let Some(line_end) = payload
            .iter()
            .position(|byte| matches!(*byte, b'\r' | b'\n'))
            .map(|index| index + 1)
        else {
            return;
        };
        if confirmed < line_end {
            return;
        }
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if tx_from_stale_epoch(&human, writer_epoch) {
            return;
        }
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        end_half_line_locked(&mut human);
        window.revision = window.revision.saturating_add(1);
        drop(window);
        drop(human);
        self.wake_all();
    }

    /// 讀取指定 op 的 command TX 邊界；下一筆 agent command 會覆寫此單一在途記錄。
    pub fn command_tx_boundary(&self, op_id: u64) -> Option<CommandTxBoundary> {
        let _human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window
            .command_tx_boundary
            .as_ref()
            .filter(|(recorded_op, _)| *recorded_op == op_id)
            .map(|(_, boundary)| boundary.clone())
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_command_tx_line_origin_unproven_for_test(&self) {
        self.command_tx_line_origin_unproven_for_test
            .store(true, Ordering::Release);
    }

    pub(crate) fn begin_command_completion_observation(&self, op_id: u64) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        human.completion_capture_op_id = Some(op_id);
        human.human_state_events.clear();
        window.clear_rx_events();
        window.completion_capture_op_id = Some(op_id);
        window.completion_deadline = None;
        window.completion_deadline_line_activity = None;
        window.completion_tx_submit_crossed_deadline = false;
        window.line_quiet_gap = 0;
    }

    pub(crate) fn set_command_completion_deadline(&self, op_id: u64, deadline: Mono) {
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if window.completion_capture_op_id != Some(op_id) {
            return;
        }
        window.completion_deadline = Some(deadline);
        window.completion_deadline_line_activity =
            Some((window.line_activity_mono, window.line_activity_generation));
        window.completion_tx_submit_crossed_deadline = false;
        window.rx_events.retain(|event| event.mono_ns <= deadline);
        window.rx_event_chars = window
            .rx_events
            .iter()
            .map(|event| event.text.chars().count())
            .sum();
    }

    pub(crate) fn finish_command_completion_observation(&self, op_id: u64) {
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if human.completion_capture_op_id == Some(op_id) {
            human.completion_capture_op_id = None;
            human.human_state_events.clear();
        }
        if window.completion_capture_op_id == Some(op_id) {
            window.completion_capture_op_id = None;
            window.completion_deadline = None;
            window.completion_deadline_line_activity = None;
            window.completion_tx_submit_crossed_deadline = false;
            window.clear_rx_events();
        }
        if window
            .command_tx_boundary
            .as_ref()
            .is_some_and(|(recorded_op, _)| *recorded_op == op_id)
        {
            window.command_tx_boundary = None;
        }
        drop(window);
        drop(human);
        self.wake_all();
    }

    pub fn tail(&self, max_chars: usize) -> String {
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if max_chars == 0 {
            return window.text.clone();
        }
        let skip = window.text_chars.saturating_sub(max_chars);
        let byte_index = window
            .text
            .char_indices()
            .nth(skip)
            .map_or(window.text.len(), |(index, _)| index);
        window.text[byte_index..].to_string()
    }

    /// P6 增補 #19：Python `text[-n:]`（n>0 尾 n 字元、n==0 全窗、n<0 去掉開頭 |n| 字元）。
    pub fn tail_py(&self, n: i128) -> String {
        if n >= 0 {
            return self.tail(n as usize);
        }
        let text = self.tail(0);
        let skip = n.unsigned_abs().min(usize::MAX as u128) as usize;
        text.chars().skip(skip).collect()
    }

    pub fn rx_stats(&self, now: Mono) -> (u64, u64) {
        let fixed = self.stats_override.load(Ordering::Acquire);
        if fixed != u64::MAX {
            return (fixed, fixed / 10);
        }
        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        window.prune_rate(now);
        let total = window
            .rate
            .iter()
            .fold(0u64, |sum, (_, bytes)| sum.saturating_add(*bytes));
        (total, total / 10)
    }

    pub fn total_bytes(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .total_bytes
    }

    pub fn idle_s(&self, now: Mono) -> f64 {
        let last_rx = self
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .last_rx_mono;
        now.saturating_sub(last_rx) as f64 / 1_000_000_000.0
    }

    pub fn last_rx_mono(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .last_rx_mono
    }

    /// 新 bridge worker 啟動前固定被動診斷 epoch；在 SessionCore 進入監測狀態前不累積證據。
    pub fn start_transport_epoch(&self, epoch: u64) {
        let mut window = self
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        window.passive_epoch = Some(epoch);
        window.passive_monitoring = false;
        window.passive_monitoring_generation = window
            .passive_monitoring_generation
            .saturating_add(1);
        window.reset_passive_evidence();
    }

    /// SessionCore 進入有效 ATTACHED／READY 時啟動目前 epoch；同一 epoch 的重複狀態轉換不清除。
    pub(crate) fn start_transport_monitoring(&self, epoch: u64) {
        let mut window = self
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if window.passive_epoch != Some(epoch) || !window.passive_monitoring {
            window.passive_epoch = Some(epoch);
            window.passive_monitoring_generation = window
                .passive_monitoring_generation
                .saturating_add(1);
            window.passive_monitoring = true;
            window.reset_passive_evidence();
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn start_transport_monitoring_for_test(&self, epoch: u64) {
        self.start_transport_monitoring(epoch);
    }

    /// 離開有效 ATTACHED／READY 時清掉當前 epoch 的全部被動證據並停止後續觀測。
    pub(crate) fn stop_transport_monitoring(&self) {
        let mut window = self
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if window.passive_monitoring {
            window.passive_monitoring_generation = window
                .passive_monitoring_generation
                .saturating_add(1);
        }
        window.passive_monitoring = false;
        window.reset_passive_evidence();
    }

    /// 只在真正交給 writer 且目前已有非空 RX 時建立 TX 開始時的 RX 序號。
    pub(crate) fn begin_passive_tx(&self, epoch: u64) -> Option<PassiveTxStart> {
        let window = self
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        (window.passive_monitoring
            && window.passive_epoch == Some(epoch)
            && window.passive_last_rx_mono.is_some()
            && window.passive_first_unanswered_tx_mono.is_none())
        .then_some(PassiveTxStart {
            epoch,
            monitoring_generation: window.passive_monitoring_generation,
            rx_seq: window.passive_rx_seq,
        })
    }

    /// 寫入已完成後，只有已確認 bytes、結果非 unknown／rejected、期間無 RX，才記首筆 witness。
    pub(crate) fn finish_passive_tx(
        &self,
        started: PassiveTxStart,
        confirmed_bytes: usize,
        unknown: bool,
        rejected: bool,
        completed_mono: Mono,
    ) {
        if confirmed_bytes == 0 || unknown || rejected {
            #[cfg(feature = "test-fakes")]
            self.passive_tx_finishes.fetch_add(1, Ordering::Release);
            return;
        }
        let mut window = self
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if window.passive_monitoring
            && window.passive_epoch == Some(started.epoch)
            && window.passive_monitoring_generation == started.monitoring_generation
            && window.passive_last_rx_mono.is_some()
            && window.passive_rx_seq == started.rx_seq
            && window.passive_first_unanswered_tx_mono.is_none()
        {
            window.passive_first_unanswered_tx_mono = Some(completed_mono);
        }
        drop(window);
        #[cfg(feature = "test-fakes")]
        self.passive_tx_finishes.fetch_add(1, Ordering::Release);
    }

    pub fn passive_transport_snapshot(
        &self,
        epoch: u64,
        now: Mono,
    ) -> Option<crate::transport_stall::PassiveTransportInput> {
        let window = self
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        (window.passive_monitoring && window.passive_epoch == Some(epoch)).then_some(
            crate::transport_stall::PassiveTransportInput {
                last_rx_mono: window.passive_last_rx_mono,
                first_unanswered_tx_mono: window.passive_first_unanswered_tx_mono,
                now,
            },
        )
    }

    pub fn trimmed(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .trimmed
    }

    /// 先訂閱 RX 與 gate，再檢查狀態；容量一的通知保留檢查到停放間發生的變更。
    fn subscribe_rx_events(&self, clock: &dyn Clock) -> (crossbeam_channel::Receiver<()>, sw_pal::clock::ClockChanges) {
        let (tx, rx) = bounded(1);
        self.wakers.lock().unwrap_or_else(|e| e.into_inner()).push(tx.clone());
        self.actor_dispatch_gate.event_wakers.lock().unwrap_or_else(|e| e.into_inner()).push(tx);
        (rx, clock.subscribe_changes())
    }

    fn wait_rx_event<'a>(
        &'a self, window: MutexGuard<'a, RxWindow>, at: Mono, clock: &dyn Clock,
        events: &(crossbeam_channel::Receiver<()>, sw_pal::clock::ClockChanges),
    ) -> MutexGuard<'a, RxWindow> {
        drop(window);
        // 命令只觀察時間，不能使用會自行推進假時鐘的 sleep／wait_until_or_cancel。
        // 時鐘與 RX 均在判定前訂閱；任一事件到來即回上層重新判定 Q／C／D。
        let remaining = Duration::from_nanos(at.saturating_sub(clock.mono_ns()));
        let mut select = crossbeam_channel::Select::new();
        select.recv(&events.0);
        select.recv(&events.1);
        #[cfg(feature = "test-fakes")]
        self.observe_snapshot_sleep_for_test(clock.mono_ns(), remaining);
        let _ = select.ready_timeout(remaining);
        let _ = events.0.try_recv();
        let _clock_changed = events.1.try_recv().is_ok();
        #[cfg(feature = "test-fakes")]
        self.clock_wakes_for_test.lock().unwrap_or_else(|e| e.into_inner()).push(_clock_changed);
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 以 RX／控制事件等待 `re` 命中；逾時回 `None`。
    pub fn wait_for_regex(
        &self,
        re: &PyRegex,
        timeout: Duration,
        clock: &dyn Clock,
    ) -> Option<RxMatch> {
        self.wait_for_regex_from(re, 0, timeout, clock)
    }

    /// 同 `wait_for_regex`，但只比對絕對偏移 `from` 之後的文字。
    pub fn wait_for_regex_from(
        &self,
        re: &PyRegex,
        from: u64,
        timeout: Duration,
        clock: &dyn Clock,
    ) -> Option<RxMatch> {
        self.wait_for_match_from(from, timeout, clock, || false, |text| re.search(text).is_some())
    }

    /// 同 [`Self::wait_for_regex_from`]，但 [`Self::abort_command_wait`] 中止該 op 時立刻回 `None`。
    pub(crate) fn wait_for_command_regex_from(
        &self,
        re: &PyRegex,
        from: u64,
        timeout: Duration,
        clock: &dyn Clock,
        op_id: u64,
    ) -> Option<RxMatch> {
        self.wait_for_match_from(
            from,
            timeout,
            clock,
            || self.command_wait_aborted(op_id),
            |text| re.search(text).is_some(),
        )
    }

    /// 等待 predicate 成功，或依指定期限重建截止水位 snapshot。
    pub fn wait_for_snapshot_from<T>(
        &self,
        from: u64,
        timeout: Duration,
        clock: &dyn Clock,
        matches: impl FnMut(&RxSnapshot) -> Option<T>,
    ) -> SnapshotWaitResult<T> {
        let timeout_ns = timeout.as_nanos().min(u64::MAX as u128) as u64;
        let deadline = clock.mono_ns().saturating_add(timeout_ns);
        let (human_tx_before, watermark_before) = {
            let human = self
                .actor_dispatch_gate
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            (
                human_tx_state(&human, window.watermark.0),
                window.watermark,
            )
        };
        self.wait_for_snapshot_until_from(
            from,
            deadline,
            human_tx_before,
            watermark_before,
            clock,
            matches,
        )
    }

    /// 等待 predicate 到絕對 monotonic deadline；逾時結算依事件時間重建 deadline snapshot。
    pub fn wait_for_snapshot_until_from<T>(
        &self,
        from: u64,
        deadline: Mono,
        human_tx_before: HumanTxState,
        watermark_before: (u64, u64),
        clock: &dyn Clock,
        matches: impl FnMut(&RxSnapshot) -> Option<T>,
    ) -> SnapshotWaitResult<T> {
        self.wait_for_snapshot_until_from_inner(
            from, deadline, human_tx_before, watermark_before, clock, None, matches, no_prompt_evidence,
            op_always_authorized, || false,
        )
    }

    fn current_snapshot(&self, from: u64) -> RxSnapshot {
        let human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let active_prompt_regex = self.actor_dispatch_gate.prompt_regex();
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        snapshot_from_window(&window, from, &human, active_prompt_regex)
    }

    /// agent 命令完成等待：`quiet` 為一般 line 命令的靜置邊界（以完整 TX 後的時間及後續 RX／發布時間
    /// 計算）與飢餓上限（見 [`LineQuietWait`]），其餘入口為 `None`。`matches` 只做純分類；`evidence_of` 取出該判定提議學習的 prompt
    /// 字面，只在採用重驗通過的同一臨界區內寫入，失效判定不學 evidence。`authority` 是採用重驗的第八欄：
    /// 在採用臨界區內（持有 gate／RX 鎖）呼叫，必須非阻塞（見 [`OpAuthority`]）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn wait_for_command_snapshot_until_from<T>(
        &self,
        from: u64,
        deadline: Mono,
        human_tx_before: HumanTxState,
        watermark_before: (u64, u64),
        clock: &dyn Clock,
        quiet: Option<&LineQuietWait<'_>>,
        matches: impl FnMut(&RxSnapshot) -> Option<T>,
        evidence_of: impl Fn(&T) -> Option<&str>,
        authority: impl Fn() -> OpAuthority,
        aborted: impl Fn() -> bool,
    ) -> SnapshotWaitResult<T> {
        self.wait_for_snapshot_until_from_inner(
            from, deadline, human_tx_before, watermark_before, clock, quiet, matches, evidence_of,
            authority, aborted,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn wait_for_snapshot_until_from_inner<T>(
        &self,
        from: u64,
        deadline: Mono,
        human_tx_before: HumanTxState,
        watermark_before: (u64, u64),
        clock: &dyn Clock,
        quiet: Option<&LineQuietWait<'_>>,
        mut matches: impl FnMut(&RxSnapshot) -> Option<T>,
        evidence_of: impl Fn(&T) -> Option<&str>,
        authority: impl Fn() -> OpAuthority,
        aborted: impl Fn() -> bool,
    ) -> SnapshotWaitResult<T> {
        let events = self.subscribe_rx_events(clock);
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = self
            .snapshot_wait_enter_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }

        #[cfg(feature = "test-fakes")]
        let mut armed_due = None;
        #[cfg(feature = "test-fakes")]
        let mut deferred_at = None;
        #[cfg(feature = "test-fakes")]
        let mut no_candidate_revision = None;
        #[cfg(feature = "test-fakes")]
        let mut observed_batch = None;
        #[cfg(feature = "test-fakes")]
        let mut publication_pending_at = None;
        loop {
            // 喚醒來源在迴圈之前已訂閱：旗標先寫入再喚醒，檢查之後才中止也會立刻醒來。
            if aborted() {
                return SnapshotWaitResult::Aborted;
            }
            let mut human = self
                .actor_dispatch_gate
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let active_prompt_regex = self.actor_dispatch_gate.prompt_regex();
            let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            // 同一輪的期限與靜置以同一次時鐘讀數判斷，期限已到就不會再判成「靜置未滿」。
            let now = clock.mono_ns();
            // issue 415（G4）：快照的 human 狀態以本輪時刻為準，已到期的結案觀察先結案。
            settle_due_quiet_locked(&mut human, &window, now);
            if now >= deadline {
                drop(window);
                drop(human);
                break;
            }
            // issue 481：已被新連線取代（gate 的 active_rx 存在且不是自己）是持續成立的條件，舊連線不會再變回現用；
            // 不再判定、不篩批次，停放到中止或期限（喚醒後照上方順序先查中止與期限）。鎖序與其他停放分支相同。
            let replaced = human
                .active_rx
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|active| !std::ptr::eq(active.as_ref(), self));
            if replaced {
                #[cfg(feature = "test-fakes")]
                let _settle = self.settle_park("RxShared 已被取代等待", now);
                drop(human);
                let next = self.wait_rx_event(window, deadline, clock, &events);
                drop(next);
                continue;
            }
            // 先依序檢查完所有已發布的批次，t_c 才能與排程無關；還有批次時不睡眠。
            if let Some(wait) = quiet.filter(|wait| wait.quiet_ns != 0 && !window.tx_submit_pending) {
                let batches = wait.pending_batches(&window, Mono::MAX, SCREEN_BATCHES_PER_ROUND);
                if !batches.is_empty() {
                    let evidence = snapshot_prompt_evidence(&window, window.watermark, human.prompt_revision)
                        .map(|evidence| evidence.literal);
                    drop(window);
                    drop(human);
                    wait.screen_batches(
                        &batches,
                        evidence.as_deref(),
                        SCREEN_WORK_PER_ROUND,
                        || self.current_snapshot(from),
                        &mut matches,
                    );
                    continue;
                }
                let key = CompletionGateKey {
                    human_tx_state: human_tx_state(&human, window.watermark.0),
                    human_in_flight: human.human_in_flight,
                    human_submit_start_count: human.human_submit_start_count,
                    prompt_revision: human.prompt_revision,
                };
                let changed = wait.gate_key.replace(Some(key)).is_some_and(|before| before != key);
                if changed {
                    let mut screen = wait.screen.borrow_mut();
                    screen.recheck_denied();
                    screen.recheck_literal_lines();
                }
                if let Some(latest) = wait.screened.get().filter(|_| changed && wait.candidate().is_none()) {
                    let snapshot = snapshot_from_window(&window, from, &human, active_prompt_regex);
                    drop(window);
                    drop(human);
                    if matches(&snapshot.as_published_at(&latest)).is_some() {
                        wait.candidate.set(Some(latest));
                    }
                    continue;
                }
            }
            let cut = quiet
                .filter(|_| !window.tx_submit_pending)
                .and_then(|wait| Some((wait, wait.literal_cut.get()?)))
                .filter(|(wait, cut)| {
                    let same_epoch = cut.watermark.0 == window.watermark.0;
                    if !same_epoch {
                        wait.reject_literal_line();
                    }
                    same_epoch
                });
            if let Some(wait) = quiet.filter(|_| cut.is_none()) {
                let quiet_ns = wait.quiet_ns;
                let activity = wait.tx_at.max(window.line_activity_mono);
                let due = activity.saturating_add(quiet_ns);
                #[cfg(feature = "test-fakes")]
                if quiet_ns != 0
                    && window.line_activity_generation != wait.initial_generation
                    && armed_due != Some(due)
                {
                    armed_due = Some(due);
                    drop(window);
                    drop(human);
                    self.emit_line_quiet_event_for_test(LineQuietEvent::Armed { at_ns: activity, due_ns: due });
                    continue;
                }
                let cap_at = wait.starvation_due();
                // 靜置未滿時不採用；但第一個合格候選出現後已滿飢餓上限 C 者，改走下方與 Q=0 相同的分類與採用。
                if quiet_ns != 0 && now < due && cap_at.is_none_or(|cap_at| now < cap_at) {
                    #[cfg(feature = "test-fakes")]
                    if observed_batch != Some((window.revision, window.line_activity_generation)) {
                        let hook = self.line_quiet_batch_hook.lock()
                            .unwrap_or_else(|error| error.into_inner()).take();
                        if let Some(hook) = hook {
                            observed_batch = Some((window.revision, window.line_activity_generation));
                            let snapshot = snapshot_from_window(&window, from, &human, active_prompt_regex.clone());
                            drop(window);
                            drop(human);
                            // 該批分類完成、尚未提交：matches 為純分類（evidence 只在採用時寫入），
                            // 未滿 Q 不得提交，故分類結果只交給測試觀察。
                            let classified = matches(&snapshot).is_some();
                            hook(classified, &snapshot);
                            continue;
                        }
                    }
                    #[cfg(feature = "test-fakes")]
                    if armed_due.is_some() && now > activity && deferred_at != Some(now) {
                        deferred_at = Some(now);
                        drop(window);
                        drop(human);
                        self.emit_line_quiet_event_for_test(LineQuietEvent::Deferred { at_ns: now });
                        continue;
                    }
                    // V053-404692d-2：pending 的結清可能早於命令自己的 Q／C。
                    // 已到期但 raw 尚未發布時沿用輪詢，避免以過期時刻空轉。
                    let pending_at = pending_quiet_due(&human).filter(|at| *at > now);
                    let wake_at = deadline.min(due).min(cap_at.unwrap_or(Mono::MAX))
                        .min(pending_at.unwrap_or(Mono::MAX));
                    let wait_for = Duration::from_nanos(wake_at.saturating_sub(now));
                    #[cfg(feature = "test-fakes")]
                    let _settle = self.settle_park("RxShared 靜置等待", now);
                    drop(human);
                    #[cfg(feature = "test-fakes")]
                    self.observe_snapshot_sleep_for_test(now, wait_for);
                    let next = self.wait_rx_event(window, now.saturating_add(wait_for.as_nanos() as u64), clock, &events);
                    drop(next);
                    continue;
                }
            }
            if window.tx_submit_pending {
                let checked_at = clock.mono_ns();
                let remaining = Duration::from_nanos(deadline.saturating_sub(checked_at));
                let wait_for = remaining;
                #[cfg(feature = "test-fakes")]
                let _settle = self.settle_park("RxShared 等 TX 提交結束", checked_at);
                drop(human);
                let next = self.wait_rx_event(window, checked_at.saturating_add(wait_for.as_nanos() as u64), clock, &events);
                drop(next);
                continue;
            }
            let snapshot = snapshot_from_window(&window, from, &human, active_prompt_regex);
            let revision = window.revision;
            let line_activity_generation = window.line_activity_generation;
            drop(window);
            drop(human);
            let snapshot = match &cut {
                Some((_, end)) => RxSnapshot { line_cut: true, ..snapshot.as_published_at(end) },
                None => snapshot,
            };

            let value = matches(&snapshot);
            if value.is_none() {
                if let Some((wait, _)) = cut {
                    wait.reject_literal_line();
                    continue;
                }
            }
            #[cfg(feature = "test-fakes")]
            {
                // 判定已提議學習 evidence、尚未重驗與採用；測試可在此改變狀態以驗證提議不被復活。
                if value.as_ref().is_some_and(|value| evidence_of(value).is_some()) {
                    self.prompt_evidence_before_write_hook_for_test(&snapshot);
                }
                let decision_hook = self
                    .snapshot_wait_decision_hook
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                if let Some(hook) = decision_hook {
                    hook(value.is_some(), &snapshot);
                }
                let evaluated_hook = self
                    .snapshot_wait_evaluated_hook
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                if let Some(hook) = evaluated_hook {
                    hook(&snapshot);
                }
                let _human = self
                    .actor_dispatch_gate
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let _window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
                self.snapshot_wait_end.store(
                    snapshot
                        .base
                        .saturating_add(snapshot.text.chars().count() as u64),
                    Ordering::Release,
                );
                self.snapshot_wait_checks.fetch_add(1, Ordering::AcqRel);
                self.changed.notify_all();
            }
            let human = self
                .actor_dispatch_gate
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            if clock.mono_ns() >= deadline {
                drop(window);
                drop(human);
                break;
            }
            // 採用前重驗（設計 r2f2d6 §2.2）：revision、raw generation、epoch、profile、active RX、human。
            // 截到換行的判定只取決於該換行以前的內容，之後新到或尚未發布的 RX 不影響它（issue 474）；其餘各欄照驗。
            let rx_moved = window.revision != revision
                || (quiet.is_some() && window.line_activity_generation != line_activity_generation)
                || window.revision != snapshot.revision
                || window.watermark != snapshot.watermark;
            let stale_snapshot = (cut.is_none() && rx_moved)
                || window.watermark.0 != snapshot.watermark.0
                || human.prompt_revision != snapshot.prompt_revision
                || human
                    .active_rx
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .is_some_and(|active| !std::ptr::eq(active.as_ref(), self))
                || human_tx_state(&human, window.watermark.0) != snapshot.human_tx_state
                || window.tx_submit_pending != snapshot.tx_submit_pending
                || human.human_submit_start_count != snapshot.human_submit_start_count
                || human.human_in_flight != snapshot.human_in_flight;
            if stale_snapshot {
                drop(window);
                drop(human);
                continue;
            }
            // 發布狀態：仍有已讀到、尚未發布的 raw 時，不得以尚未涵蓋它的舊快照採用；
            // 該筆發布時會推進活動世代並以發布時間重新武裝靜置。
            if value.is_some() && quiet.is_some() && cut.is_none() && window.raw_publication_pending > 0 {
                #[cfg(feature = "test-fakes")]
                {
                    let now = clock.mono_ns();
                    if publication_pending_at != Some(now) {
                        publication_pending_at = Some(now);
                        drop(window);
                        drop(human);
                        self.emit_line_quiet_event_for_test(LineQuietEvent::PublicationPending {
                            at_ns: now,
                        });
                        continue;
                    }
                }
                let checked_at = clock.mono_ns();
                let remaining = Duration::from_nanos(deadline.saturating_sub(checked_at));
                let wait_for = remaining;
                #[cfg(feature = "test-fakes")]
                let _settle = self.settle_park("RxShared 等 RX 發布", checked_at);
                drop(human);
                let next = self.wait_rx_event(window, checked_at.saturating_add(wait_for.as_nanos() as u64), clock, &events);
                drop(next);
                continue;
            }
            // 第八欄：op 是否仍有權採用（BC-22 h4c9）。與其他七欄不同，已中止是永久條件，不能併入
            // `stale_snapshot`（那會 `continue` 空轉、也讓被取消的 op 到不了 Q 結案而卡住前景槽）：
            // 結果照原時機返回，只是不學 evidence、不通知採用，呼叫端不寫決策記號。
            let authorized = if value.is_some() {
                match authority() {
                    OpAuthority::Valid => true,
                    OpAuthority::Revoked => false,
                    OpAuthority::Unknown => {
                        // fence 鎖被 TX 提交持有（鎖序 fence→gate→RX）：放掉鎖稍候重試，期限檢查在迴圈頂。
                        drop(human);
                        let (next, _) = self
                            .changed
                            .wait_timeout(window, Duration::from_millis(1))
                            .unwrap_or_else(|error| error.into_inner());
                        drop(next);
                        continue;
                    }
                }
            } else {
                true
            };
            #[cfg(feature = "test-fakes")]
            let accepted_hook = self
                .snapshot_wait_accepted_hook
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(value) = value {
                // 採用與 evidence 學習在同一臨界區線性化；重驗已確認 revision、watermark、profile 與 active RX。
                if authorized {
                    if let Some(literal) = evidence_of(&value) {
                        store_prompt_evidence_locked(
                            &mut window,
                            literal,
                            snapshot.watermark,
                            snapshot.prompt_revision,
                        );
                    }
                }
                let committed_at = clock.mono_ns();
                // 截到換行者不要求 RX 沒有變動，靜置觀測取採用當下的活動。
                let (activity, generation) = match cut {
                    Some(_) => (window.line_activity_mono, window.line_activity_generation),
                    None => (snapshot.line_activity_mono, snapshot.line_activity_generation),
                };
                let observation = quiet.map(|wait| LineDecisionObservation {
                    quiet_required_ns: wait.quiet_ns,
                    quiet_anchor_mono_ns: wait.tx_at.max(activity),
                    decision_mono_ns: committed_at,
                    rx_activity_generation: generation,
                });
                drop(window);
                drop(human);
                // 測試事件與 hook 只描述「已採用」：已中止的 op 沒有採用，不發 Committed、不呼叫採用 hook。
                #[cfg(feature = "test-fakes")]
                if authorized && quiet.is_some_and(|wait| wait.quiet_ns != 0) {
                    let hook = self.line_quiet_before_commit_event.lock().unwrap().take();
                    if let Some(hook) = hook { hook(); }
                    self.emit_line_quiet_event_for_test(LineQuietEvent::Committed { at_ns: committed_at });
                }
                #[cfg(feature = "test-fakes")]
                if authorized {
                    if let Some(hook) = accepted_hook {
                        hook(&snapshot);
                    }
                }
                #[cfg(feature = "test-fakes")]
                if authorized {
                    if let Some(hook) = self
                        .snapshot_wait_match_hook
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone()
                    {
                        hook(&snapshot);
                    }
                }
                return SnapshotWaitResult::Matched {
                    snapshot,
                    value,
                    observation,
                    authorized,
                };
            }
            #[cfg(feature = "test-fakes")]
            if quiet.is_some_and(|wait| wait.quiet_ns != 0)
                && no_candidate_revision != Some((revision, line_activity_generation))
            {
                no_candidate_revision = Some((revision, line_activity_generation));
                let at_ns = clock.mono_ns();
                drop(window);
                drop(human);
                if let Some(hook) = accepted_hook {
                    hook(&snapshot);
                }
                self.emit_line_quiet_event_for_test(LineQuietEvent::NoCandidate { at_ns });
                continue;
            }
            let checked_at = clock.mono_ns();
            // 命令自己的 C 已到、但 pending 尚未結清時，也須在 pending 到期時重判。
            let wake_at = deadline.min(pending_quiet_due(&human)
                .filter(|at| *at > checked_at).unwrap_or(Mono::MAX));
            let remaining = Duration::from_nanos(wake_at.saturating_sub(checked_at));
            let wait_for = remaining;
            // 測試決定性（二）：在仍持有 gate 狀態與視窗鎖時讀取判定時刻的世代並停放。本輪若要先呼叫測試 hook
            // （會放掉鎖），hook 返回、重新取鎖之後才以同一組世代停放：hook 期間的任何變更都已推進世代，停放即視為
            // 待喚醒（不會把「判定之後才到的 RX」誤判為靜止）。
            #[cfg(feature = "test-fakes")]
            let settle_seen = self.settle_seen();
            #[cfg(feature = "test-fakes")]
            let mut _settle = accepted_hook
                .is_none()
                .then(|| self.settle_park_seen("RxShared 快照等待", checked_at, settle_seen));
            drop(human);
            #[cfg(feature = "test-fakes")]
            let window = match accepted_hook {
                Some(hook) => {
                    drop(window);
                    hook(&snapshot);
                    let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
                    _settle = Some(self.settle_park_seen(
                        "RxShared 快照等待（hook 之後）",
                        checked_at,
                        settle_seen,
                    ));
                    window
                }
                None => window,
            };
            #[cfg(feature = "test-fakes")]
            self.observe_snapshot_sleep_for_test(checked_at, wait_for);
            let next = self.wait_rx_event(window, checked_at.saturating_add(wait_for.as_nanos() as u64), clock, &events);
            drop(next);
        }
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = self
            .snapshot_wait_before_deadline_snapshot_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }
        let (deadline_snapshot, unscreened) = {
            let mut human = self
                .actor_dispatch_gate
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let active_prompt_regex = self.actor_dispatch_gate.prompt_regex();
            let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            // issue 415（G4）：期限結算看得到期限前已到期的結清（事件時間為到期時刻，依期限篩選）。
            settle_due_quiet_locked(&mut human, &window, clock.mono_ns());
            let unscreened = quiet.filter(|wait| wait.quiet_ns != 0).map(|wait| {
                let evidence = snapshot_prompt_evidence(&window, window.watermark, human.prompt_revision)
                    .map(|evidence| evidence.literal);
                (wait, wait.pending_batches(&window, deadline, usize::MAX), evidence)
            });
            let snapshot = snapshot_from_window_at(
                &window,
                from,
                deadline,
                human_tx_before,
                watermark_before,
                &human,
                active_prompt_regex,
            );
            (snapshot, unscreened)
        };
        // 期限前已收到、等待者還沒檢查的批次在此補完，C-1a 才看得到它們的 t_c；期限前最後一段靜置也適用 C-2a。
        if let Some((wait, batches, evidence)) = unscreened {
            #[cfg(feature = "test-fakes")]
            let work_before = wait.screen.borrow().work();
            let finished = wait.screen_batches(
                &batches,
                evidence.as_deref(),
                SCREEN_WORK_AT_DEADLINE,
                || deadline_snapshot.clone(),
                &mut matches,
            );
            #[cfg(feature = "test-fakes")]
            self.line_quiet_deadline_work
                .store(wait.screen.borrow().work() - work_before, Ordering::Release);
            wait.scan_unfinished.set(!finished);
            let quiet_since = wait.tx_at.max(deadline_snapshot.line_activity_mono);
            if finished
                && wait.candidate().is_some()
                && deadline.saturating_sub(quiet_since) >= wait.quiet_ns
            {
                wait.void_if_settled(&deadline_snapshot, &mut matches);
            }
        }
        let observation = quiet.map(|wait| LineDecisionObservation {
            quiet_required_ns: wait.quiet_ns,
            quiet_anchor_mono_ns: wait.tx_at.max(deadline_snapshot.line_activity_mono),
            decision_mono_ns: deadline,
            rx_activity_generation: deadline_snapshot.line_activity_generation,
        });
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = self
            .snapshot_wait_deadline_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            hook();
        }
        // issue 468：期限到的同時已決定中止，以中止為準；之後不論命令端會走哪個逾時出口都一樣。
        if aborted() {
            return SnapshotWaitResult::Aborted;
        }
        SnapshotWaitResult::TimedOut {
            last_snapshot: Some(deadline_snapshot),
            observation,
        }
    }

    #[cfg(feature = "test-fakes")]
    pub fn wait_for_regex_from_with<F>(
        &self,
        from: u64,
        timeout: Duration,
        clock: &dyn Clock,
        matches: F,
    ) -> Option<RxMatch>
    where
        F: Fn(&str) -> bool,
    {
        self.wait_for_match_from(from, timeout, clock, || false, matches)
    }

    fn wait_for_match_from<F>(
        &self,
        from: u64,
        timeout: Duration,
        clock: &dyn Clock,
        aborted: impl Fn() -> bool,
        matches: F,
    ) -> Option<RxMatch>
    where
        F: Fn(&str) -> bool,
    {
        let events = self.subscribe_rx_events(clock);
        #[cfg(feature = "test-fakes")]
        self.regex_wait_starts.fetch_add(1, Ordering::AcqRel);
        #[cfg(feature = "test-fakes")]
        let regex_wait_base = AtomicU64::new(0);
        #[cfg(feature = "test-fakes")]
        let matches = {
            let matches = matches;
            let regex_wait_checks = &self.regex_wait_checks;
            let regex_wait_snapshot_end = &self.regex_wait_snapshot_end;
            let regex_wait_base = &regex_wait_base;
            move |snapshot: &str| {
                let matched = matches(snapshot);
                regex_wait_checks.fetch_add(1, Ordering::AcqRel);
                regex_wait_snapshot_end.store(
                    regex_wait_base
                        .load(Ordering::Acquire)
                        .saturating_add(snapshot.chars().count() as u64),
                    Ordering::Release,
                );
                matched
            }
        };
        let timeout_ns = timeout.as_nanos().min(u64::MAX as u128) as u64;
        let deadline = clock.mono_ns().saturating_add(timeout_ns);
        if clock.mono_ns() >= deadline {
            return None;
        }

        #[cfg(feature = "test-fakes")]
        if let Some(hook) = self
            .regex_wait_enter_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            hook();
        }

        let mut window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        while clock.mono_ns() < deadline {
            if aborted() {
                return None;
            }
            let snapshot = window.text_from(from).to_string();
            #[cfg(feature = "test-fakes")]
            regex_wait_base.store(from.max(window.trimmed), Ordering::Release);
            let watermark = window.watermark;
            let revision = window.revision;
            drop(window);

            if matches(&snapshot) {
                return Some(RxMatch {
                    epoch: watermark.0,
                    rx_seq: watermark.1,
                });
            }

            window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            if window.revision != revision {
                continue;
            }
            let checked_at = clock.mono_ns();
            let remaining = Duration::from_nanos(deadline.saturating_sub(checked_at));
            let wait_for = remaining;
            #[cfg(feature = "test-fakes")]
            let _settle = self.settle_park("RxShared 文字等待", checked_at);
            let next = self.wait_rx_event(window, checked_at.saturating_add(wait_for.as_nanos() as u64), clock, &events);
            window = next;
        }
        None
    }

    #[cfg(feature = "test-fakes")]
    pub fn rate_window_len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .rate
            .len()
    }
}

struct RxReaderInFlight<'a> {
    rx: &'a RxShared,
}

impl Drop for RxReaderInFlight<'_> {
    fn drop(&mut self) {
        let mut gate = self
            .rx
            .reader_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        gate.in_flight = gate.in_flight.saturating_sub(1);
        let wake_actor = if gate.in_flight == 0
            && gate.finalize_pending
            && !gate.finalize_wake_sent
        {
            gate.finalize_wake_sent = true;
            gate.reader_tick.clone()
        } else {
            None
        };
        // 正式路徑沒有執行緒在等 `in_flight` 歸零（收尾以上面的 `CheckDeadlines` 通知 actor，reader 只等 `finalizing`），
        // 每次讀取都通知只是多一次系統呼叫；等它的只有測試的靜止判定。
        #[cfg(feature = "test-fakes")]
        if gate.test_idle_waiters > 0 {
            self.rx.reader_gate_changed.notify_all();
        }
        drop(gate);
        if let Some(sender) = wake_actor {
            let _ = sender.send(ControlEvent::CheckDeadlines);
        }
    }
}

#[cfg(feature = "test-fakes")]
struct RxTestReaderPause<'a> { rx: &'a RxShared }

#[cfg(feature = "test-fakes")]
impl Drop for RxTestReaderPause<'_> {
    fn drop(&mut self) {
        let mut gate = self.rx.reader_gate.lock().unwrap_or_else(|error| error.into_inner());
        gate.test_idle_waiters -= 1;
        self.rx.reader_gate_changed.notify_all();
    }
}

struct RxReaderFinalizeGate<'a> {
    rx: &'a RxShared,
}

impl Drop for RxReaderFinalizeGate<'_> {
    fn drop(&mut self) {
        let mut gate = self
            .rx
            .reader_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        gate.finalizing = false;
        gate.finalize_pending = false;
        gate.finalize_wake_sent = false;
        self.rx.reader_gate_changed.notify_all();
    }
}

/// 命中當下（同一把鎖）的 watermark；`OpFinished`／`LoginFinished` 的 `after_rx_seq` 一律取此值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxMatch {
    pub epoch: u64,
    pub rx_seq: u64,
}

#[derive(Clone, Default)]
pub(crate) struct SnapshotPromptRegex(pub(crate) Option<Arc<sw_proto::pyre::PyRegex>>);

impl std::fmt::Debug for SnapshotPromptRegex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SnapshotPromptRegex")
            .field(&self.0.is_some())
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct RxSnapshot {
    /// 此 snapshot 實際保留文字的絕對起點。
    pub base: u64,
    /// `from` 前同一 epoch 且可證明真實行首的 raw 前綴；`None` 表示起點行首無法證明。
    pub line_prefix_before_from: Option<String>,
    /// 行首前綴在最近一次 evidence 重設後收到，可用於與命令 echo 互證學習。
    pub line_prefix_fresh_for_evidence: bool,
    /// 已解碼的 RX 文字。
    pub text: String,
    /// 同一把鎖下讀取的 `(epoch, rx_seq)`。
    pub watermark: (u64, u64),
    /// 同一把鎖下建立此 snapshot 時已記錄的最新 RX WAL seq（供 `command_prompt_decision` 凍結查證上界）。
    pub last_wal_seq: u64,
    /// 此 snapshot 線性化點已觀察到的最近 line 活動時間與世代。
    pub(crate) line_activity_mono: Mono,
    pub(crate) line_activity_generation: u64,
    /// 同一把鎖下目前生效的 RX window epoch；逾時 snapshot 的 `watermark` 為事件時間點，
    /// 此欄反映建立 snapshot 當下是否已切換至較新 epoch。
    pub(crate) active_epoch: u64,
    /// 同一把鎖下目前生效的 profile prompt regex，供過期逾時快照依當下 profile 判定。
    pub(crate) active_prompt_regex: SnapshotPromptRegex,
    /// 同一個 RX watermark 下的 human TX 狀態。
    pub human_tx_state: HumanTxState,
    /// 同一個 RX watermark 下的單調 human submit 開始計數。
    pub human_submit_start_count: u64,
    /// 同一個 RX watermark 下的 session human 在途數。
    pub human_in_flight: usize,
    /// snapshot 建立時是否仍有尚未完成 observer 登錄的 OS submit。
    pub tx_submit_pending: bool,
    /// `base > requested_from` 時，所需的早期 RX 已被窗口修剪。
    pub trimmed_before_from: bool,
    /// 文字是半行批次截到最後一個換行的內容；只接受行首的完整 prompt 字面（issue 474，BC-54）。
    pub(crate) line_cut: bool,
    /// snapshot 當下可用的完整 prompt 字面與 profile revision。
    pub revision: u64,
    pub prompt_revision: u64,
    pub prompt_evidence: Option<PromptEvidence>,
}

impl RxSnapshot {
    /// 同一快照在較早一批發布當下的內容：只保留到該批為止的文字與其水位。
    pub(crate) fn as_published_at(&self, batch: &PublishedBatch) -> RxSnapshot {
        let chars = usize::try_from(batch.end_offset.saturating_sub(self.base)).unwrap_or(usize::MAX);
        // 逐欄位複製：`..self.clone()` 會先複製整份 `text` 再丟掉。
        RxSnapshot {
            base: self.base,
            line_prefix_before_from: self.line_prefix_before_from.clone(),
            line_prefix_fresh_for_evidence: self.line_prefix_fresh_for_evidence,
            text: crate::command_completion::char_slice(&self.text, 0..chars),
            watermark: batch.watermark,
            last_wal_seq: self.last_wal_seq,
            line_activity_mono: self.line_activity_mono,
            line_activity_generation: self.line_activity_generation,
            active_epoch: self.active_epoch,
            active_prompt_regex: self.active_prompt_regex.clone(),
            human_tx_state: self.human_tx_state,
            human_submit_start_count: self.human_submit_start_count,
            human_in_flight: self.human_in_flight,
            tx_submit_pending: self.tx_submit_pending,
            trimmed_before_from: self.trimmed_before_from,
            line_cut: false,
            revision: self.revision,
            prompt_revision: self.prompt_revision,
            prompt_evidence: self.prompt_evidence.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptEvidence {
    pub(crate) literal: String,
    watermark: (u64, u64),
    prompt_revision: u64,
}

/// 命令等待者的採用權限（BC-22 h4c9，採用前重驗的第八欄）：這筆命令（op）是否仍有權採用判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpAuthority {
    /// op 仍有效：照常採用（學 evidence、讓呼叫端寫決策記號）。
    Valid,
    /// op 已中止（撤銷、連線世代失效或命令紀錄已終結；單純的停機凍結不算）：判定視為過期，
    /// 不學 evidence、不通知採用；結果照原時機返回，由呼叫端不寫決策記號。
    Revoked,
    /// 暫時無法判定（fence 鎖被 TX 提交持有；鎖序要求 fence 先於 RX 鎖，不可在 RX 鎖內等它）：稍後重試。
    Unknown,
}

/// 不檢查授權的等待（非命令等待者）。
fn op_always_authorized() -> OpAuthority {
    OpAuthority::Valid
}

/// 一次 completion snapshot 等待的結果。逾時時附上只含事件時間不晚於 deadline 的 snapshot。
pub enum SnapshotWaitResult<T> {
    Matched {
        snapshot: RxSnapshot,
        value: T,
        observation: Option<LineDecisionObservation>,
        /// `false`＝採用重驗時 op 已中止（見 [`OpAuthority::Revoked`]）：未學 evidence，呼叫端不得寫決策記號。
        authorized: bool,
    },
    TimedOut {
        last_snapshot: Option<RxSnapshot>,
        observation: Option<LineDecisionObservation>,
    },
    /// [`RxShared::abort_command_wait`]（issue 468）；只有命令完成等待會出現。
    Aborted,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HumanTxState {
    pub generation: u64,
    /// 最近 human TX 所屬 epoch；跨 epoch snapshot 不會沿用其 RX offset。
    pub epoch: Option<u64>,
    pub rx_offset: u64,
    pub raw_line_open: bool,
    /// session 是否仍有 human TX 等待其所屬 epoch 的 prompt。
    pub pending_human: bool,
}

#[derive(Debug, Clone)]
pub struct CommandTxBoundary {
    /// OS submit 之前的絕對 RX 字元偏移。
    pub rx_offset: u64,
    /// 同一 RX watermark 下的可信 human TX 狀態。
    pub human_tx_state: HumanTxState,
    /// command OS submit 起點當下的 human submit 開始計數。
    pub human_submit_start_count: u64,
    /// command OS submit 起點的 human writer 在途數。
    pub human_in_flight: usize,
    /// command OS submit 起點是否已有尚未完成 observer 登錄的 submit。
    pub tx_submit_pending: bool,
    /// command TX 前 RX watermark，供 deadline settlement 作為無後續事件時的基線。
    pub watermark: (u64, u64),
    /// 與 RX 字元 offset、watermark 同一臨界區讀取的 WAL capture 起點。
    pub last_wal_seq: u64,
    /// command TX 前的 profile revision；profile 切換後舊 evaluator 不可完成。
    pub prompt_revision: u64,
    /// command TX 前凍結的真實行首來源；後續 clear／epoch 變更不可重建它。
    pub line_prefix_before_from: Option<String>,
    /// 命令 TX 前的行首前綴是否比最近一次 evidence 重設更新。
    pub line_prefix_fresh_for_evidence: bool,
}

struct TxSubmitPendingGuard<'a> {
    rx: &'a RxShared,
    clock: &'a dyn Clock,
    human_submit: bool,
    accepted_or_pending: bool,
}

/// human writer job 的在途身分；涵蓋佇列等待、OS submit 與 writer report 等待。
#[doc(hidden)]
pub struct HumanInFlightGuard {
    rx: Arc<RxShared>,
    submit_started: bool,
}

/// human submit 起點與 timeout 救援排程共用的短期仲裁鎖。
pub(crate) struct HumanSubmitRescueGuard {
    gate: Arc<ActorDispatchGate>,
    active: bool,
}

impl Drop for TxSubmitPendingGuard<'_> {
    fn drop(&mut self) {
        let completed_at = self.clock.mono_ns();
        let mut window = self
            .rx
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.human_submit
            && self.accepted_or_pending
            && window.completion_deadline.is_some_and(|deadline| {
                window
                    .tx_submit_pending_started_at
                    .is_some_and(|started_at| started_at <= deadline && completed_at > deadline)
            })
        {
            // Submit 在 deadline 前開始、deadline 後才完成觀察登錄；即使 waiter 取得鎖前 pending 已清除，
            // deadline snapshot 仍須把這段未結算的 human TX 視為窗口內活動。
            window.completion_tx_submit_crossed_deadline = true;
        }
        window.tx_submit_pending = false;
        window.tx_submit_pending_started_at = None;
        window.revision = window.revision.saturating_add(1);
        drop(window);
        self.rx.wake_all();
    }
}

impl Drop for HumanInFlightGuard {
    fn drop(&mut self) {
        self.rx.unregister_human_in_flight();
    }
}

impl HumanInFlightGuard {
    /// 成功排入 writer 後記錄實際 human submit 起點；失敗、取消與未入列都不增加計數。
    pub fn mark_human_submit_started(&mut self) {
        if self.submit_started {
            return;
        }
        self.rx.register_human_submit_start();
        #[cfg(feature = "test-fakes")]
        self.rx.human_submit_attempts.fetch_add(1, Ordering::AcqRel);
        self.submit_started = true;
    }

    pub(crate) fn belongs_to(&self, rx: &Arc<RxShared>) -> bool {
        Arc::ptr_eq(&self.rx, rx)
    }
}

impl Drop for HumanSubmitRescueGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut state = self.gate.state.lock().unwrap_or_else(|error| error.into_inner());
        state.rescue_pending = state.rescue_pending.saturating_sub(1);
        drop(state);
        self.gate.notify_changed();
    }
}

/// 不學 evidence 的等待入口使用的取值函式。
fn no_prompt_evidence<T>(_: &T) -> Option<&str> {
    None
}

/// 採用臨界區內寫入已重驗判定提議的 prompt evidence；呼叫端已持有 gate state 與視窗鎖，
/// 並確認 revision、watermark、profile revision 與 active RX 與判定快照一致。
fn store_prompt_evidence_locked(
    window: &mut RxWindow,
    literal: &str,
    watermark: (u64, u64),
    prompt_revision: u64,
) {
    if literal.is_empty() || !prompt_evidence_literal_is_identifiable(literal) {
        return;
    }
    window.prompt_evidence = Some(PromptEvidence {
        literal: literal.to_string(),
        watermark,
        prompt_revision,
    });
}

fn snapshot_from_window(
    window: &RxWindow,
    from: u64,
    human: &ActorDispatchGateState,
    active_prompt_regex: Option<Arc<sw_proto::pyre::PyRegex>>,
) -> RxSnapshot {
    let base = from.max(window.trimmed);
    let watermark = window.watermark;
    let prompt_revision = human.prompt_revision;
    let line_prefix_before_from = snapshot_line_prefix_before_from(
        window,
        from,
        watermark,
        prompt_revision,
    );
    RxSnapshot {
        base,
        line_prefix_fresh_for_evidence: line_prefix_before_from.is_some()
            && snapshot_line_prefix_fresh_for_evidence(
                window,
                from,
                line_prefix_before_from.as_deref(),
            ),
        line_prefix_before_from,
        text: window.text_from(base).to_string(),
        watermark,
        last_wal_seq: window.last_wal_seq,
        line_activity_mono: window.line_activity_mono,
        line_activity_generation: window.line_activity_generation,
        active_epoch: window.watermark.0,
        active_prompt_regex: SnapshotPromptRegex(active_prompt_regex),
        human_tx_state: human_tx_state(human, window.watermark.0),
        human_submit_start_count: human.human_submit_start_count,
        human_in_flight: human.human_in_flight,
        tx_submit_pending: window.tx_submit_pending,
        trimmed_before_from: base > from || window.trimmed > from,
        line_cut: false,
        revision: window.revision,
        prompt_revision,
        prompt_evidence: snapshot_prompt_evidence(window, watermark, prompt_revision),
    }
}

fn snapshot_from_window_at(
    window: &RxWindow,
    from: u64,
    deadline: Mono,
    human_tx_before: HumanTxState,
    watermark_before: (u64, u64),
    human: &ActorDispatchGateState,
    active_prompt_regex: Option<Arc<sw_proto::pyre::PyRegex>>,
) -> RxSnapshot {
    let events: Vec<_> = window
        .rx_events
        .iter()
        .filter(|event| event.mono_ns <= deadline && event.end_offset > from)
        .collect();
    let first_event = events.first();
    let last_event = events.last();
    let history_start = first_event.map_or(from, |event| event.start_offset);
    let base = from.max(history_start);
    let end = last_event.map_or(base, |event| event.end_offset).max(base);
    let history: String = events.iter().flat_map(|event| event.text.chars()).collect();
    let skip_chars = usize::try_from(base.saturating_sub(history_start)).unwrap_or(usize::MAX);
    let take_chars = usize::try_from(end.saturating_sub(base)).unwrap_or(usize::MAX);
    let text: String = history.chars().skip(skip_chars).take(take_chars).collect();
    let human_tx_state = human
        .human_state_events
        .iter()
        .rev()
        .find(|event| event.mono_ns <= deadline)
        .map(|event| event.state)
        .unwrap_or(human_tx_before);
    let watermark = last_event
        .map(|event| event.watermark)
        .unwrap_or(watermark_before);
    let prompt_revision = human.prompt_revision;
    let line_prefix_before_from = snapshot_line_prefix_before_from(
        window,
        from,
        watermark,
        prompt_revision,
    );
    let last_wal_seq = window
        .rx_events
        .iter()
        .rev()
        .find(|event| event.mono_ns <= deadline && event.wal_seq.is_some())
        .and_then(|event| event.wal_seq)
        .unwrap_or(window.last_wal_seq);
    let (line_activity_mono, line_activity_generation) = window
        .completion_deadline_line_activity
        .unwrap_or((window.line_activity_mono, window.line_activity_generation));
    RxSnapshot {
        base,
        line_prefix_fresh_for_evidence: line_prefix_before_from.is_some()
            && snapshot_line_prefix_fresh_for_evidence(
                window,
                from,
                line_prefix_before_from.as_deref(),
            ),
        line_prefix_before_from,
        text,
        watermark,
        last_wal_seq,
        line_activity_mono,
        line_activity_generation,
        active_epoch: window.watermark.0,
        active_prompt_regex: SnapshotPromptRegex(active_prompt_regex),
        human_tx_state: human_tx_state_for_epoch(human_tx_state, window.watermark.0),
        human_submit_start_count: human.human_submit_start_count,
        human_in_flight: human.human_in_flight,
        tx_submit_pending: window.tx_submit_pending || window.completion_tx_submit_crossed_deadline,
        trimmed_before_from: base > from || window.trimmed > from,
        line_cut: false,
        revision: window.revision,
        prompt_revision,
        prompt_evidence: snapshot_prompt_evidence(window, watermark, prompt_revision),
    }
}

fn proven_line_prefix_before_from(
    window: &RxWindow,
    from: u64,
    watermark: (u64, u64),
    prompt_revision: u64,
) -> Option<String> {
    if window.watermark.0 != watermark.0 || from < window.trimmed {
        return None;
    }
    let end = window
        .trimmed
        .saturating_add(window.text_chars as u64);
    if from > end {
        return None;
    }
    let relative_chars = usize::try_from(from.saturating_sub(window.trimmed)).ok()?;
    let before_end = window
        .text
        .char_indices()
        .nth(relative_chars)
        .map_or(window.text.len(), |(index, _)| index);
    let before = &window.text[..before_end];
    if let Some(newline) = before.rfind('\n') {
        let line_start_bytes = newline.saturating_add(1);
        let line_start = window
            .trimmed
            .saturating_add(before[..line_start_bytes].chars().count() as u64);
        return (line_start >= window.epoch_start)
            .then(|| before[line_start_bytes..].to_string());
    }

    // A prompt that ends exactly at the command TX cursor is a proven line prefix only when
    // the prompt was independently authenticated and its full literal still occupies that
    // position. Cursor/window offset equality alone cannot establish a line start after clear
    // or trim.
    let evidence = window.prompt_evidence.as_ref()?;
    if evidence.watermark.0 != watermark.0
        || evidence.watermark.1 > watermark.1
        || evidence.prompt_revision != prompt_revision
    {
        return None;
    }
    let evidence_chars = evidence.literal.chars().count();
    let line_start = from.checked_sub(u64::try_from(evidence_chars).ok()?)?;
    if line_start < window.trimmed || line_start < window.epoch_start {
        return None;
    }
    let line_start_relative = usize::try_from(line_start.saturating_sub(window.trimmed)).ok()?;
    let from_relative = relative_chars;
    if line_start_relative > from_relative {
        return None;
    }
    if line_start_relative == 0 {
        if line_start != window.epoch_start {
            return None;
        }
    } else {
        let before_literal = window.text.char_indices().nth(line_start_relative - 1)?;
        if before_literal.1 != '\n' {
            return None;
        }
    }
    let literal_start_byte = window
        .text
        .char_indices()
        .nth(line_start_relative)
        .map_or(window.text.len(), |(index, _)| index);
    let literal_end_byte = window
        .text
        .char_indices()
        .nth(from_relative)
        .map_or(window.text.len(), |(index, _)| index);
    (window.text[literal_start_byte..literal_end_byte] == evidence.literal)
        .then(|| evidence.literal.clone())
}

fn snapshot_line_prefix_before_from(
    window: &RxWindow,
    from: u64,
    watermark: (u64, u64),
    prompt_revision: u64,
) -> Option<String> {
    if let Some((_, boundary)) = window
        .command_tx_boundary
        .as_ref()
        .filter(|(_, boundary)| boundary.rx_offset == from)
    {
        let prefix = boundary.line_prefix_before_from.as_ref()?;
        let prefix_start = from.saturating_sub(prefix.chars().count() as u64);
        return (prefix_start >= window.trimmed).then(|| prefix.clone());
    }

    proven_line_prefix_before_from(window, from, watermark, prompt_revision)
}

fn snapshot_line_prefix_fresh_for_evidence(
    window: &RxWindow,
    from: u64,
    line_prefix_before_from: Option<&str>,
) -> bool {
    if let Some((_, boundary)) = window
        .command_tx_boundary
        .as_ref()
        .filter(|(_, boundary)| boundary.rx_offset == from)
    {
        return boundary.line_prefix_fresh_for_evidence;
    }

    line_prefix_fresh_after_barrier(window, from, line_prefix_before_from)
}

fn line_prefix_fresh_after_barrier(
    window: &RxWindow,
    from: u64,
    line_prefix_before_from: Option<&str>,
) -> bool {
    let Some(prefix) = line_prefix_before_from else {
        return false;
    };
    let Some(prefix_start) = from.checked_sub(prefix.chars().count() as u64) else {
        return false;
    };
    prefix_start >= window.prompt_evidence_barrier_offset
}

fn snapshot_prompt_evidence(
    window: &RxWindow,
    watermark: (u64, u64),
    prompt_revision: u64,
) -> Option<PromptEvidence> {
    window.prompt_evidence.as_ref().and_then(|evidence| {
        (evidence.watermark <= watermark && evidence.prompt_revision == prompt_revision)
            .then(|| evidence.clone())
    })
}

fn full_last_line_literal(raw: &str, prompt: &PyRegex) -> Option<String> {
    let cleaned = clean_text(raw);
    let literal = cleaned
        .rsplit_once('\n')
        .map_or(cleaned.as_str(), |(_, tail)| tail);
    if literal.is_empty()
        || !prompt_evidence_literal_is_identifiable(literal)
        || !prompt_full_literal_matches(literal, prompt)
    {
        return None;
    }

    Some(literal.to_string())
}

fn ready_prompt_literal_after_marker(
    raw: &str,
    probe: &str,
    marker: &str,
    before_probe: &str,
    prompt: &PyRegex,
) -> Option<String> {
    if marker.is_empty() {
        return None;
    }
    let probe = clean_text(probe);
    let default_marker = format!("__READY__{marker}");
    if probe.trim_end_matches(['\r', '\n']) == marker
        || probe.trim_end_matches(['\r', '\n']) == default_marker
    {
        return None;
    }
    let expected = full_last_line_literal(before_probe, prompt)?;
    let cleaned = clean_text(raw);
    let mut line_start = 0;
    while line_start < cleaned.len() {
        let line_end = cleaned[line_start..]
            .find('\n')
            .map_or(cleaned.len(), |offset| line_start + offset);
        let line = &cleaned[line_start..line_end];
        let output_without_line_echo =
            line.strip_prefix(&expected).is_some_and(|suffix| {
                suffix == marker || suffix == default_marker
            });
        if line == marker || line == default_marker || output_without_line_echo {
            let prompt_start = if line_end < cleaned.len() {
                line_end.saturating_add(1)
            } else {
                line_end
            };
            if prompt_start < cleaned.len() && cleaned[prompt_start..] == expected {
                return Some(expected);
            }
        }
        if line_end == cleaned.len() {
            break;
        }
        line_start = line_end.saturating_add(1);
    }
    None
}

pub(crate) fn prompt_evidence_literal_is_identifiable(literal: &str) -> bool {
    !literal.is_empty()
        && !literal.contains(['\0', '\r', '\n'])
        && literal.chars().any(char::is_alphanumeric)
}

pub(crate) fn prompt_full_literal_matches(literal: &str, prompt: &PyRegex) -> bool {
    if prompt.search(literal).is_some_and(|matched| {
        matched.start == 0 && matched.end == literal.chars().count()
    }) {
        return true;
    }
    let with_newline = format!("\n{literal}");
    prompt.search(&with_newline).is_some_and(|matched| {
        matched.start == 0 && matched.end == with_newline.chars().count()
    })
}

fn human_tx_state(human: &ActorDispatchGateState, rx_epoch: u64) -> HumanTxState {
    human_tx_state_for_epoch(
        HumanTxState {
            generation: human.human_tx_generation,
            epoch: human.human_tx_epoch,
            rx_offset: human.last_human_tx_rx_offset,
            raw_line_open: human.human_raw_line_open,
            pending_human: human.pending_human,
        },
        rx_epoch,
    )
}

fn human_tx_state_for_epoch(mut state: HumanTxState, rx_epoch: u64) -> HumanTxState {
    if state.epoch != Some(rx_epoch) {
        state.rx_offset = 0;
    }
    state
}

fn command_boundary(human: &ActorDispatchGateState, window: &RxWindow) -> CommandTxBoundary {
    let human_tx_state = human_tx_state(human, window.watermark.0);
    let rx_offset = window
        .trimmed
        .saturating_add(window.text_chars as u64);
    let line_prefix_before_from = proven_line_prefix_before_from(
        window,
        rx_offset,
        window.watermark,
        human.prompt_revision,
    );
    let line_prefix_fresh_for_evidence = line_prefix_fresh_after_barrier(
        window,
        rx_offset,
        line_prefix_before_from.as_deref(),
    );
    CommandTxBoundary {
        rx_offset,
        human_tx_state,
        human_submit_start_count: human.human_submit_start_count,
        human_in_flight: human.human_in_flight,
        tx_submit_pending: window.tx_submit_pending || window.completion_tx_submit_crossed_deadline,
        watermark: window.watermark,
        last_wal_seq: window.last_wal_seq,
        prompt_revision: human.prompt_revision,
        line_prefix_before_from,
        line_prefix_fresh_for_evidence,
    }
}

fn human_boundary_after_submit(
    rx: &RxShared,
    human: &ActorDispatchGateState,
    writer_epoch: u64,
) -> (u64, u64) {
    let active_rx = human.active_rx.as_ref().and_then(Weak::upgrade);
    let active_window = active_rx.as_deref().unwrap_or(rx);
    let window = active_window
        .inner
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let active_epoch = human.active_rx_epoch.unwrap_or(window.watermark.0);
    if writer_epoch < active_epoch {
        // 舊 handle 關閉先於新 handle 開啟；舊 epoch 的已接受 TX 必定位於新 epoch RX 之前。
        (active_epoch, 0)
    } else {
        let end_offset = window
            .trimmed
            .saturating_add(window.text_chars as u64);
        if writer_epoch == active_epoch {
            (active_epoch, end_offset)
        } else {
            // Fence 不允許未來 epoch 的 permit；若內部狀態違反此前提，保守要求後續新行才可結案。
            (active_epoch, end_offset.saturating_add(1))
        }
    }
}

fn advance_pending_human_boundary(
    human: &mut ActorDispatchGateState,
    epoch: u64,
    rx_offset: u64,
) -> (u64, u64) {
    let current = human
        .pending_human_epoch
        .zip(human.pending_human_rx_offset);
    let candidate = (epoch, rx_offset);
    let latest = current.map_or(candidate, |current| current.max(candidate));
    if current != Some(latest) {
        human.pending_human_scan = None;
        human.pending_clear_echo = false;
        // issue 415（G8）：邊界移動（新的 human TX、連線世代變更）時結清觀察作廢。
        human.pending_quiet = None;
        sync_quiet_hint(human);
    }
    human.pending_human_epoch = Some(latest.0);
    human.pending_human_rx_offset = Some(latest.1);
    latest
}

/// 登記一次被接受的 human TX（BC-22 脈絡）；半行與 human 行由呼叫端隨後套用，再推送狀態事件。
fn record_human_tx_locked(
    human: &mut ActorDispatchGateState,
    rx_offset: u64,
    epoch: u64,
    mono_ns: Mono,
) {
    human.human_tx_generation = human.human_tx_generation.saturating_add(1);
    human.pending_human = true;
    human.pending_clear_echo = false;
    human.last_human_tx_mono = Some(mono_ns);
    // issue 415：新的 human TX 要等它自己之後的 prompt；先前的結清觀察作廢。
    human.pending_quiet = None;
    let (boundary_epoch, boundary_offset) =
        advance_pending_human_boundary(human, epoch, rx_offset);
    human.human_tx_epoch = Some(boundary_epoch);
    human.last_human_tx_rx_offset = boundary_offset;
    sync_quiet_hint(human);
}

/// issue 415（G8）：RX 世代換掉時，舊世代的結案觀察（human 行、pending_human）作廢，不得留到下一條連線、以舊連線的
/// prompt 結案。
fn drop_stale_quiet_locked(human: &mut ActorDispatchGateState, epoch: u64) {
    if human.line_quiet.as_ref().is_some_and(|quiet| quiet.epoch != epoch) {
        human.line_quiet = None;
        human.line_quiet_rejudged_at = None;
    }
    if human.pending_quiet.as_ref().is_some_and(|quiet| quiet.epoch != epoch) {
        human.pending_quiet = None;
    }
    sync_quiet_hint(human);
}

/// issue 415：結案觀察旗標與 state 一致（只在持有 state 鎖時呼叫）。
fn sync_quiet_hint(human: &ActorDispatchGateState) {
    human.quiet_hint.store(
        human.line_quiet.is_some() || human.pending_quiet.is_some(),
        Ordering::Release,
    );
}

/// issue 364 R1：計算 human TX 位元組中的行終止符數（CR、LF 各算一條，相鄰 CR LF 只算一條）。
fn count_line_terminators(bytes: &[u8], last_cr: &mut bool) -> usize {
    let mut count = 0usize;
    for byte in bytes {
        match *byte {
            b'\r' => {
                count += 1;
                *last_cr = true;
            }
            b'\n' => {
                if !*last_cr {
                    count += 1;
                }
                *last_cr = false;
            }
            _ => *last_cr = false,
        }
    }
    count
}

/// issue 364 R1：記錄一段被 UART 接受（或結果不明）的 human TX 位元組；作業第一次被接受時沒有
/// 在途行者，其終止符才開啟 human 行。
fn note_human_line_bytes_locked(
    human: &mut ActorDispatchGateState,
    line: HumanLineTx<'_>,
    bytes: &[u8],
    boundary: (u64, u64),
) {
    if !line.opens_lines || bytes.is_empty() {
        return;
    }
    let mut job = match human.human_line_job {
        Some(job) if job.op_id == line.op_id => job,
        _ => HumanLineJob {
            op_id: line.op_id,
            opens: lines_open_for_tx(human) == 0,
            counted: 0,
            last_cr: false,
        },
    };
    if job.opens {
        let opened = count_line_terminators(bytes, &mut job.last_cr);
        if opened > 0 {
            // issue 415：最後一條曾有足夠的候選（觀察中，或其候選經重新分類後不足，V053-404692d-1），human 已在它的
            // prompt 上送出新的一行：先結掉它（與 0.5.2 在候選當下結案相同），新行的邊界取這筆 TX 的位置，候選之後、這筆
            // TX 之前的 RX 不算新行的候選。閘門在同一個臨界區內由新行接著關閉，不會打開。
            if last_line_settled_for_tx(human) {
                close_observed_line_locked(human);
                sync_quiet_hint(human);
            }
            if human.human_lines == 0 {
                human.human_line_boundary = Some(boundary);
                human.human_line_scan = None;
                human.human_line_adopted.clear();
                human.human_line_client = line.client_id.map(str::to_string);
            }
            human.human_lines = human.human_lines.saturating_add(opened);
        }
    }
    job.counted = job.counted.saturating_add(bytes.len());
    human.human_line_job = Some(job);
}

fn clear_human_lines_locked(human: &mut ActorDispatchGateState) {
    human.human_lines = 0;
    human.human_line_boundary = None;
    human.human_line_scan = None;
    human.human_line_adopted.clear();
    human.human_line_client = None;
    human.human_line_job = None;
    // issue 415（G8）：觀察中的狀態一起清掉，不得留到之後開的行。
    human.line_quiet = None;
    human.line_quiet_rejudged_at = None;
    sync_quiet_hint(human);
    // issue 264 H3(e)：正在送出的按鍵也不再是給先前程式的輸入。
    if let Some(submit) = human.raw_human_submit.as_mut() {
        submit.lines_in_flight = false;
        submit.closed = None;
    }
}

/// D1／D4：只對需要仲裁的 RX 逐換行附加並重判。每段的視窗止於該段，時刻沿用原批次；
/// 持有同一對鎖，外部等待者只看得到整批發布後的狀態。回傳仲裁段數供結構測試使用。
fn append_human_gate_segments_locked(
    human: &mut ActorDispatchGateState,
    window: &mut RxWindow,
    decoded: &str,
    prompt: Option<&PyRegex>,
    epoch: u64,
    rx_at: Mono,
    published_at: Mono,
) -> usize {
    if human.human_lines == 0 && !human.pending_human {
        window.text.push_str(decoded);
        window.text_chars += decoded.chars().count();
        window.trim_to_limit();
        settle_half_line_ctrl_c_locked(human, window, prompt, epoch);
        return 0;
    }
    let mut segments = 0;
    let mut remaining = decoded;
    for segment in decoded.split_inclusive('\n') {
        // E4：前一段已結清時，剩餘內容一次附加／修剪，與進入函式時閒置的路徑相同。
        if human.human_lines == 0 && !human.pending_human {
            window.text.push_str(remaining);
            window.text_chars += remaining.chars().count();
            window.trim_to_limit();
            settle_half_line_ctrl_c_locked(human, window, prompt, epoch);
            break;
        }
        remaining = &remaining[segment.len()..];
        // 與零間隔分批相同：上一段可能在 Q=0 或已滿 C 時結案，先定下半行判定再追加。
        settle_due_quiet_locked(human, window, rx_at);
        freeze_due_half_line_judgement_locked(human, window, rx_at);
        window.text.push_str(segment);
        window.text_chars += segment.chars().count();
        window.trim_to_limit();
        settle_human_lines_locked(human, window, prompt, epoch, rx_at, published_at);
        settle_half_line_ctrl_c_locked(human, window, prompt, epoch);
        settle_pending_human_locked(human, window, prompt, epoch, rx_at, published_at);
        settle_due_quiet_locked(human, window, rx_at);
        segments += 1;
    }
    segments
}

/// issue 364 R2：一次 prompt 候選掃描的結果。
struct PromptCandidateScan {
    /// 本次新採用的候選所在段的起點偏移（依序）。
    adopted: Vec<u64>,
    /// 是否有被暫緩的中間候選（其後仍有未完成的尾行）。
    held: bool,
    /// C1：被未完成後綴暫緩的中間候選；只供 C 上限採用。
    held_start: Option<u64>,
    /// B1：存在 prompt 前綴或完整候選，但被未完成文字暫緩（同批也須記帳）。
    reclassified: bool,
    /// 沒有暫緩候選時，最後一個已結算候選（本次採用，或先前已採用而跳過）的結束偏移。
    settled_end: Option<u64>,
    /// 新的續掃起點：已確認不含候選的完整段終點，不越過被暫緩的中間候選。
    resume: Option<u64>,
}

/// issue 364 R2／G-11：自絕對字元偏移 `from` 起依序找出 prompt 候選（最多採用 `limit` 個）。
///
/// 邊界之後的 RX 依換行切段：完整段以批 0 分類器的中間候選判定（整行即 prompt，或 prompt 後同一行黏著
/// log），且只在其後只有完整行（RX 後綴以完整行結尾）時採用，候選結束於該段換行之後；最後的未完段以尾端
/// 候選判定，候選結束於視窗末端。邊界所在的第一段只在
/// 邊界位於行首、或同一行邊界之前的內容本身就是 prompt 候選（在閒置 prompt 上送出、板端未另起新行）時才
/// 採候選；行首已被修剪而無法證明時不採。`resume` 為先前已確認不含候選的完整段終點，可跳過重掃。
/// `adopted_before` 為先前已採用、但前方仍有暫緩候選而尚未越過的候選所在行首；重掃到這些段時跳過，不再採用。
fn scan_prompt_candidates(
    window: &RxWindow,
    from: u64,
    resume: Option<u64>,
    adopted_before: &[u64],
    prompt: &PyRegex,
    limit: usize,
) -> PromptCandidateScan {
    scan_prompt_candidates_with_clear_echo(window, from, resume, adopted_before, prompt, limit, false)
}

/// C3：只有剛送 Ctrl-U 的 pending 可採用清行回顯還原的跨 TX 邊界候選。
fn scan_prompt_candidates_with_clear_echo(
    window: &RxWindow,
    from: u64,
    resume: Option<u64>,
    adopted_before: &[u64],
    prompt: &PyRegex,
    limit: usize,
    clear_echo: bool,
) -> PromptCandidateScan {
    let mut scan = PromptCandidateScan {
        adopted: Vec::new(),
        held: false,
        held_start: None,
        reclassified: false,
        settled_end: None,
        resume,
    };
    let end_offset = window
        .trimmed
        .saturating_add(window.text_chars as u64);
    let start = resume
        .filter(|resume| *resume > from)
        .unwrap_or(from)
        .max(window.trimmed);
    if limit == 0 || start > end_offset {
        return scan;
    }
    let relative = (start - window.trimmed) as usize;
    let byte = window
        .text
        .char_indices()
        .nth(relative)
        .map_or(window.text.len(), |(byte, _)| byte);
    let first_eligible = if start != from {
        // 續掃起點（resume）一定是完整段之後的行首，即使視窗剛好修剪到這裡（相對偏移 0）也可證明；
        // 只有被修剪強迫跳到視窗開頭（起點不是 resume）時，才不是可證明的行首。
        resume == Some(start) || relative > 0 || window.trimmed == 0
    } else {
        let before = &window.text[..byte];
        match before.rfind('\n') {
            Some(newline) if newline + 1 == before.len() => true,
            Some(newline) => crate::command_completion::human_line_prompt_candidate(
                &before[newline + 1..],
                prompt,
            ),
            None if window.trimmed > 0 => false,
            None if before.is_empty() => true,
            None => crate::command_completion::human_line_prompt_candidate(before, prompt),
        }
    };
    // R2：中間候選只在「prompt 後只有完整行」時成立，等同批 0 分類器只在 RX 以完整行結尾時才找中間候選。
    // 逐段分類時每個完整段本身都以換行結尾，故另以整段 RX 後綴判斷：後綴仍有未完成的尾行時，完整段的中間
    // 候選暫不採用（`held`），續掃起點也不越過它，等尾行補完的那次 RX 發布再重判；尾端候選照常判定。
    // 暫緩候選之後先被採用的尾端候選，由呼叫端記進 `adopted_before`：結案邊界不因它越過前方的暫緩候選，
    // 它補成完整行後重掃時也不再算一次（同一個候選不得結掉兩條）。
    let rx_complete = crate::command_completion::human_line_rx_complete(&window.text[byte..]);
    let mut position = start;
    for (index, segment) in window.text[byte..].split_inclusive('\n').enumerate() {
        let segment_start = position;
        let segment_end = position.saturating_add(segment.chars().count() as u64);
        let complete = segment.ends_with('\n');
        if adopted_before.contains(&segment_start) {
            if !scan.held {
                scan.settled_end = Some(segment_end);
            }
        } else if clear_echo && index == 0 && !first_eligible && start < end_offset
            && {
                // C3：只有 Ctrl-U 的新回顯確實把原編輯列還原為 prompt，才跨過 TX 邊界採用。
                // 只比對此行；其後的完整／未完成 log 仍由共同的後綴規則判定。
                let line_start = window.text[..byte].rfind('\n').map_or(0, |at| at + 1);
                let before = &window.text[line_start..byte];
                let line_end = byte + segment.len();
                let restored = window.text[line_start..line_end].trim_end_matches(['\r', '\n']);
                crate::command_completion::human_line_reclassified_candidate(before, prompt)
                    && crate::command_completion::human_line_prompt_candidate(
                        restored, prompt,
                    )
            }
        {
            if complete && !rx_complete {
                scan.held = true;
                scan.held_start = Some(segment_start);
                scan.reclassified = true;
            } else {
                scan.adopted.push(segment_start);
                return scan;
            }
        } else if (index > 0 || first_eligible)
            && crate::command_completion::human_line_prompt_candidate(segment, prompt)
        {
            if complete && !rx_complete {
                scan.held = true;
                scan.held_start.get_or_insert(segment_start);
                scan.reclassified = true;
            } else {
                scan.adopted.push(segment_start);
                if !scan.held {
                    scan.settled_end = Some(segment_end);
                }
                if scan.adopted.len() >= limit {
                    scan.resume = complete.then_some(segment_end);
                    return scan;
                }
            }
        }
        if !complete && (index > 0 || first_eligible)
            && crate::command_completion::human_line_reclassified_candidate(segment, prompt)
        {
            scan.reclassified = true;
        }
        if complete && !scan.held {
            scan.resume = Some(segment_end);
        }
        position = segment_end;
    }
    scan
}

/// issue 364 R2：RX 發布時依序以 prompt 候選關閉在途 human 行；同一候選不重複關閉。
///
/// issue 415（BC-27）：最後一條以外的行照舊在候選當下關閉（G3）；最後一條的候選只開始（或延續）結案觀察
/// （[`GateQuiet`]），由 [`settle_due_quiet_locked`] 在靜置 Q 或飢餓上限 C 滿時結案。`rx_at` 為這批 RX 的到達時刻
/// （Q 的起點），`published_at` 為發布時刻（C 的起點，與半行 200 ms 的起點，G5）；不是 RX 發布的補判以最近一次 RX
/// 的時刻代替，只會多等、不會提早。
fn settle_human_lines_locked(
    human: &mut ActorDispatchGateState,
    window: &RxWindow,
    prompt: Option<&PyRegex>,
    epoch: u64,
    rx_at: Mono,
    published_at: Mono,
) {
    let was_due = line_quiet_due(human).is_some();
    classify_human_lines_locked(human, window, prompt, epoch, rx_at, published_at);
    // D3：看可用期限的轉換，不看候選物件是否還存在。
    if was_due && line_quiet_due(human).is_none() && human.human_lines > 0 {
        human.line_quiet_rejudged_at = Some(rx_at);
    }
}

fn classify_human_lines_locked(
    human: &mut ActorDispatchGateState,
    window: &RxWindow,
    prompt: Option<&PyRegex>,
    epoch: u64,
    rx_at: Mono,
    published_at: Mono,
) {
    if human.human_lines == 0 {
        return;
    }
    let (Some((boundary_epoch, boundary)), Some(prompt)) = (human.human_line_boundary, prompt)
    else {
        return;
    };
    if boundary_epoch != epoch || window.watermark.0 != epoch {
        return;
    }
    // G3：最後一條以外的行，每個候選依序立即關閉一條；最後一條換人時觀察重新開始。
    if human.human_lines > 1 {
        human.line_quiet = None;
        human.line_quiet_rejudged_at = None;
        let scan = scan_prompt_candidates(
            window,
            boundary,
            human.human_line_scan,
            &human.human_line_adopted,
            prompt,
            human.human_lines - 1,
        );
        human.human_lines = human.human_lines.saturating_sub(scan.adopted.len());
        apply_open_line_scan_locked(human, boundary_epoch, scan);
        if human.human_lines > 1 {
            return;
        }
    }
    let Some((_, boundary)) = human.human_line_boundary else {
        return;
    };
    let scan = scan_prompt_candidates_with_clear_echo(
        window, boundary, human.human_line_scan, &human.human_line_adopted, prompt, 1, false,
    );
    let adoption = if scan.adopted.is_empty() { PromptAdoption::CapOnly } else { PromptAdoption::QuietOrCap };
    let Some(segment_start) = scan.adopted.first().copied().or(scan.held_start) else {
        // B1：同批的 prompt＋半行視同足夠後重新分類；只記住狀態，不授予結案候選。
        if scan.reclassified {
            human.line_quiet.get_or_insert_with(|| GateQuiet::new(epoch, published_at, rx_at));
            sync_quiet_hint(human);
        }
        // G2／C2：候選不足時仍記住是否靜置滿 Q，恢復足夠時才決定 C 起點。
        let quiet_ns = gate_quiet_ns(human);
        if let Some(quiet) = human.line_quiet.as_mut() {
            quiet.observe_rx(rx_at, published_at, quiet_ns, false);
            if let Some(candidate) = quiet.candidate.as_mut() {
                candidate.adoption = PromptAdoption::Unavailable;
            }
        }
        apply_open_line_scan_locked(human, boundary_epoch, scan);
        return;
    };
    // issue 264 H3(d)：結案時要交給半行判定的 prompt；目前的半行（或正在送出的位元組）不是給執行中程式的輸入時不需要。
    let needs_settled = (human.human_raw_line_open && human.half_line.program_input)
        || human
            .raw_human_submit
            .as_ref()
            .is_some_and(|submit| submit.lines_in_flight && submit.boundary.0 == epoch);
    let quiet_ns = gate_quiet_ns(human);
    let quiet = human
        .line_quiet
        .get_or_insert_with(|| GateQuiet::new(epoch, published_at, rx_at));
    quiet.observe_rx(rx_at, published_at, quiet_ns, adoption == PromptAdoption::QuietOrCap);
    let prompt_start = prompt_segment(window, segment_start, prompt).map_or(segment_start, |(start, _)| start);
    if quiet.candidate.as_ref().map(|candidate| candidate.prompt_start) != Some(prompt_start) {
        quiet.candidate = Some(QuietCandidate {
            prompt_start,
            settled: needs_settled
                .then(|| settled_prompt(window, segment_start, prompt, epoch, published_at))
                .flatten(),
            since: rx_at,
            adoption,
        });
    } else if let Some(candidate) = quiet.candidate.as_mut() {
        candidate.update_adoption(adoption, rx_at);
    }
    human.quiet_hint.store(true, Ordering::Release);
}

/// issue 364 R2：沒有讓在途 human 行全部結案的掃描結果記帳（邊界、續掃起點、已採用的暫緩後候選）。
fn apply_open_line_scan_locked(
    human: &mut ActorDispatchGateState,
    boundary_epoch: u64,
    scan: PromptCandidateScan,
) {
    if scan.held {
        // 前方仍有被暫緩的中間候選：邊界不動、續掃起點停在它之前，記下其後已採用的候選以免重掃時重算。
        human.human_line_scan = scan.resume;
        human.human_line_adopted.extend(scan.adopted);
    } else if let Some(settled) = scan.settled_end {
        human.human_line_boundary = Some((boundary_epoch, settled));
        human.human_line_scan = None;
        // issue 415（G3）：掃描可能因只關到倒數第二條而停在已採用的尾端候選之前；新邊界之後已採用者仍不得重算。
        human.human_line_adopted.retain(|start| *start >= settled);
    } else {
        human.human_line_scan = scan.resume;
    }
}

/// issue 415：閘門採用的 Q（測試台覆寫優先）。
fn gate_quiet_ns(human: &ActorDispatchGateState) -> u64 {
    #[cfg(feature = "test-fakes")]
    if let Some(value) = human.line_quiet_override_for_test {
        return value;
    }
    human.line_quiet_ns
}

/// issue 415：最後一條 human 行正在結案觀察（候選足夠）。
fn observing_last_line(human: &ActorDispatchGateState) -> bool {
    human.human_lines == 1
        && human
            .line_quiet
            .as_ref()
            .is_some_and(|quiet| quiet.candidate.as_ref().is_some_and(|candidate| {
                candidate.adoption == PromptAdoption::QuietOrCap || quiet.due(gate_quiet_ns(human)).is_some()
            }))
}

/// issue 415：最後一條 human 行曾有足夠的候選（觀察中，或重新分類後不足；B1 把同批的 prompt 前綴遭未完成文字
/// 暫緩也視同先足夠再重新分類）。只給 human TX 判斷在途行數用；閘門與到期一律看
/// [`observing_last_line`]。
///
/// V053-404692d-1：重新分類後不足時也算，否則 human 在這個 prompt 上按 Enter 不開新行，板端回顯的整行
/// （`root@t:/# <命令>`）會成為舊行的中間候選而在新命令執行中開閘。從頭就被暫緩的中間候選（`cat` 印出的樣式行）
/// 仍照原有候選規則結案；B1 只讓其後的 human TX 與分批情形一致。
fn last_line_settled_for_tx(human: &ActorDispatchGateState) -> bool {
    human.human_lines == 1 && human.line_quiet.is_some()
}

/// issue 415：human TX 看到的在途行數。最後一條曾有足夠的候選（[`last_line_settled_for_tx`]）時視同已結案，與 0.5.2
/// 在候選當下結案時相同：新的終止符照常開行（R1）、其後的位元組不算給執行中程式的輸入（issue 264 H3(d)）。閘門本身仍
/// 等觀察結案才開（重新分類後不足時照 W／Cmax 到期）。
fn lines_open_for_tx(human: &ActorDispatchGateState) -> usize {
    human
        .human_lines
        .saturating_sub(usize::from(last_line_settled_for_tx(human)))
}

/// issue 415：結案觀察的到期時刻（最後一條 human 行；不在觀察期時為 `None`）。
fn line_quiet_due(human: &ActorDispatchGateState) -> Option<Mono> {
    if human.human_lines != 1 {
        return None;
    }
    let quiet = human.line_quiet.as_ref()?;
    let due = quiet.due(gate_quiet_ns(human))?;
    Some(due.max(quiet.candidate.as_ref()?.since))
}

/// issue 415（G4）：pending_human 結清觀察的到期時刻。
fn pending_quiet_due(human: &ActorDispatchGateState) -> Option<Mono> {
    if !human.pending_human {
        return None;
    }
    let quiet = human.pending_quiet.as_ref()?;
    let due = quiet.due(gate_quiet_ns(human))?;
    Some(due.max(quiet.candidate.as_ref()?.since))
}

/// issue 415（G1、G4、G7）：`now` 之前已到期的結案觀察，以到期時刻結案（human 行、BC-22 pending_human）。
///
/// 仍有已讀到、尚未發布的 raw 時不結案：那批 RX 在到期前就到了，發布時會重新分類並重算靜置。沒有觀察時只做旗標檢查。
/// 回傳狀態是否改變。
fn settle_due_quiet_locked(human: &mut ActorDispatchGateState, window: &RxWindow, now: Mono) -> bool {
    if human.line_quiet.is_none() && human.pending_quiet.is_none() {
        return false;
    }
    if window.raw_publication_pending > 0 {
        return false;
    }
    let mut changed = false;
    if line_quiet_due(human).is_some_and(|due| now >= due) {
        close_observed_line_locked(human);
        changed = true;
    }
    if let Some(due) = pending_quiet_due(human).filter(|due| now >= *due) {
        settle_pending_at_locked(human, due);
        changed = true;
    }
    if human.human_lines != 1 {
        human.line_quiet = None;
    }
    if !human.pending_human {
        human.pending_quiet = None;
    }
    sync_quiet_hint(human);
    changed
}

/// issue 415：結案觀察中的最後一條 human 行（issue 364 的「最後一條結案」處理）。human 在它的 prompt 上送出新的一行時，
/// 候選經重新分類後不足者也由此結掉（V053-404692d-1，沒有採用的 prompt 交給半行判定）。
///
/// issue 264 H3(d)：目前的半行（或正在送出的 raw human 位元組）是給執行中程式的輸入時，交出採用的 prompt；200 ms 的判定
/// 由該 prompt 的發布時刻起算（G5）。
fn close_observed_line_locked(human: &mut ActorDispatchGateState) {
    let quiet = human.line_quiet.take();
    let epoch = quiet.as_ref().map(|quiet| quiet.epoch);
    let settled = quiet
        .and_then(|quiet| quiet.candidate)
        .and_then(|candidate| candidate.settled);
    human.human_lines = 0;
    let half_line = human.human_raw_line_open && human.half_line.program_input;
    let submitting = human
        .raw_human_submit
        .as_ref()
        .is_some_and(|submit| submit.lines_in_flight && Some(submit.boundary.0) == epoch);
    if let Some(submit) = human.raw_human_submit.as_mut().filter(|_| submitting) {
        submit.closed = settled.clone();
    }
    if half_line {
        human.half_line.settled = settled;
    }
    human.human_line_boundary = None;
    human.human_line_scan = None;
    human.human_line_adopted.clear();
    human.human_line_client = None;
    human.line_quiet_rejudged_at = None;
}

/// issue 415（G4）：pending_human 在到期時刻 `at` 結清；`PromptSettled` 的事件時間為到期時刻（不早於已記錄的事件）。
fn settle_pending_at_locked(human: &mut ActorDispatchGateState, at: Mono) {
    #[cfg(feature = "test-fakes")]
    { human.pending_settled_at_for_test = Some(at); }
    human.pending_quiet = None;
    human.pending_human = false;
    human.pending_clear_echo = false;
    human.pending_human_epoch = None;
    human.pending_human_rx_offset = None;
    human.pending_human_scan = None;
    let at = human
        .human_state_events
        .back()
        .map_or(at, |event| at.max(event.mono_ns));
    push_human_state_event(human, at, HumanStateEventKind::PromptSettled);
}

/// BC-22：human TX 之後的 prompt 候選讓 pending_human 結清。
///
/// issue 415（G4）：候選只開始（或延續）結清觀察，與 human 行同一套時機；實際結清在 [`settle_due_quiet_locked`]。
fn settle_pending_human_locked(
    human: &mut ActorDispatchGateState,
    window: &RxWindow,
    prompt: Option<&PyRegex>,
    epoch: u64,
    rx_at: Mono,
    published_at: Mono,
) {
    if human.human_in_flight != 0 || !human.pending_human {
        return;
    }
    let Some(boundary_epoch) = human.pending_human_epoch else {
        return;
    };
    let Some(rx_offset) = human.pending_human_rx_offset else {
        return;
    };
    let Some(prompt) = prompt else {
        return;
    };
    if boundary_epoch != epoch || window.watermark.0 != boundary_epoch {
        return;
    }
    // G-11：與 human 行結案（R2）同一個 prompt 候選分類器、同一個 RX 發布時點。
    // 只需一個候選即結清（limit=1），不必記錄已採用的候選。
    let scan = scan_prompt_candidates_with_clear_echo(
        window, rx_offset, human.pending_human_scan, &[], prompt, 1, human.pending_clear_echo,
    );
    let adoption = if scan.adopted.is_empty() { PromptAdoption::CapOnly } else { PromptAdoption::QuietOrCap };
    let Some(segment_start) = scan.adopted.first().copied().or(scan.held_start) else {
        human.pending_human_scan = scan.resume;
        // B1／B5：與 human 行共用同一個掃描結果，批次切分不影響 pending 狀態。
        if scan.reclassified {
            human.pending_quiet.get_or_insert_with(|| GateQuiet::new(epoch, published_at, rx_at));
            sync_quiet_hint(human);
        }
        let quiet_ns = gate_quiet_ns(human);
        if let Some(quiet) = human.pending_quiet.as_mut() {
            quiet.observe_rx(rx_at, published_at, quiet_ns, false);
            if let Some(candidate) = quiet.candidate.as_mut() {
                candidate.adoption = PromptAdoption::Unavailable;
            }
        }
        return;
    };
    let quiet_ns = gate_quiet_ns(human);
    let quiet = human
        .pending_quiet
        .get_or_insert_with(|| GateQuiet::new(epoch, published_at, rx_at));
    quiet.observe_rx(rx_at, published_at, quiet_ns, adoption == PromptAdoption::QuietOrCap);
    let prompt_start = prompt_segment(window, segment_start, prompt).map_or(segment_start, |(start, _)| start);
    if quiet.candidate.as_ref().map(|candidate| candidate.prompt_start) != Some(prompt_start) {
        quiet.candidate = Some(QuietCandidate {
            prompt_start,
            settled: None,
            since: rx_at,
            adoption,
        });
    } else if let Some(candidate) = quiet.candidate.as_mut() {
        candidate.update_adoption(adoption, rx_at);
    }
    human.quiet_hint.store(true, Ordering::Release);
}

fn record_human_tx_unknown_locked(
    human: &mut ActorDispatchGateState,
    raw_input: bool,
    client_id: Option<&str>,
    rx_offset: u64,
    epoch: u64,
    mono_ns: Mono,
) {
    human.human_tx_generation = human.human_tx_generation.saturating_add(1);
    human.pending_human = true;
    human.pending_clear_echo = false;
    human.last_human_tx_mono = Some(mono_ns);
    human.pending_quiet = None;
    let (boundary_epoch, boundary_offset) =
        advance_pending_human_boundary(human, epoch, rx_offset);
    human.human_tx_epoch = Some(boundary_epoch);
    human.last_human_tx_rx_offset = boundary_offset;
    sync_quiet_hint(human);
    if raw_input {
        open_half_line_unknown_locked(human, client_id);
    }
    push_human_state_event(human, mono_ns, HumanStateEventKind::TxRegistered);
}

/// issue 264 H3(c)：Ctrl-C。
const CTRL_C: u8 = 0x03;

/// issue 264 H3(a)：清行位元組（CR、LF、Ctrl-U）。
fn is_half_line_clear_byte(byte: u8) -> bool {
    matches!(byte, b'\r' | b'\n' | 0x15)
}

/// issue 264 H3：結束半行（`human_raw_line_open` 與所有輔助欄位歸零；已套用的 TX 記帳保留）。
fn end_half_line_locked(human: &mut ActorDispatchGateState) {
    human.human_raw_line_open = false;
    let observed = human.half_line.observed;
    human.half_line = HalfLineAux {
        observed,
        ..HalfLineAux::default()
    };
}

/// issue 264 H1：寫入結果不明的 raw human TX 保守視為開啟半行；不採用其中的清行、Ctrl-C 與程式輸入判定。
fn open_half_line_unknown_locked(human: &mut ActorDispatchGateState, client_id: Option<&str>) {
    if !human.human_raw_line_open || human.half_line.client.is_none() {
        human.half_line.client = client_id.map(str::to_string);
    }
    human.human_raw_line_open = true;
    human.half_line.program_input = false;
    human.half_line.ctrl_c = None;
    human.half_line.ctrl_c_scan = None;
    human.half_line.settled = None;
}

/// issue 264 規則 E：這筆 TX 由目前連線之前的連線送出，寫入回報不得改動目前世代的閘門狀態。所有寫入回報路徑
/// （[`RxShared::finish_human_raw_tx`]、[`RxShared::finish_command_tx`]、[`RxShared::finish_lease_tx`]）共用。
///
/// `writer_epoch` 是送出當下由 Fence 核對過的 permit 世代，隨 TX 帶到回報；不從回報當下的共用欄位推得。世代只增不減，
/// 而且接管新世代之後才有新 writer 的 TX，因此只需分辨「較舊」，與 [`human_boundary_after_submit`] 相同。
fn tx_from_stale_epoch(human: &ActorDispatchGateState, writer_epoch: u64) -> bool {
    human
        .active_rx_epoch
        .is_some_and(|active| writer_epoch < active)
}

/// issue 264：寫入結果已回報，清除該作業的送出前脈絡；其他作業的脈絡不動。
fn clear_raw_human_submit_locked(
    human: &mut ActorDispatchGateState,
    line: Option<HumanLineTx<'_>>,
) {
    if human.raw_human_submit.as_ref().map(|submit| submit.op_id) == line.map(|line| line.op_id) {
        human.raw_human_submit = None;
    }
}

/// issue 264：raw human TX 回報時使用的送出前脈絡。查無同一筆作業的紀錄，或送出之後連線世代已變時，退回回報當下的
/// 邊界與狀態（舊世代的候選不得採用）。
fn raw_human_submit_locked(
    human: &ActorDispatchGateState,
    line: Option<HumanLineTx<'_>>,
    reported: (u64, u64),
) -> RawHumanSubmit {
    let op_id = line.map_or(0, |line| line.op_id);
    human
        .raw_human_submit
        .as_ref()
        .filter(|submit| line.is_some() && submit.op_id == op_id && submit.boundary.0 == reported.0)
        .cloned()
        .unwrap_or(RawHumanSubmit {
            op_id,
            boundary: reported,
            lines_in_flight: lines_open_for_tx(human) > 0,
            closed: None,
            client: None,
        })
}

/// issue 264 H1／H3：套用一段被 UART 接受的 raw human（owner console 或回放）位元組。
///
/// 最後一個清行位元組之後沒有其他位元組時半行結束（H3(a)(b)）；否則半行在途：本段含清行位元組或原本沒有半行時
/// 是新的半行（記下開啟的 client），human 又送出位元組時取消先前的 200 ms 判定等待（H3(d)）；本段以 Ctrl-C 結尾時
/// 等送出前邊界之後的 prompt 候選，其他結尾使先前的 Ctrl-C 作廢（H3(c)）；送出當下已有 human 行在途者視為給執行中
/// 程式的輸入，若那些行在回報之前已經結案，就從結案的 prompt 起算 200 ms（H3(d)）。須在 human 行記帳之後呼叫。
fn apply_half_line_bytes_locked(
    human: &mut ActorDispatchGateState,
    bytes: &[u8],
    client_id: Option<&str>,
    submit: &RawHumanSubmit,
) {
    if bytes.is_empty() {
        return;
    }
    human.raw_human_tx_seq = human.raw_human_tx_seq.saturating_add(1);
    let last_clear = bytes.iter().rposition(|byte| is_half_line_clear_byte(*byte));
    let tail = last_clear.map_or(bytes, |index| &bytes[index + 1..]);
    human.pending_clear_echo = bytes.last() == Some(&0x15);
    if tail.is_empty() {
        end_half_line_locked(human);
        return;
    }
    if last_clear.is_some() || !human.human_raw_line_open {
        end_half_line_locked(human);
        human.half_line.client = client_id.map(str::to_string);
    }
    let closed = submit.closed.clone().filter(|_| human.human_lines == 0);
    human.human_raw_line_open = true;
    // issue 415：曾有足夠候選的最後一條視同已結案；但送出時它尚未有候選（`submit.lines_in_flight`）、回報前才有者，
    // 這些位元組仍是給執行中程式的輸入，觀察結案時由採用的 prompt 起算 200 ms（與 0.5.2 在送出期間結案時相同）。
    let observed_since_submit = last_line_settled_for_tx(human) && submit.lines_in_flight;
    human.half_line.program_input =
        lines_open_for_tx(human) > 0 || observed_since_submit || closed.is_some();
    human.half_line.settled = closed;
    // C4：Ctrl-C 沿用半行規則 3，等此 TX 邊界之後的 prompt，不受 B4 重新分類影響。
    human.half_line.ctrl_c = (tail.last() == Some(&CTRL_C)).then_some(submit.boundary);
    human.half_line.ctrl_c_scan = None;
}

/// issue 264 H3(c)：Ctrl-C 邊界之後出現 prompt 候選（與 human 行結案同一個分類器）即結束半行。
fn settle_half_line_ctrl_c_locked(
    human: &mut ActorDispatchGateState,
    window: &RxWindow,
    prompt: Option<&PyRegex>,
    epoch: u64,
) {
    if !human.human_raw_line_open {
        return;
    }
    let (Some((boundary_epoch, boundary)), Some(prompt)) = (human.half_line.ctrl_c, prompt) else {
        return;
    };
    if boundary_epoch != epoch || window.watermark.0 != epoch {
        return;
    }
    let from = boundary.max(window.epoch_start);
    let scan = scan_prompt_candidates(window, from, human.half_line.ctrl_c_scan, &[], prompt, 1);
    if scan.adopted.is_empty() {
        human.half_line.ctrl_c_scan = scan.resume;
    } else {
        end_half_line_locked(human);
    }
}

/// issue 264 H3(d)：追加新 RX 之前，先把已期滿、尚未取用的判定依目前（期滿當下）的 RX 定下來。
fn freeze_due_half_line_judgement_locked(
    human: &mut ActorDispatchGateState,
    window: &RxWindow,
    now: Mono,
) {
    let closed = human
        .raw_human_submit
        .as_mut()
        .and_then(|submit| submit.closed.as_mut());
    // issue 415（G5）：結案觀察中的候選也一樣；觀察以飢餓上限 C 結案時，判定仍只依 prompt 發布＋200 ms 當下的 RX。
    let observed = human
        .line_quiet
        .as_mut()
        .and_then(|quiet| quiet.candidate.as_mut())
        .and_then(|candidate| candidate.settled.as_mut());
    for settled in human
        .half_line
        .settled
        .as_mut()
        .into_iter()
        .chain(closed)
        .chain(observed)
    {
        if settled.redisplayed.is_none()
            && settled.epoch == window.watermark.0
            && now >= settled.due()
        {
            settled.redisplayed = Some(half_line_redisplayed(window, settled));
        }
    }
}

/// issue 264 H3(d)：由讓 human 行結案的候選段取得 prompt 字面。
///
/// 候選一律由批 0 分類器認定。同一段的 prompt 之後可能已接著先打好的內容，而且內容本身也以 prompt 符號結尾（例如
/// `echo # `），使整段都被採用；因此取分類器單獨也會採用的最短前綴。E1 的身分與字面共用實際含 prompt 的重畫起點。
fn settled_prompt(
    window: &RxWindow,
    segment_start: u64,
    prompt: &PyRegex,
    epoch: u64,
    published_at: Mono,
) -> Option<SettledPrompt> {
    let (prompt_start, line) = prompt_segment(window, segment_start, prompt)?;
    let blank = |ch: char| matches!(ch, ' ' | '\t');
    let symbol = |ch: char| matches!(ch, '#' | '$' | '>' | '%');
    let shortest = line
        .char_indices()
        // 分類器只採用以 prompt 符號（可再接空白）結尾的片段。
        .skip_while(|(_, ch)| !symbol(*ch))
        .filter(|(_, ch)| symbol(*ch) || blank(*ch))
        .take(PROMPT_CUTS_MAX)
        .map(|(index, ch)| index + ch.len_utf8())
        .find(|end| {
            crate::command_completion::human_line_prompt_candidate(&line[..*end], prompt)
                && has_visible_text(&displayed_line(&line[..*end]))
        });
    let (literal, end) = match shortest {
        Some(end) => {
            let end = line.len() - line[end..].trim_start_matches(blank).len();
            (displayed_line(&line[..end]), end)
        }
        // 沒有獨立 prompt 前綴時，字面仍限於實際採用的重畫範圍。
        None => (displayed_line(line), line.len()),
    };
    Some(SettledPrompt {
        epoch,
        end: prompt_start.saturating_add(line[..end].chars().count() as u64),
        literal,
        published_at,
        redisplayed: None,
    })
}

/// E1／E2：掃描仍以換行段記帳，human 行與 pending 的身分取最後一個含 prompt 的重畫起點。
/// 行首、非行尾 CR、CSI G／1G 之後皆可起畫；最後的 log 重畫沒有 prompt 時沿用前一個，
/// 保留該 prompt 的發布時刻與已定下的半行判定。字面相同但原始 RX 位置不同仍是新身分。
/// 相鄰起點界定各次重畫的範圍，不跨重畫拼接文字作為 prompt 證據。
fn prompt_segment<'a>(window: &'a RxWindow, segment_start: u64, prompt: &PyRegex) -> Option<(u64, &'a str)> {
    let skipped = usize::try_from(segment_start.checked_sub(window.trimmed)?).ok()?;
    let (start, _) = window.text.char_indices().nth(skipped)?;
    let segment = window.text[start..]
        .split('\n')
        .next()?
        .trim_end_matches('\r');
    let mut end = segment.len();
    let (redraw, text) = segment.char_indices().rev().filter_map(|(index, ch)| {
        match ch {
            '\r' => Some(index + 1),
            '\u{1b}' if segment[index..].starts_with("\x1b[G") => Some(index + 3),
            '\u{1b}' if segment[index..].starts_with("\x1b[1G") => Some(index + 4),
            _ => None,
        }
    }).chain(std::iter::once(0)).find_map(|start| {
        let text = &segment[start..end];
        end = start;
        (crate::command_completion::human_line_reclassified_candidate(text, prompt)
            || crate::command_completion::human_line_prompt_candidate(text, prompt))
            .then_some((start, text))
    })?;
    Some((segment_start.saturating_add(segment[..redraw].chars().count() as u64), text))
}

/// [`settled_prompt`] 試切的次數上限：呼叫端持有 RX window 鎖，沒有換行的長行不得逐一試完。
const PROMPT_CUTS_MAX: usize = 64;

/// issue 264 H3(d)：prompt 之後的 RX 是否把先打好的內容重新顯示在板子最後一個未換行的行上。
///
/// - 候選還在該行上：候選之後有可見文字即是；該行被 CR 重畫時，扣掉重畫的 prompt 再看。
/// - 已換行（或候選已被視窗裁掉）：該行以同一個 prompt 字面開頭、其後有可見文字才是；雜訊行、空行都不是。
fn half_line_redisplayed(window: &RxWindow, settled: &SettledPrompt) -> bool {
    let line_start = window.text.rfind('\n').map_or(0, |index| index + 1);
    let line = &window.text[line_start..];
    let shown = displayed_line(line);
    let line_offset = window
        .trimmed
        .saturating_add(window.text[..line_start].chars().count() as u64);
    if settled.epoch != window.watermark.0 || settled.end < line_offset {
        return text_after_prompt(&shown, &settled.literal).is_some_and(has_visible_text);
    }
    let before: String = line
        .chars()
        .take((settled.end - line_offset) as usize)
        .collect();
    text_after_prompt(&shown, &displayed_line(&before))
        .or_else(|| text_after_prompt(&shown, &settled.literal))
        .map_or_else(|| has_visible_text(&shown), has_visible_text)
}

/// 畫面上的一行扣掉開頭 prompt 之後的文字；不以該 prompt 開頭時為 `None`。prompt 結尾的空白可以沒有顯示。
///
/// `prompt` 取自候選所在的行，前面可能黏著 tty 在程式執行中就回顯的先打內容（`ecroot@t:/# `）。之後單獨再次出現的
/// prompt 不帶這段回顯，因此也接受 `prompt` 的後半段，條件是其後沒有文字，或接著的正是前半段所回顯的內容。
fn text_after_prompt<'a>(shown: &'a str, prompt: &str) -> Option<&'a str> {
    if !has_visible_text(prompt) {
        return None;
    }
    if let Some(text) = shown.strip_prefix(prompt) {
        return Some(text);
    }
    prompt.char_indices().find_map(|(index, _)| {
        let (echo, bare) = prompt.split_at(index);
        if !has_visible_text(bare) {
            return None;
        }
        if shown.trim_end() == bare.trim_end() {
            return Some("");
        }
        shown
            .strip_prefix(bare)
            .filter(|text| has_visible_text(text) && echo.trim_end().ends_with(text.trim_end()))
    })
}

fn has_visible_text(text: &str) -> bool {
    text.chars().any(|ch| !ch.is_whitespace())
}

/// 一個未換行的 RX 行顯示在終端機上的文字。
///
/// shell 的行編輯會以 CR 重畫整行、以退格與清除序列刪字，原始位元組的先後不等於畫面。這裡是單行模型，處理會改變這
/// 一行文字或游標欄位的控制：
/// - 游標：CR、退格、TAB、CSI `C`／`a`、`D`、`G`／`` ` ``、`H`／`f`（只看欄）、`I`、`Z`；儲存與還原 ESC `7`／`8`、
///   CSI `s`／`u`。這一行沒有儲存過就還原時不動：儲存的位置在別行，欄位不明。
/// - 清除與編輯：CSI `K`、`J`（`3J` 只清捲動緩衝區，不影響畫面）、`X`、`P`、`@`、`b`，插入模式 CSI `4h`／`4l`，ESC `c`。
///
/// 其他控制序列不顯示也不影響文字，行尾尚未收完的序列視為不顯示。寬字元佔兩格，零寬字元不佔格。不追蹤游標所在的列：
/// 移到別列再寫的文字（例如全螢幕程式的狀態列）視為寫在這一行。
fn displayed_line(raw: &str) -> String {
    // `None` 為寬字元的第二格。
    let mut cells: Vec<Option<char>> = Vec::new();
    let mut column = 0usize;
    let mut saved_column = None;
    let mut insert_mode = false;
    let mut last_char = None;
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => column = 0,
            '\u{08}' => column = column.saturating_sub(1),
            '\t' => column = (column / 8 + 1) * 8,
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    let mut params = String::new();
                    let Some(action) = chars.by_ref().find(|ch| {
                        params.push(*ch);
                        ('@'..='~').contains(ch)
                    }) else {
                        break;
                    };
                    params.pop();
                    // CSI ? J、CSI ? K 清除未受保護的文字，與沒有前綴時相同；其他帶 private 前綴或中間位元組的是另一組
                    // 功能（例如 CSI ? u 查詢鍵盤協定）。
                    if matches!(action, 'J' | 'K') && params.starts_with('?') {
                        params.remove(0);
                    }
                    if !params.chars().all(|ch| ch.is_ascii_digit() || ch == ';') {
                        continue;
                    }
                    let param = |index: usize| {
                        let value = params
                            .split(';')
                            .nth(index)
                            .filter(|value| !value.is_empty())?;
                        // 只可能因位數過多而失敗。
                        Some(value.parse::<usize>().unwrap_or(usize::MAX))
                    };
                    // 參數來自板端：單次的格數與累計的行長都不超過上限。
                    let count = param(0).unwrap_or(1).clamp(1, DISPLAY_COLUMNS_MAX);
                    let forward = |to: usize| to.min(DISPLAY_COLUMNS_MAX).max(column);
                    match action {
                        'C' | 'a' => column = forward(column + count),
                        'D' => column = column.saturating_sub(count),
                        'G' | '`' => column = count - 1,
                        'H' | 'f' => {
                            column = param(1).unwrap_or(1).clamp(1, DISPLAY_COLUMNS_MAX) - 1
                        }
                        'I' => column = forward((column / 8 + count) * 8),
                        'Z' => column = (column.div_ceil(8).saturating_sub(count)) * 8,
                        's' if params.is_empty() => saved_column = Some(column),
                        'u' if params.is_empty() => column = saved_column.unwrap_or(column),
                        'h' | 'l' if params.split(';').any(|mode| mode == "4") => {
                            insert_mode = action == 'h';
                        }
                        'X' => blank_cells(&mut cells, column, column + count),
                        'P' => {
                            blank_cells(&mut cells, column, column + count);
                            let from = column.min(cells.len());
                            let to = (column + count).min(cells.len());
                            cells.drain(from..to);
                        }
                        '@' => insert_blank_cells(&mut cells, column, count),
                        'b' => {
                            let Some(ch) = last_char else { continue };
                            let end = forward(column + count * char_width(ch));
                            if insert_mode {
                                insert_blank_cells(&mut cells, column, end - column);
                            }
                            while column < end {
                                column = put_char(&mut cells, column, ch);
                            }
                        }
                        'K' | 'J' => match param(0).unwrap_or(0) {
                            0 => {
                                blank_cells(&mut cells, column, usize::MAX);
                                cells.truncate(column);
                            }
                            1 => blank_cells(&mut cells, 0, column + 1),
                            2 => cells.clear(),
                            _ => {}
                        },
                        _ => {}
                    }
                }
                Some('7') => saved_column = Some(column),
                Some('8') => column = saved_column.unwrap_or(column),
                Some('c') => {
                    cells.clear();
                    column = 0;
                    saved_column = None;
                    insert_mode = false;
                }
                // OSC、DCS 等字串：到 BEL 或 ST（ESC \）為止。
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    let mut escaped = false;
                    if !chars.by_ref().any(|ch| {
                        let ends = ch == '\u{07}' || (escaped && ch == '\\');
                        escaped = ch == '\u{1b}';
                        ends
                    }) {
                        break;
                    }
                }
                // 字元集指定等帶中間位元組的序列：到結尾位元組為止。
                Some(' '..='/') => {
                    let ended = chars.by_ref().any(|ch| ('0'..='~').contains(&ch));
                    if !ended {
                        break;
                    }
                }
                _ => {}
            },
            ch if ch.is_control() || is_zero_width_char(ch) => {}
            ch => {
                if insert_mode {
                    insert_blank_cells(&mut cells, column, char_width(ch));
                }
                column = put_char(&mut cells, column, ch);
                last_char = Some(ch);
            }
        }
    }
    cells.into_iter().flatten().collect()
}

/// [`displayed_line`]：在 `column` 覆寫一個字元，回傳寫入後的游標位置。
fn put_char(cells: &mut Vec<Option<char>>, column: usize, ch: char) -> usize {
    let end = column + char_width(ch);
    if cells.len() < end {
        cells.resize(end, Some(' '));
    }
    blank_cells(cells, column, end);
    cells[column] = Some(ch);
    cells[column + 1..end].fill(None);
    end
}

/// [`displayed_line`]：把 `from..to` 變成空白，其他格不動；只切到寬字元的一半時，另一半也變成空白。
fn blank_cells(cells: &mut [Option<char>], from: usize, to: usize) {
    let to = to.min(cells.len());
    if from >= to {
        return;
    }
    // 起點是第二格時連同前一格，終點之後是第二格時連同後一格。
    let from = from - usize::from(cells[from].is_none());
    let to = to + usize::from(cells.get(to).is_some_and(Option::is_none));
    cells[from..to].fill(Some(' '));
}

/// [`displayed_line`]：在 `column` 插入空白，其後的文字右移；推出行長上限的文字捨去。
fn insert_blank_cells(cells: &mut Vec<Option<char>>, column: usize, count: usize) {
    if column >= cells.len() {
        return;
    }
    if cells[column].is_none() {
        blank_cells(cells, column, column + 1);
    }
    let limit = cells.len().max(DISPLAY_COLUMNS_MAX);
    cells.splice(column..column, std::iter::repeat_n(Some(' '), count));
    cells.truncate(limit);
}

/// [`displayed_line`] 接受的游標位置上限：避免異常的 CSI 參數配置過大的行。
const DISPLAY_COLUMNS_MAX: usize = 4096;

fn char_width(ch: char) -> usize {
    1 + usize::from(is_wide_char(ch))
}

/// 不佔格的字元：組合附加符號、零寬空白與連接符、變體選擇符。
fn is_zero_width_char(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x20D0..=0x20FF
            | 0x3099..=0x309A
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xFEFF
            | 0xE0100..=0xE01EF
    )
}

/// 在終端機上佔兩格的字元（東亞寬字元與常見 emoji）。
fn is_wide_char(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD
    )
}

fn push_human_state_event(
    human: &mut ActorDispatchGateState,
    mono_ns: Mono,
    kind: HumanStateEventKind,
) {
    if human.completion_capture_op_id.is_none() {
        return;
    }
    human.human_state_events.push_back(HumanStateEvent {
        mono_ns,
        kind,
        state: HumanTxState {
            generation: human.human_tx_generation,
            epoch: human.human_tx_epoch,
            rx_offset: human.last_human_tx_rx_offset,
            raw_line_open: human.human_raw_line_open,
            pending_human: human.pending_human,
        },
    });
}

/// issue 364：human 行狀態快照（actor 判斷閘門用）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HumanLineSnapshot {
    pub(crate) lines: usize,
    /// issue 264：半行在途（閘門用；H7 的測試 hook 可讓閘門忽略）。
    pub(crate) half_line: bool,
    /// issue 415（G6）：最後一條 human 行在結案觀察中（候選已足夠、靜置 Q 或飢餓上限 C 未滿）。
    pub(crate) observing: bool,
    /// 在途 human 行的開行 client；沒有 human 行、只有半行時為開啟半行的 client（H2）。
    pub(crate) client_id: Option<String>,
    pub(crate) last_human_tx_mono: Option<Mono>,
    /// H3(d)：半行正在等 200 ms 判定時的判定時刻（尚未到期）；issue 415：結案觀察中為觀察的到期時刻。
    pub(crate) settle_due: Option<Mono>,
    /// H3(d)：最近一次判定半行仍在途的判定時刻；issue 415：結案觀察經重新分類而中止的時刻（取兩者較晚者）。
    pub(crate) settled_at: Option<Mono>,
}

impl HumanLineSnapshot {
    /// issue 364／264 H2：human 行在途或半行在途任一成立。
    pub(crate) fn in_flight(&self) -> bool {
        self.lines > 0 || self.half_line
    }
}

/// reader thread 的依賴（Task 10 Produces）。
pub struct ReaderCtx {
    pub com: String,
    pub epoch: u64,
    pub wal: Arc<WalWriter>,
    pub rx: Arc<RxShared>,
    pub sentinel: Option<Box<dyn ConsoleIo>>,
    pub data: crate::mailbox::DataSender,
    pub control: crate::mailbox::ControlSender,
    pub clock: Arc<dyn Clock>,
    /// P6 增補 #21：RX 於 WAL 之後 `try_send` 給 ConsoleHub（`None`＝無 hub；P6 起 `sentinel` 一律 `None`）。
    pub hub: Option<crate::human_console::hub::HubTap>,
}

/// reader thread 結束時交回的資源（讀取錯誤與 reader 本體，供 IoWorker 收尾）。
pub struct ReaderExit {
    pub reader: Box<dyn SerialReader>,
    pub sentinel: Option<Box<dyn ConsoleIo>>,
    pub error: Option<PalError>,
    /// 最後一筆成功排入 mailbox data lane 的 RX watermark。
    pub rx_seq: u64,
    pub unrecorded: Vec<EvidenceGap>,
}

/// 啟動 reader thread（Task 10）：讀取 → WAL → RX 視窗 → data lane；`stop` 為協作式停止旗標。
pub fn spawn_reader(
    reader: Box<dyn SerialReader>,
    ctx: ReaderCtx,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<ReaderExit> {
    spawn_reader_observed(reader, ctx, stop, Vec::new())
}

/// 同 [`spawn_reader`]，另帶 RX 觀察者（P7 Task 16-wire，DF-15）：每個 chunk 在 WAL append 之後依序以該 chunk 的
/// `WalAppend.seq` 呼叫；清單於 reader 建立時固定（熱路徑不加鎖）。
pub fn spawn_reader_observed(
    reader: Box<dyn SerialReader>,
    ctx: ReaderCtx,
    stop: Arc<AtomicBool>,
    observers: Vec<Arc<dyn RxObserver>>,
) -> std::thread::JoinHandle<ReaderExit> {
    spawn_reader_inner(
        reader,
        ctx,
        stop,
        None,
        Arc::new(|line| crate::daemon_log::line(crate::daemon_log::Level::Warning, &line)),
        observers,
    )
}

#[cfg(feature = "test-fakes")]
pub fn spawn_reader_with_test_hooks(
    reader: Box<dyn SerialReader>,
    ctx: ReaderCtx,
    stop: Arc<AtomicBool>,
    after_rx_append: Arc<dyn Fn() + Send + Sync>,
    warning_sink: Arc<dyn Fn(&str) + Send + Sync>,
) -> std::thread::JoinHandle<ReaderExit> {
    spawn_reader_inner(
        reader,
        ctx,
        stop,
        Some(after_rx_append),
        warning_sink,
        Vec::new(),
    )
}

/// r2f4 時序測試：reader 已取得非空 read、遮罩尚未開始時暫停。
#[cfg(feature = "test-fakes")]
pub fn spawn_reader_with_r2f4_pre_mask_hook(
    reader: Box<dyn SerialReader>,
    ctx: ReaderCtx,
    stop: Arc<AtomicBool>,
    before_mask: Arc<dyn Fn() + Send + Sync>,
) -> std::thread::JoinHandle<ReaderExit> {
    ctx.rx
        .r2f4_set_before_mask_hook_for_test(Some(before_mask));
    spawn_reader_inner(
        reader,
        ctx,
        stop,
        None,
        Arc::new(|line| crate::daemon_log::line(crate::daemon_log::Level::Warning, &line)),
        Vec::new(),
    )
}

fn spawn_reader_inner(
    mut reader: Box<dyn SerialReader>,
    mut ctx: ReaderCtx,
    stop: Arc<AtomicBool>,
    after_rx_append: Option<Arc<dyn Fn() + Send + Sync>>,
    warning_sink: Arc<dyn Fn(&str) + Send + Sync>,
    observers: Vec<Arc<dyn RxObserver>>,
) -> std::thread::JoinHandle<ReaderExit> {
    ctx.rx.set_reader_tick_sender(ctx.control.clone());
    // 測試決定性（二）：reader 是靜止判定的單位；在交出端登記，執行緒啟動之前即算忙。
    #[cfg(feature = "test-fakes")]
    let settle_unit = ctx
        .clock
        .settle_tracker()
        .map(|tracker| tracker.unit(format!("reader {}#{}", ctx.com, ctx.epoch)));
    std::thread::Builder::new()
        .name(format!("serialwrap-rx-{}-{}", ctx.com, ctx.epoch))
        .spawn(move || {
            #[cfg(feature = "test-fakes")]
            let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
            let mut sentinel = std::mem::take(&mut ctx.sentinel);
            let mut buf = [0u8; 8192];
            let mut error = None;
            let mut check_idle_after_io = false;
            // C9：平台能便宜地短暫等待時才合併低速 RX；舊式 sentinel 直接由 reader 輸出，不合併。
            let may_hold = reader.supports_short_wait() && sentinel.is_none();
            if may_hold {
                ctx.rx.install_rx_hold(crate::rx_hold::HoldSink {
                    com: ctx.com.clone(),
                    epoch: ctx.epoch,
                    wal_owner: ctx.wal.rx_owner(),
                    wal: ctx.wal.clone(),
                    clock: ctx.clock.clone(),
                    hub: ctx.hub.as_ref().map(|hub| hub.share()),
                    data: ctx.data.clone(),
                    observers: observers.clone(),
                    after_rx_append: after_rx_append.clone(),
                    warning_sink: warning_sink.clone(),
                });
            }
            let mut publisher = ReaderPublisher {
                may_hold,
                ctx: &ctx,
                stop: &stop,
                after_rx_append: after_rx_append.as_ref(),
                warning_sink: warning_sink.as_ref(),
                observers: &observers,
                sentinel: &mut sentinel,
                rx_seq: 0,
                queued_rx_seq: 0,
                unrecorded: Vec::new(),
                rx_event_gap_overflow_logged: false,
                rx_event_gaps: 0,
                deferred_rx: VecDeque::new(),
            };

            loop {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                if drain_reader_requests(
                    reader.as_mut(),
                    &ctx,
                    &stop,
                    &mut publisher,
                    &mut buf,
                    &mut error,
                ) {
                    break;
                }
                let held_wait = match publisher.held_wait() {
                    Ok(wait) => wait,
                    Err(ReceiverGone) => break,
                };
                let human_window_generation = ctx.rx.human_window_generation();
                let read_in_flight = ctx.rx.begin_reader_read();
                #[cfg(feature = "test-fakes")]
                let settle_hint = ctx
                    .rx
                    .reader_settle_hint_for_test(!publisher.deferred_rx.is_empty());
                // 先記錄／訂閱外部變更，再取期限；waker 的黏著通知涵蓋檢查與停放間的變動。
                // 舊式 sentinel 沒有可合併的事件來源，僅該相容路徑保留原週期。
                // RX／控制事件後，開啟中或已到期的窗口只補一次非阻塞讀空確認，不另排輪詢。
                #[cfg(feature = "test-fakes")]
                let test_probe = ctx.rx.r2f4_idle_probe_requested.load(Ordering::Acquire);
                #[cfg(not(feature = "test-fakes"))]
                let test_probe = false;
                let timeout = if test_probe || (std::mem::take(&mut check_idle_after_io)
                    && ctx.rx.reader_needs_idle_confirmation(ctx.clock.mono_ns()))
                {
                    Some(Duration::ZERO)
                } else if publisher.sentinel.is_some() {
                    Some(ctx.rx.reader_wait(ctx.clock.mono_ns()).unwrap_or(IO_POLL).min(IO_POLL))
                } else {
                    ctx.rx.reader_wait(ctx.clock.mono_ns())
                };
                // C9：有保留的 RX 才設窗口期限；沒有就照原本的期限等待，閒置時不多醒來。
                let timeout = match (timeout, held_wait) {
                    (Some(timeout), Some(held)) => Some(timeout.min(held)),
                    (timeout, held) => timeout.or(held),
                };
                let read = reader.read(&mut buf, timeout);
                // 窗口到期（只由保留期限決定的等待），或讀不到資料、出錯：先發布保留的 RX。
                let flush = match &read {
                    Ok(ReadOutcome::Data(count)) => *count == 0,
                    Ok(ReadOutcome::Woken) => false,
                    Ok(ReadOutcome::TimedOut) => held_wait.is_some() && timeout == held_wait,
                    _ => true,
                };
                if flush && publisher.flush_held() {
                    break;
                }
                #[cfg(feature = "test-fakes")]
                drop(settle_hint);
                match read {
                    Ok(ReadOutcome::Data(0)) => {
                        drop(read_in_flight);
                        if publisher.flush_secret_echo() {
                            break;
                        }
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        if publisher.settle_human_window_if_idle(human_window_generation) {
                            break;
                        }
                        #[cfg(feature = "test-fakes")]
                        ctx.rx.r2f4_observe_idle_read_for_test();
                        ctx.clock.sleep(IO_POLL);
                        publisher.drain_sentinel_input();
                    }
                    Ok(ReadOutcome::Data(count)) => {
                        check_idle_after_io = true;
                        let raw = &buf[..count.min(buf.len())];
                        // 測試決定性（二）步驟 1：延遲注入點（test-fakes）。
                        #[cfg(feature = "test-fakes")]
                        sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Reader);
                        let should_stop = publisher.publish_raw_rx(raw);
                        drop(read_in_flight);
                        if should_stop {
                            break;
                        }
                    }
                    Ok(ReadOutcome::Eof) => {
                        drop(read_in_flight);
                        if publisher.flush_secret_echo() {
                            break;
                        }
                        ctx.clock.sleep(IO_POLL);
                    }
                    Ok(_outcome @ (ReadOutcome::Woken | ReadOutcome::TimedOut)) => {
                        check_idle_after_io = matches!(_outcome, ReadOutcome::Woken);
                        drop(read_in_flight);
                        if publisher.flush_secret_echo() {
                            break;
                        }
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        // Woken 只有控制通知，並未證明裝置讀空；到期後下一次零期限讀取再結算。
                        if matches!(_outcome, ReadOutcome::TimedOut)
                            && publisher.settle_human_window_if_idle(human_window_generation)
                        {
                            break;
                        }
                        #[cfg(feature = "test-fakes")]
                        if let ReadOutcome::TimedOut = _outcome {
                            ctx.rx.r2f4_observe_idle_read_for_test();
                        }
                        publisher.drain_sentinel_input();
                    }
                    Err(read_error) => {
                        drop(read_in_flight);
                        let _ = publisher.flush_secret_echo();
                        let (prefix, pal_error) = match read_error {
                            ReadError::Wait(error) => ("SELECT", error),
                            ReadError::Read(error) => ("SERIAL_READ", error),
                        };
                        let reason = format!(
                            "{prefix}:{}",
                            pal_error
                                .os_code
                                .map(|code| code.to_string())
                                .unwrap_or_else(|| pal_error.py_exc_name().to_string())
                        );
                        let _ = ctx.control.send(ControlEvent::UartIoError {
                            epoch: ctx.epoch,
                            reason,
                        });
                        error = Some(pal_error);
                        break;
                    }
                }
            }

            let _ = publisher.flush_held();
            // 與 guard drop 原子結算：已解除前綴寫入 WAL；仍有歧義的前綴記成明確 evidence gap。
            let (ready, unresolved) = ctx.rx.finish_secret_echo_for_reader_exit();
            let _ = publisher.flush_deferred(unresolved);
            let _ = publisher.publish_window_only(&ready);
            ctx.rx.clear_reader_drain(ctx.epoch);
            if unresolved {
                let gap = EvidenceGap {
                    op_id: None,
                    dir: "RX",
                    len: 0,
                    error: PalError::plain(
                        PalErrorKind::Io,
                        "secret echo prefix unresolved when RX reader stopped",
                    ),
                };
                if publisher.unrecorded.len() < crate::tx_writer::TX_LEDGER_UNRESOLVED_GAPS_MAX {
                    publisher.unrecorded.push(gap);
                } else {
                    let warning = "RX secret echo 前綴未落 WAL 且缺口紀錄已達上限";
                    let _ = catch_unwind(AssertUnwindSafe(|| (publisher.warning_sink)(warning)));
                    if let Some(pos) = publisher
                        .unrecorded
                        .iter()
                        .rposition(|g| g.error.py_message.contains("RX event 無法交付"))
                    {
                        publisher.unrecorded[pos] = gap;
                    }
                }
            }
            let mut rx_seq = publisher.queued_rx_seq;
            let mut unrecorded = std::mem::take(&mut publisher.unrecorded);
            drop(publisher);
            if may_hold {
                let held = ctx.rx.uninstall_rx_hold();
                rx_seq = rx_seq.max(held.lane_seq);
                let room = crate::tx_writer::TX_LEDGER_UNRESOLVED_GAPS_MAX.saturating_sub(unrecorded.len());
                unrecorded.extend(held.gaps.into_iter().take(room));
            }

            ReaderExit {
                reader,
                sentinel,
                error,
                rx_seq,
                unrecorded,
            }
        })
        .expect("建立 UART reader thread")
}

fn drain_reader_requests(
    reader: &mut dyn SerialReader,
    ctx: &ReaderCtx,
    stop: &AtomicBool,
    publisher: &mut ReaderPublisher<'_>,
    buf: &mut [u8],
    error: &mut Option<PalError>,
) -> bool {
    for reply in ctx.rx.take_reader_drain_requests(ctx.epoch) {
        if publisher.flush_held() {
            let _ = reply.send(false);
            return true;
        }
        // 排空期間逐段發布，回覆時讀到的都已發布。
        let may_hold = std::mem::replace(&mut publisher.may_hold, false);
        let mut drained = true;
        loop {
            if stop.load(Ordering::Acquire) {
                drained = false;
                break;
            }
            let human_window_generation = ctx.rx.human_window_generation();
            let read_in_flight = ctx.rx.begin_reader_read();
            match reader.read(buf, Some(Duration::ZERO)) {
                Ok(ReadOutcome::Data(0) | ReadOutcome::TimedOut) => {
                    drop(read_in_flight);
                    if stop.load(Ordering::Acquire) {
                        drained = false;
                        break;
                    }
                    let _ = publisher.settle_human_window_if_idle(human_window_generation);
                    break;
                }
                Ok(ReadOutcome::Eof) => {
                    drop(read_in_flight);
                    break;
                }
                Ok(ReadOutcome::Woken) => {
                    drop(read_in_flight);
                    std::thread::yield_now();
                }
                Ok(ReadOutcome::Data(count)) => {
                    let raw = &buf[..count.min(buf.len())];
                    // 測試決定性（二）步驟 1：延遲注入點（test-fakes）。
                    #[cfg(feature = "test-fakes")]
                    sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Reader);
                    let should_stop = publisher.publish_raw_rx(raw);
                    drop(read_in_flight);
                    if should_stop {
                        drained = false;
                        break;
                    }
                }
                Err(read_error) => {
                    drop(read_in_flight);
                    let _ = publisher.flush_secret_echo();
                    let (prefix, pal_error) = match read_error {
                        ReadError::Wait(error) => ("SELECT", error),
                        ReadError::Read(error) => ("SERIAL_READ", error),
                    };
                    let reason = format!(
                        "{prefix}:{}",
                        pal_error
                            .os_code
                            .map(|code| code.to_string())
                            .unwrap_or_else(|| pal_error.py_exc_name().to_string())
                    );
                    let _ = ctx.control.send(ControlEvent::UartIoError {
                        epoch: ctx.epoch,
                        reason,
                    });
                    *error = Some(pal_error);
                    drained = false;
                    break;
                }
            }
        }
        if drained {
            ctx.rx.reader_drain_succeeded();
        }
        let _ = reply.send(drained);
        if !drained {
            return true;
        }
        publisher.may_hold = may_hold;
    }
    false
}

struct DeferredRxChunk {
    chunk: MaskedRxChunk,
    received_at: Mono,
    rx_seq: u64,
    /// 遮罩暫緩期間該筆 raw 仍屬發布在途。
    publication: Option<RawPublicationToken>,
}

struct RecordedRxChunk {
    chunk: MaskedRxChunk,
    received_at: Mono,
    rx_seq: u64,
    wal_entry: Option<crate::wal::WalAppend>,
    publication: Option<RawPublicationToken>,
}

/// data lane 的接收端已關閉，reader 應結束。
struct ReceiverGone;

struct ReaderPublisher<'a> {
    /// C9：本 reader 可以保留低速 RX（平台支援且沒有舊式 sentinel）。
    may_hold: bool,
    ctx: &'a ReaderCtx,
    stop: &'a AtomicBool,
    after_rx_append: Option<&'a Arc<dyn Fn() + Send + Sync>>,
    warning_sink: &'a (dyn Fn(&str) + Send + Sync),
    observers: &'a [Arc<dyn RxObserver>],
    sentinel: &'a mut Option<Box<dyn ConsoleIo>>,
    rx_seq: u64,
    queued_rx_seq: u64,
    unrecorded: Vec<EvidenceGap>,
    rx_event_gap_overflow_logged: bool,
    rx_event_gaps: usize,
    deferred_rx: VecDeque<DeferredRxChunk>,
}

impl ReaderPublisher<'_> {
    fn publish_raw_rx(&mut self, raw: &[u8]) -> bool {
        match catch_unwind(AssertUnwindSafe(|| self.publish_raw_rx_inner(raw))) {
            Ok(should_stop) => should_stop,
            Err(_) => {
                warn_rx_handler_panic(&self.ctx.com, self.warning_sink);
                false
            }
        }
    }

    fn publish_raw_rx_inner(&mut self, raw: &[u8]) -> bool {
        let mut publication = self.ctx.rx.lock_receive_publication();
        let received_at = self.ctx.clock.mono_ns();
        let publication_token = self.ctx.rx.record_rx_activity(raw.len(), received_at);
        self.ctx.rx.pause_before_receive_sequence_for_test(raw);
        let rx_seq = publication.next_sequence();
        self.ctx.rx.pause_before_wal_for_test(raw);

        self.ctx.rx.observe_passive_rx(received_at, self.ctx.epoch);
        // 先關閉／推進提示世代，再做 echo 遮罩與任何發布，讓 TX writer 看見 UART RX 順序。
        self.ctx.rx.observe_password_prompt_bytes(raw);
        #[cfg(feature = "test-fakes")]
        self.ctx.rx.r2f4_before_mask_for_test();
        let chunk = self.ctx.rx.mask_secret_echo(raw);
        let publication_token = if self.may_hold {
            // 遮罩改動過、仍在等前綴判定，或密碼窗口開啟時的資料不保留；先前保留的一定先發布，維持到達順序。
            let plain = chunk.wal_ready
                && !chunk.secret_open
                && !self.ctx.rx.human_password_window_active()
                && self.deferred_rx.is_empty()
                && chunk.bytes == raw
                && chunk.rx_window == raw;
            let held = if plain {
                self.ctx.rx.hold_rx(crate::rx_hold::Arrival {
                    raw,
                    at: received_at,
                    rx_seq,
                    publication: publication_token,
                    queued_seq: self.queued_rx_seq,
                })
            } else {
                self.ctx.rx.flush_held_rx();
                Err(publication_token)
            };
            self.rx_seq = self.rx_seq.max(self.ctx.rx.held_published_seq());
            match held {
                Ok(()) => {
                    drop(publication);
                    return self.deliver_undelivered();
                }
                Err(token) => token,
            }
        } else {
            publication_token
        };
        if !chunk.wal_ready {
            let unresolved_suffix_len = chunk.unresolved_suffix_len;
            self.deferred_rx.push_back(DeferredRxChunk {
                chunk,
                received_at,
                rx_seq,
                publication: publication_token,
            });
            self.refresh_deferred_suffix(unresolved_suffix_len);
            drop(publication);
            self.rx_seq = rx_seq;
            return false;
        }
        let mut recorded = self.append_deferred_wal(false);
        recorded.push(RecordedRxChunk {
            wal_entry: Some(append_rx_wal(&self.ctx.wal, &self.ctx.com, &chunk.bytes)),
            chunk,
            received_at,
            rx_seq,
            publication: publication_token,
        });
        drop(publication);
        self.ctx.rx.pause_after_wal_before_watermark_for_test(raw);
        let mut should_stop = false;
        for item in recorded {
            if self.publish_recorded_rx(
                &item.chunk,
                item.received_at,
                item.rx_seq,
                item.wal_entry,
                item.publication,
            ) {
                should_stop = true;
            }
        }
        should_stop
    }

    fn refresh_deferred_suffix(&mut self, unresolved_suffix_len: usize) {
        let mut remaining = unresolved_suffix_len;
        for deferred in self.deferred_rx.iter_mut().rev() {
            let blocked = remaining.min(deferred.chunk.bytes.len());
            deferred.chunk.unresolved_suffix_len = blocked;
            remaining = remaining.saturating_sub(blocked);
        }
    }

    /// 同一 receive-publication 臨界區內，將已解決的 deferred RX 按原接收順序配置 WAL 序號。
    fn append_deferred_wal(&mut self, unresolved: bool) -> Vec<RecordedRxChunk> {
        let mut recorded = Vec::new();
        while let Some(mut deferred) = self.deferred_rx.pop_front() {
            if unresolved {
                let ready_len = deferred
                    .chunk
                    .bytes
                    .len()
                    .saturating_sub(deferred.chunk.unresolved_suffix_len);
                deferred.chunk.bytes.truncate(ready_len);
            }
            if deferred.chunk.bytes.is_empty() && deferred.chunk.rx_window.is_empty() {
                continue;
            }
            let wal_entry = if !deferred.chunk.bytes.is_empty() {
                Some(append_rx_wal(
                    &self.ctx.wal,
                    &self.ctx.com,
                    &deferred.chunk.bytes,
                ))
            } else {
                None
            };
            recorded.push(RecordedRxChunk {
                chunk: deferred.chunk,
                received_at: deferred.received_at,
                rx_seq: deferred.rx_seq,
                wal_entry,
                publication: deferred.publication,
            });
        }
        recorded
    }

    fn flush_deferred(&mut self, unresolved: bool) -> bool {
        let recorded = {
            let _publication = self.ctx.rx.lock_receive_publication();
            self.append_deferred_wal(unresolved)
        };
        let mut should_stop = false;
        for item in recorded {
            if self.publish_recorded_rx(
                &item.chunk,
                item.received_at,
                item.rx_seq,
                item.wal_entry,
                item.publication,
            ) {
                should_stop = true;
            }
        }
        should_stop
    }

    fn record_rx_event_gap(&mut self, len: usize, reason: &str) {
        let message = format!("RX event 無法交付：{reason}");
        if self.rx_event_gaps < crate::tx_writer::TX_LEDGER_UNRESOLVED_GAPS_MAX.saturating_sub(1)
            && self.unrecorded.len() < crate::tx_writer::TX_LEDGER_UNRESOLVED_GAPS_MAX
        {
            self.rx_event_gaps += 1;
            self.unrecorded.push(EvidenceGap {
                op_id: None,
                dir: "RX",
                len,
                error: PalError::plain(PalErrorKind::Io, message),
            });
        } else if !self.rx_event_gap_overflow_logged {
            self.rx_event_gap_overflow_logged = true;
            let warning = "RX event 缺口紀錄已達上限；後續未交付項目不再逐筆保留";
            let _ = catch_unwind(AssertUnwindSafe(|| (self.warning_sink)(warning)));
        }
    }

    fn publish_recorded_rx(
        &mut self,
        chunk: &MaskedRxChunk,
        received_at: Mono,
        rx_seq: u64,
        wal_entry: Option<crate::wal::WalAppend>,
        mut publication: Option<RawPublicationToken>,
    ) -> bool {
        let data = chunk.bytes.as_slice();
        if let Some(wal_entry) = wal_entry.as_ref() {
            if wal_entry.loss_flag {
                let message = self
                    .ctx
                    .wal
                    .health()
                    .last_write_error
                    .unwrap_or_else(|| "RX WAL append failed".to_string());
                if self.unrecorded.len() < crate::tx_writer::TX_LEDGER_UNRESOLVED_GAPS_MAX {
                    self.unrecorded.push(EvidenceGap {
                        op_id: None,
                        dir: "RX",
                        len: data.len(),
                        error: PalError::plain(PalErrorKind::Io, message),
                    });
                }
            }
            // DF-15：WAL append 之後依序通知觀察者（Python `_on_bridge_rx`：例外一律吞掉）。
            for obs in self.observers {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    obs.on_rx(&self.ctx.com, data, wal_entry.seq)
                }));
            }
        }
        self.rx_seq = rx_seq;
        self.ctx.rx.append_sanitized_after_passive_observation(
            data,
            &chunk.rx_window,
            received_at,
            self.ctx.epoch,
            rx_seq,
            wal_entry.as_ref().map(|w| w.seq),
            &*self.ctx.clock,
            publication.as_mut(),
        );
        drop(publication);
        if let Some(hook) = self.after_rx_append {
            hook();
        }

        if !data.is_empty() {
            // 增補 #21（07 Task 9 Step 3 第 7 點）：WAL → hub `try_send`（滿載只計數）→ data lane。
            if let Some(tap) = self.ctx.hub.as_ref() {
                tap.push(data, self.warning_sink);
            }

            if let Some(console) = self.sentinel.as_mut() {
                if catch_unwind(AssertUnwindSafe(|| console.try_write(data))).is_err() {
                    warn_rx_handler_panic(&self.ctx.com, self.warning_sink);
                }
            }
        }

        let Some(wal_entry) = wal_entry else {
            return false;
        };
        if data.is_empty() {
            return false;
        }

        // data lane 曾滿而留下的合併事件較早到達，先交付。
        if self.may_hold && self.deliver_undelivered() {
            return true;
        }
        self.deliver(DataEvent::UartRxChunk {
            epoch: self.ctx.epoch,
            rx_seq,
            received_at,
            wal_seq: wal_entry.seq,
            bytes: data.to_vec(),
        })
    }

    /// 發布保留的 RX（C9）；回傳 `true` 表示接收端已關閉。
    fn flush_held(&mut self) -> bool {
        if !self.may_hold {
            return false;
        }
        self.ctx.rx.flush_held_rx();
        self.rx_seq = self.rx_seq.max(self.ctx.rx.held_published_seq());
        self.deliver_undelivered()
    }

    /// 本輪讀取最多可等多久（C9）；沒有保留的 RX 時為 `None`。
    fn held_wait(&mut self) -> Result<Option<Duration>, ReceiverGone> {
        if !self.may_hold {
            return Ok(None);
        }
        let wait = self.ctx.rx.held_rx_wait(self.ctx.clock.mono_ns());
        self.rx_seq = self.rx_seq.max(self.ctx.rx.held_published_seq());
        if self.deliver_undelivered() {
            return Err(ReceiverGone);
        }
        Ok(wait)
    }

    /// 送出 data lane 已滿時留下的合併事件，等到有空位或 reader 停止。等待期間事件留在共用狀態，actor 處理別的事件之前可
    /// 直接接手（final-bugs3 P2）。回傳 `true` 表示接收端已關閉。
    fn deliver_undelivered(&mut self) -> bool {
        while self.ctx.rx.rx_awaits_lane() {
            if self.stop.load(Ordering::Acquire) {
                match self.ctx.rx.finish_waiting_rx() {
                    Ok(()) => {}
                    Err(crossbeam_channel::TrySendError::Full(len)) => {
                        self.record_rx_event_gap(len, "reader 停止時 event 佇列已滿")
                    }
                    Err(crossbeam_channel::TrySendError::Disconnected(len)) => {
                        self.record_rx_event_gap(len, "接收端已關閉")
                    }
                }
                return false;
            }
            // 測試決定性（二）：等空位時停放；騰出空位或 actor 接手之後即算忙。
            #[cfg(feature = "test-fakes")]
            let _settle = self.ctx.data.is_full().then(|| {
                let (data, rx) = (self.ctx.data.clone(), Arc::clone(&self.ctx.rx));
                sw_pal::fakes::settle::park(
                    sw_pal::fakes::settle::ParkSpec::new("reader 等 data lane 空位")
                        .pending(move || !data.is_full() || !rx.rx_awaits_lane_hint()),
                )
            });
            let sent = match self.ctx.data.reserve_timeout(DATA_SEND_POLL) {
                Ok(slot) => self.ctx.rx.send_waiting_rx(slot),
                Err(false) => continue,
                Err(true) => self.ctx.rx.finish_waiting_rx(),
            };
            if let Err(error) = sent {
                self.record_rx_event_gap(error.into_inner(), "接收端已關閉");
                return true;
            }
        }
        false
    }

    /// 送進 data lane；已滿時等到有空位或 reader 停止。回傳 `true` 表示接收端已關閉。
    fn deliver(&mut self, mut event: DataEvent) -> bool {
        let (DataEvent::UartRxChunk { rx_seq, bytes, .. }
        | DataEvent::UartRxMerged { rx_seq, bytes, .. }) = &event
        else {
            return false;
        };
        let (rx_seq, len) = (*rx_seq, bytes.len());
        loop {
            if self.stop.load(Ordering::Acquire) {
                match self.ctx.data.try_send(event) {
                    Ok(()) => self.queued_rx_seq = rx_seq,
                    Err(crossbeam_channel::TrySendError::Full(_)) => {
                        self.record_rx_event_gap(len, "reader 停止時 event 佇列已滿")
                    }
                    Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                        self.record_rx_event_gap(len, "接收端已關閉")
                    }
                }
                return false;
            }
            // 測試決定性（二）：data lane 已滿時 reader 在等消費端（actor 或測試台）騰出空位，停放；送出後 lane 內的
            // 項目本身使消費端待處理，沒有空窗。
            #[cfg(feature = "test-fakes")]
            let _settle = self.ctx.data.is_full().then(|| {
                let data = self.ctx.data.clone();
                sw_pal::fakes::settle::park(
                    sw_pal::fakes::settle::ParkSpec::new("reader 等 data lane 空位")
                        .pending(move || !data.is_full()),
                )
            });
            match self.ctx.data.send_timeout(event, DATA_SEND_POLL) {
                Ok(()) => {
                    self.queued_rx_seq = rx_seq;
                    return false;
                }
                Err(crossbeam_channel::SendTimeoutError::Timeout(retry)) => event = retry,
                Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
                    self.record_rx_event_gap(len, "接收端已關閉");
                    return true;
                }
            }
        }
    }

    fn settle_human_window_if_idle(&mut self, read_generation: u64) -> bool {
        let now_mono_ns = self.ctx.clock.mono_ns();
        let Some(chunk) = self
            .ctx
            .rx
            .settle_human_window_if_idle(read_generation, now_mono_ns)
        else {
            return false;
        };
        self.publish_window_only(&chunk)
    }

    fn publish_window_only(&mut self, chunk: &MaskedRxChunk) -> bool {
        if chunk.rx_window.is_empty() {
            return false;
        }
        match catch_unwind(AssertUnwindSafe(|| self.publish_inner(chunk))) {
            Ok(should_stop) => should_stop,
            Err(_) => {
                warn_rx_handler_panic(&self.ctx.com, self.warning_sink);
                false
            }
        }
    }

    fn publish_inner(&mut self, chunk: &MaskedRxChunk) -> bool {
        self.ctx.rx.append_sanitized_after_passive_observation(
            &[],
            &chunk.rx_window,
            self.ctx.clock.mono_ns(),
            self.ctx.epoch,
            self.rx_seq,
            None,
            &*self.ctx.clock,
            None,
        );
        false
    }

    fn flush_secret_echo(&mut self) -> bool {
        let ready = self.ctx.rx.take_ready_secret_echo();
        if !ready.wal_ready {
            return false;
        }
        if self.flush_deferred(false) {
            return true;
        }
        self.publish_window_only(&ready)
    }

    fn drain_sentinel_input(&mut self) {
        drain_sentinel_input(self.sentinel);
    }
}

fn append_rx_wal(wal: &WalWriter, com: &str, payload: &[u8]) -> crate::wal::WalAppend {
    wal.append(WalAppendReq::device_rx(com, payload))
}

fn drain_sentinel_input(sentinel: &mut Option<Box<dyn ConsoleIo>>) {
    let Some(console) = sentinel.as_mut() else {
        return;
    };
    let mut buf = [0u8; 8192];
    loop {
        match console.read(&mut buf, Some(Duration::ZERO)) {
            Ok(ReadOutcome::Data(count)) if count > 0 => {}
            Ok(
                ReadOutcome::Data(_)
                | ReadOutcome::Eof
                | ReadOutcome::Woken
                | ReadOutcome::TimedOut,
            )
            | Err(_) => break,
        }
    }
}

pub(crate) fn warn_rx_handler_panic(com: &str, warning_sink: &dyn Fn(&str)) {
    let line = format!("WARNING uart reader RX handler 例外（com={com}），略過此塊、reader 續行");
    warning_sink(&line);
}

/// `IoWorker::start` 的參數（reader＋唯一 TxWriter 的依賴）。
pub struct IoWorkerArgs {
    pub com: String,
    pub epoch: u64,
    pub wal: Arc<WalWriter>,
    pub rx: Arc<RxShared>,
    pub fence: Arc<Fence>,
    pub sentinel: Option<Box<dyn ConsoleIo>>,
    /// 哨兵 PTY slave 的 keepalive（與 master 同生命週期；worker 收尾關閉 master 後一併釋放）。
    pub sentinel_keepalive: Option<sw_pal::traits::KeepAlive>,
    pub data: crate::mailbox::DataSender,
    pub control: ControlSender,
    pub clock: Arc<dyn Clock>,
    /// P6 增補 #21：ConsoleHub tap（見 `ReaderCtx.hub`）。
    pub hub: Option<crate::human_console::hub::HubTap>,
}

/// 單一 bridge 的 I/O worker（reader thread＋TxWriter thread）。
pub struct IoWorker {
    tx: TxWriterHandle,
    tx_stop: TxWriterStop,
    reader_stop: Arc<AtomicBool>,
    cancel: CancelToken,
    reader: std::thread::JoinHandle<ReaderExit>,
    writer: std::thread::JoinHandle<(Box<dyn SerialWriter>, TxLedger)>,
    close: CloseToken,
    wal: Arc<WalWriter>,
    epoch: u64,
    sentinel_keepalive: Option<sw_pal::traits::KeepAlive>,
    /// P8 Task 9：序列線控制（`split` 前自 `SerialHandle::line_control()` 取得；`/dev/ttyMCU` 的 baud 鏡射）。
    line_control: Arc<dyn sw_pal::traits::SerialLineControl>,
    /// 測試決定性（二）：drain finisher thread 登記為靜止判定單位用。
    #[cfg(feature = "test-fakes")]
    settle: Option<Arc<sw_pal::fakes::settle::SettleTracker>>,
}

/// IoWorker 對外快照（P5-T12 parity-amendments #41）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerSnapshot {
    pub serial_alive: bool,
    pub running: bool,
}

impl IoWorker {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn start(handle: Box<dyn SerialHandle>, args: IoWorkerArgs) -> IoWorker {
        IoWorker::start_observed(handle, args, Vec::new())
    }

    /// 同 [`IoWorker::start`]，reader 另帶 RX 觀察者（P7 Task 16-wire）。
    pub fn start_observed(
        handle: Box<dyn SerialHandle>,
        args: IoWorkerArgs,
        observers: Vec<Arc<dyn RxObserver>>,
    ) -> IoWorker {
        // P8 Task 9：`split` 會消耗 handle，線控制必須先取出（split 後仍可持有並調整速率）。
        let line_control = handle.line_control();
        let (reader, writer, waker, close) = handle.split();
        args.rx.install_reader_drain(args.epoch, Arc::clone(&waker));
        let cancel = CancelToken::new(waker.clone());
        let reader_stop = Arc::new(AtomicBool::new(false));
        args.rx.start_transport_epoch(args.epoch);
        let reader = spawn_reader_observed(
            reader,
            ReaderCtx {
                com: args.com.clone(),
                epoch: args.epoch,
                wal: args.wal.clone(),
                rx: args.rx.clone(),
                sentinel: args.sentinel,
                data: args.data,
                control: args.control.clone(),
                clock: args.clock.clone(),
                hub: args.hub,
            },
            reader_stop.clone(),
            observers,
        );
        let wal = args.wal.clone();
        let epoch = args.epoch;
        #[cfg(feature = "test-fakes")]
        let settle = args.clock.settle_tracker();
        let (tx, tx_stop, writer) = spawn_tx_writer_observed(
            args.com,
            writer,
            cancel.clone(),
            args.fence,
            args.wal,
            args.epoch,
            args.control,
            args.rx,
            args.clock,
        );
        IoWorker {
            tx,
            tx_stop,
            reader_stop,
            cancel,
            reader,
            writer,
            close,
            wal,
            epoch,
            sentinel_keepalive: args.sentinel_keepalive,
            line_control,
            #[cfg(feature = "test-fakes")]
            settle,
        }
    }

    /// S2-PAR-wp510r W3': 當真實 IoWorker 已登記至帳本保管時，提供給過渡期 OpenedBridge 之佔位 worker。
    pub fn dummy(epoch: u64, wal: Arc<WalWriter>, fence: Arc<Fence>) -> IoWorker {
        struct DummyWaker;
        impl sw_pal::traits::IoWaker for DummyWaker {
            fn wake(&self) {}
        }
        struct DummyClose;
        impl sw_pal::traits::CloseImpl for DummyClose {
            fn is_alive(&self) -> bool {
                false
            }
            fn configure(
                &self,
                _cfg: &sw_pal::traits::SerialConfig,
            ) -> sw_pal::traits::PalResult<()> {
                Ok(())
            }
            fn close(self: Box<Self>) -> sw_pal::traits::CloseReceipt {
                sw_pal::traits::CloseReceipt {
                    closed: true,
                    excl_cleared: true,
                    error: None,
                }
            }
        }
        struct DummyReader;
        impl sw_pal::traits::SerialReader for DummyReader {
            fn read(
                &mut self,
                _buf: &mut [u8],
                _timeout: Option<Duration>,
            ) -> Result<sw_pal::traits::ReadOutcome, sw_pal::traits::ReadError> {
                Ok(sw_pal::traits::ReadOutcome::Eof)
            }
        }
        struct DummyWriter;
        impl sw_pal::traits::SerialWriter for DummyWriter {
            fn write_gated(
                &mut self,
                _data: &[u8],
                _cancel: &CancelToken,
                _gate: &dyn sw_pal::traits::SubmitGate,
            ) -> sw_pal::traits::TxResult {
                sw_pal::traits::TxResult {
                    outcome: sw_pal::traits::TxOutcome::Completed(0),
                    error: None,
                }
            }
        }

        let (job_tx, _) = crate::lane::box_bounded(1);
        let (settle_tx, _) = crossbeam_channel::bounded(1);
        let (stop_tx, _) = crossbeam_channel::bounded(1);
        let gauge = Arc::new(crate::tx_writer::LedgerGaugeCells::default());
        let tx = crate::tx_writer::TxWriterHandle::new(job_tx, settle_tx, gauge, fence);
        let tx_stop = crate::tx_writer::TxWriterStop(stop_tx);
        let cancel = CancelToken::new(Arc::new(DummyWaker));
        let reader_stop = Arc::new(AtomicBool::new(true));
        let reader = std::thread::spawn(|| ReaderExit {
            reader: Box::new(DummyReader),
            sentinel: None,
            error: None,
            rx_seq: 0,
            unrecorded: Vec::new(),
        });
        let writer = std::thread::spawn(|| {
            (
                Box::new(DummyWriter) as Box<dyn SerialWriter>,
                crate::tx_writer::TxLedger::default(),
            )
        });
        let close = CloseToken::new(Box::new(DummyClose));
        IoWorker {
            tx,
            tx_stop,
            reader_stop,
            cancel,
            reader,
            writer,
            close,
            wal,
            epoch,
            sentinel_keepalive: None,
            line_control: Arc::new(sw_pal::traits::UnsupportedLineControl),
            #[cfg(feature = "test-fakes")]
            settle: None,
        }
    }

    pub fn tx(&self) -> &TxWriterHandle {
        &self.tx
    }

    /// P8 Task 9：本 bridge 實體 UART 的線控制（`SessionManager::line_control_for` 的來源）。
    pub fn line_control(&self) -> Arc<dyn sw_pal::traits::SerialLineControl> {
        Arc::clone(&self.line_control)
    }

    /// reader stop flag＋TxWriterStop::send＋cancel.cancel()＋waker.wake()。
    pub fn begin_stop(&self) {
        self.reader_stop.store(true, Ordering::Release);
        self.tx_stop.send();
        self.cancel.cancel();
    }

    /// 回報目前仍由 worker 持有的 serial handle 與 reader thread 狀態。
    pub fn snapshot(&self) -> WorkerSnapshot {
        WorkerSnapshot {
            serial_alive: self.close.is_alive(),
            running: !self.reader.is_finished(),
        }
    }

    /// thread：join writer（取 TxLedger）→ join reader → close → 等 RX dispatch barrier → `WorkerStopped`。
    pub fn finish_async(self, stop_id: StopId, control: ControlSender) {
        self.begin_stop();
        let Self {
            tx: _,
            tx_stop: _,
            reader_stop: _,
            cancel: _,
            reader,
            writer,
            close,
            wal,
            epoch,
            sentinel_keepalive,
            line_control: _,
            #[cfg(feature = "test-fakes")]
            settle,
        } = self;
        // 測試決定性（二）：drain finisher 是靜止判定的單位（join 與 close 期間算忙），送出 `WorkerStopped` 後結束。
        #[cfg(feature = "test-fakes")]
        let settle_unit = settle
            .as_ref()
            .map(|tracker| tracker.unit(format!("drain {}#{epoch}", stop_id.0)));
        std::thread::Builder::new()
            .name(format!("serialwrap-drain-{}", stop_id.0))
            .spawn(move || {
                #[cfg(feature = "test-fakes")]
                let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
                let writer_result = writer.join();
                let reader_result = reader.join();
                let (ledger, reader_exit, reader_rx_seq, close_receipt) =
                    match (writer_result, reader_result) {
                        (Ok((writer, ledger)), Ok(reader_exit)) => {
                            let ReaderExit {
                                reader,
                                sentinel,
                                error: _,
                                rx_seq,
                                unrecorded,
                            } = reader_exit;
                            drop(sentinel);
                            drop(sentinel_keepalive);
                            let close_receipt = close.close(reader, writer);
                            (ledger, Some(unrecorded), Some(rx_seq), Some(close_receipt))
                        }
                        _ => {
                            let error = PalError::plain(
                                PalErrorKind::Io,
                                "UART worker thread panicked before returning its handle",
                            );
                            let receipt = crate::drain::WorkerStoppedReceipt {
                                epoch,
                                stop_id,
                                ledger: TxLedger::default(),
                                unrecorded: Vec::new(),
                                wal_error: Some(error.clone()),
                                handle_closed: false,
                                close_error: Some(error),
                            };
                            let _ = control.send(ControlEvent::WorkerStopped(receipt));
                            return;
                        }
                    };

                let mut unrecorded = reader_exit.unwrap_or_default();
                for gap in &ledger.unresolved_gaps {
                    unrecorded.push(gap.clone());
                }
                for entry in ledger.ops.values() {
                    unrecorded.extend(entry.wal_gaps.iter().cloned());
                }
                if let Some(rx_seq) = reader_rx_seq.filter(|rx_seq| *rx_seq > 0) {
                    if let Err(error) = wait_for_rx_dispatch(&control, epoch, rx_seq) {
                        unrecorded.push(EvidenceGap {
                            op_id: None,
                            dir: "RX",
                            len: 0,
                            error,
                        });
                    }
                }
                let close_receipt = close_receipt.expect("成功 join 後必有 close receipt");
                let health = wal.health();
                let wal_error = (!health.healthy).then(|| {
                    PalError::plain(
                        PalErrorKind::Io,
                        health
                            .last_write_error
                            .unwrap_or_else(|| "WAL unhealthy during UART drain".to_string()),
                    )
                });
                let receipt = crate::drain::WorkerStoppedReceipt {
                    epoch,
                    stop_id,
                    ledger,
                    unrecorded,
                    wal_error,
                    handle_closed: close_receipt.closed,
                    close_error: close_receipt.error,
                };
                let _ = control.send(ControlEvent::WorkerStopped(receipt));
            })
            .expect("建立 UART drain finisher thread");
    }
}

// ── P7 Task 0（08-slice23-login-events.md）凍結的新增公開項；本體由標示的 Task 實作 ──

/// login run 的取消旗標（SC-30）：`Arc<AtomicBool>`＋喚醒所屬 `RxShared` 的等待者；不得使用 PAL `CancelToken`。
#[derive(Clone)]
pub struct RunCancel {
    flag: Arc<AtomicBool>,
    rx: Arc<RxShared>,
    /// 建立當下的 `RxShared::run_cancel_gen`；之後 `cancel_login_runs` 使其不符即視為取消。
    start_gen: u64,
    /// P8 Task 5：`Some(建立當下的 transfer_cancel_gen)` 表示另監看檔案傳輸取消（drain Phase 1）。
    transfer_gen: Option<u64>,
    /// issue 282：額外監看軟喚醒旗標；不合併其世代或喚醒來源。
    also_flag: Option<Arc<AtomicBool>>,
}

impl RunCancel {
    pub fn new(rx: &Arc<RxShared>) -> Self {
        RunCancel {
            flag: Arc::new(AtomicBool::new(false)),
            rx: Arc::clone(rx),
            start_gen: rx.run_cancel_gen.load(Ordering::Acquire),
            transfer_gen: None,
            also_flag: None,
        }
    }

    /// P8 Task 5：同一取消旗標與 login 世代，另監看 [`RxShared::cancel_transfer_runs`]（自呼叫當下起；本身已在監看時
    /// 沿用原起點，不遮蔽已發生的取消）。
    pub fn watching_transfers(&self) -> RunCancel {
        RunCancel {
            flag: Arc::clone(&self.flag),
            rx: Arc::clone(&self.rx),
            start_gen: self.start_gen,
            transfer_gen: self
                .transfer_gen
                .or_else(|| Some(self.rx.transfer_cancel_gen.load(Ordering::Acquire))),
            also_flag: self.also_flag.clone(),
        }
    }

    /// 回傳一個也會在 `other` 自身旗標觸發時取消的 run；不改動任一原始旗標或合併 `other` 的世代。
    pub fn also_flag_of(&self, other: &RunCancel) -> RunCancel {
        RunCancel {
            flag: Arc::clone(&self.flag),
            rx: Arc::clone(&self.rx),
            start_gen: self.start_gen,
            transfer_gen: self.transfer_gen,
            also_flag: Some(Arc::clone(&other.flag)),
        }
    }
    /// 設旗標並喚醒等待中的 `wait_for_regex_cancellable`（P7 Task 3 先行；Task 7 由 `Effect::CancelLogin` 觸發）。
    pub fn trigger(&self) {
        self.flag.store(true, Ordering::Release);
        self.rx.wake_all();
    }
    pub fn is_triggered(&self) -> bool {
        self.flag.load(Ordering::Acquire)
            || self.rx.run_cancel_gen.load(Ordering::Acquire) != self.start_gen
            || self
                .transfer_gen
                .is_some_and(|start| self.rx.transfer_cancel_gen.load(Ordering::Acquire) != start)
            || self
                .also_flag
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

/// `wait_for_regex_cancellable` 的結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    Matched,
    TimedOut,
    Cancelled,
}

/// shutdown-cancellable regex 等待結果，match 結束位置以絕對 Unicode 字元座標表示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitMatchOutcome {
    Matched { end: u64 },
    TimedOut,
    Cancelled,
}

impl RxShared {
    /// Python `wait_for_regex`（整窗或自絕對偏移 `from` 起）＋SC-30 取消：先比對、再看期限；未命中時以
    /// `Clock::wait_until_or_cancel` 等到期限或「RX／clear／取消」喚醒（P7 Task 3 先行實作）。
    pub fn wait_for_regex_cancellable(
        &self,
        re: &PyRegex,
        from: Option<u64>,
        timeout: Duration,
        clock: &dyn Clock,
        cancel: &RunCancel,
    ) -> WaitOutcome {
        let timeout_ns = timeout.as_nanos().min(u64::MAX as u128) as u64;
        let deadline = clock.mono_ns().saturating_add(timeout_ns);
        let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
        self.wakers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(wake_tx);
        loop {
            if cancel.is_triggered() {
                return WaitOutcome::Cancelled;
            }
            let secret_revision = self.secret_echo_revision.load(Ordering::Acquire);
            let effective_from = from.unwrap_or(0);
            let (snapshot, revision) = {
                let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
                (
                    window.text_from(effective_from).to_string(),
                    window.revision,
                )
            };
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::Snapshot);
            let matched = re.search(&snapshot).is_some();
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::Judged(matched));
            if matched {
                return WaitOutcome::Matched;
            }
            if clock.mono_ns() >= deadline {
                return WaitOutcome::TimedOut;
            }
            while wake_rx.try_recv().is_ok() {}
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::WakeDrained);
            let changed = self
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .revision
                != revision;
            if changed
                || self.secret_echo_revision.load(Ordering::Acquire) != secret_revision
                || cancel.is_triggered()
            {
                continue;
            }
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::BeforeSleep);
            clock.wait_until_or_cancel(deadline, &wake_rx);
        }
    }

    /// 只給登入流程用的等待（issue 356，BC-26）：等待、取消與喚醒邏輯同 [`Self::wait_for_regex_cancellable`]，
    /// 命中判斷改為先比 `clean_text(window.text_from(from))`、再比原文，任一命中即命中；清理只作用在起點之後的視窗文字。
    pub fn wait_for_regex_cleaned_first_cancellable(
        &self,
        re: &PyRegex,
        from: Option<u64>,
        timeout: Duration,
        clock: &dyn Clock,
        cancel: &RunCancel,
    ) -> WaitOutcome {
        self.wait_login_window_cancellable(from, u64::MAX, timeout, clock, cancel, &mut |window| {
            crate::login_wait::window_matches(re, &window.text)
        })
    }

    /// 登入等待的共用迴圈（issue 361）：每次醒來把起點之後的視窗文字，與結束偏移大於 `boundary`、尚未交出過的 RX
    /// 發布邊界複製出來，放開所有鎖之後才交給 `judge`；`judge` 回 `true` 即命中。先判定、再看期限；到期時以同一份視窗、
    /// `expired` 為真再問一次，讓平常延後評估的內容有最後一次機會。
    pub(crate) fn wait_login_window_cancellable(
        &self,
        from: Option<u64>,
        boundary: u64,
        timeout: Duration,
        clock: &dyn Clock,
        cancel: &RunCancel,
        judge: &mut dyn FnMut(&LoginWindow) -> bool,
    ) -> WaitOutcome {
        let timeout_ns = timeout.as_nanos().min(u64::MAX as u128) as u64;
        let deadline = clock.mono_ns().saturating_add(timeout_ns);
        let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
        self.wakers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(wake_tx);
        let mut seen = boundary;
        loop {
            if cancel.is_triggered() {
                return WaitOutcome::Cancelled;
            }
            let secret_revision = self.secret_echo_revision.load(Ordering::Acquire);
            let (mut window, revision) = self.login_window(from.unwrap_or(0), seen);
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::Snapshot);
            seen = window.publications.last().copied().unwrap_or(seen);
            let matched = judge(&window);
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::Judged(matched));
            if matched {
                return WaitOutcome::Matched;
            }
            if cancel.is_triggered() {
                // 評估途中取消時沒有看完所有發布邊界，不能當成逾時。
                return WaitOutcome::Cancelled;
            }
            if clock.mono_ns() >= deadline {
                window.expired = true;
                return if judge(&window) {
                    WaitOutcome::Matched
                } else {
                    WaitOutcome::TimedOut
                };
            }
            while wake_rx.try_recv().is_ok() {}
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::WakeDrained);
            let changed = self
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .revision
                != revision;
            if changed
                || self.secret_echo_revision.load(Ordering::Acquire) != secret_revision
                || cancel.is_triggered()
            {
                continue;
            }
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::BeforeSleep);
            clock.wait_until_or_cancel(deadline, &wake_rx);
        }
    }

    /// 設定每個 RX 實例獨立的交握鉤子；呼叫時不持有視窗或鉤子鎖。
    #[cfg(feature = "test-fakes")]
    pub fn set_cancellable_wait_hook_for_test(&self, hook: Option<CancellableWaitHook>) {
        *self.cancellable_wait_hook.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    fn cancellable_wait_event_for_test(&self, event: CancellableWaitEvent) {
        let hook = self.cancellable_wait_hook.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(hook) = hook {
            hook(event);
        }
    }

    /// 起點之後的視窗文字、`seen` 之後的發布邊界與 human TX 狀態的同一時點副本，以及視窗 revision。
    fn login_window(&self, from: u64, seen: u64) -> (LoginWindow, u64) {
        let human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let ends = &window.login_publications;
        let unseen = ends.partition_point(|end| *end <= seen);
        (
            LoginWindow {
                text: window.text_from(from).to_string(),
                base: from.max(window.trimmed),
                end: ends.back().copied().unwrap_or(window.trimmed),
                expired: false,
                publications: ends.iter().skip(unseen).copied().collect(),
                publications_lost: window.login_publications_lost_to > seen,
                human: human_tx_state(&human, window.watermark.0),
            },
            window.revision,
        )
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_before_busy_login_hook_for_test(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.before_busy_login_hook.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    pub(crate) fn run_before_busy_login_hook_for_test(&self) {
        let hook = self
            .before_busy_login_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// 測試用：開啟一條在途 human 行（已送出行終止符、邊界之後還沒有 prompt），等同真實 writer 接受 Enter 之後的狀態。
    #[cfg(feature = "test-fakes")]
    pub fn open_human_line_for_test(self: &Arc<Self>, clock: &dyn Clock) {
        self.record_human_tx_for_test(b"\r", clock);
        let mut human = self
            .actor_dispatch_gate
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        human.human_line_boundary = human.human_tx_epoch.map(|epoch| (epoch, human.last_human_tx_rx_offset));
        human.human_lines = 1;
    }

    /// 記下一個登入等待的結果（issue 361，OD-121 D7 b）；只有步驟與規則名稱。
    pub(crate) fn note_login_match(&self, result: LoginMatch) {
        let mut matches = self
            .login_matches
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if matches.len() >= LOGIN_MATCHES_MAX {
            matches.remove(0);
        }
        matches.push(result);
    }

    /// 取出並清空登入等待的結果，由舊到新。
    pub fn take_login_matches(&self) -> Vec<LoginMatch> {
        std::mem::take(
            &mut *self
                .login_matches
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    /// 從絕對偏移等待 regex，並只監看本 bridge 的單向 Shutdown 取消狀態。
    /// 此介面刻意不使用 [`RunCancel`]，以免改變 login／file-transfer 既有取消範圍。
    pub fn wait_for_regex_from_shutdown_cancellable(
        &self,
        re: &PyRegex,
        from: u64,
        timeout: Duration,
        clock: &dyn Clock,
    ) -> WaitOutcome {
        match self.wait_for_regex_end_from_shutdown_cancellable(re, from, timeout, clock) {
            WaitMatchOutcome::Matched { .. } => WaitOutcome::Matched,
            WaitMatchOutcome::TimedOut => WaitOutcome::TimedOut,
            WaitMatchOutcome::Cancelled => WaitOutcome::Cancelled,
        }
    }

    /// 同 shutdown-cancellable 等待，但命中時回傳 match 結束的絕對 Unicode 字元位置。
    pub fn wait_for_regex_end_from_shutdown_cancellable(
        &self,
        re: &PyRegex,
        from: u64,
        timeout: Duration,
        clock: &dyn Clock,
    ) -> WaitMatchOutcome {
        self.wait_for_regex_end_after_from_shutdown_cancellable_inner(
            re, from, None, timeout, clock, false,
        )
    }

    /// self-test 用（BC-42）：同 [`Self::wait_for_regex_end_from_shutdown_cancellable`]，但等待途中期限到時，先以目前視窗
    /// 內容補判一次再回報逾時（回應已在期限前進視窗、判斷執行緒還沒看到的情形判命中）。開始時期限已過者照舊立即逾時。
    pub fn wait_for_regex_end_from_shutdown_cancellable_final_check(
        &self,
        re: &PyRegex,
        from: u64,
        timeout: Duration,
        clock: &dyn Clock,
    ) -> WaitMatchOutcome {
        self.wait_for_regex_end_after_from_shutdown_cancellable_inner(
            re, from, None, timeout, clock, true,
        )
    }

    /// 從絕對偏移等待 regex，並略過結尾未超過 `after_end` 的命中。
    /// 搜尋保留 `from` 的原始上下文，供 prompt pattern 需要 marker 行界、但命中須延伸到 marker 後的情況使用。
    pub fn wait_for_regex_end_after_from_shutdown_cancellable(
        &self,
        re: &PyRegex,
        from: u64,
        after_end: u64,
        timeout: Duration,
        clock: &dyn Clock,
    ) -> WaitMatchOutcome {
        self.wait_for_regex_end_after_from_shutdown_cancellable_inner(
            re,
            from,
            Some(after_end),
            timeout,
            clock,
            false,
        )
    }

    /// self-test 用（BC-42）：同 [`Self::wait_for_regex_end_after_from_shutdown_cancellable`]，期限到時先補判一次（見
    /// [`Self::wait_for_regex_end_from_shutdown_cancellable_final_check`]）。
    pub fn wait_for_regex_end_after_from_shutdown_cancellable_final_check(
        &self,
        re: &PyRegex,
        from: u64,
        after_end: u64,
        timeout: Duration,
        clock: &dyn Clock,
    ) -> WaitMatchOutcome {
        self.wait_for_regex_end_after_from_shutdown_cancellable_inner(
            re,
            from,
            Some(after_end),
            timeout,
            clock,
            true,
        )
    }

    /// `final_check`：等待途中期限到時，先以目前視窗內容補判一次（shutdown 取消仍優先），沒有命中才回逾時；開始時期限
    /// 已過者不補判（timeout 0 或負值照舊立即逾時）。
    fn wait_for_regex_end_after_from_shutdown_cancellable_inner(
        &self,
        re: &PyRegex,
        from: u64,
        after_end: Option<u64>,
        timeout: Duration,
        clock: &dyn Clock,
        final_check: bool,
    ) -> WaitMatchOutcome {
        #[cfg(feature = "test-fakes")]
        self.regex_wait_starts.fetch_add(1, Ordering::AcqRel);
        if self.shutdown_waits_cancelled.load(Ordering::Acquire) {
            return WaitMatchOutcome::Cancelled;
        }
        let timeout_ns = timeout.as_nanos().min(u64::MAX as u128) as u64;
        let deadline = clock.mono_ns().saturating_add(timeout_ns);
        if clock.mono_ns() >= deadline {
            return WaitMatchOutcome::TimedOut;
        }
        let (wake_tx, wake_rx) = bounded(1);
        self.wakers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(wake_tx);

        loop {
            if self.shutdown_waits_cancelled.load(Ordering::Acquire) {
                return WaitMatchOutcome::Cancelled;
            }
            // BC-42：補判模式下，期限到時這一輪的快照就是最後一次判定。
            let last_pass = clock.mono_ns() >= deadline;
            if last_pass && !final_check {
                return WaitMatchOutcome::TimedOut;
            }
            let (snapshot, trimmed, revision) = {
                let window = self.inner.lock().unwrap_or_else(|error| error.into_inner());
                (
                    window.text_from(from).to_string(),
                    window.trimmed,
                    window.revision,
                )
            };
            if self.shutdown_waits_cancelled.load(Ordering::Acquire) {
                return WaitMatchOutcome::Cancelled;
            }
            if !final_check && clock.mono_ns() >= deadline {
                return WaitMatchOutcome::TimedOut;
            }
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::Snapshot);
            let base = from.max(trimmed);
            let found = if let Some(after_end) = after_end {
                let snapshot_len = snapshot.chars().count();
                let mut search_from = 0usize;
                loop {
                    match re.search_from(&snapshot, search_from) {
                        Some(found) if base.saturating_add(found.end as u64) > after_end => {
                            break Some(found);
                        }
                        Some(found) => {
                            let next = found.start.saturating_add(1);
                            if next > snapshot_len {
                                break None;
                            }
                            search_from = next;
                        }
                        None => break None,
                    }
                }
            } else {
                re.search(&snapshot)
            };
            #[cfg(feature = "test-fakes")]
            self.regex_wait_checks.fetch_add(1, Ordering::AcqRel);
            #[cfg(feature = "test-fakes")]
            self.regex_wait_snapshot_end.store(
                base.saturating_add(snapshot.chars().count() as u64),
                Ordering::Release,
            );
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::Judged(found.is_some()));
            if let Some(found) = found {
                return if self.shutdown_waits_cancelled.load(Ordering::Acquire) {
                    WaitMatchOutcome::Cancelled
                } else {
                    WaitMatchOutcome::Matched {
                        end: base.saturating_add(found.end as u64),
                    }
                };
            }
            if self.shutdown_waits_cancelled.load(Ordering::Acquire) {
                return WaitMatchOutcome::Cancelled;
            }
            if last_pass || (!final_check && clock.mono_ns() >= deadline) {
                return WaitMatchOutcome::TimedOut;
            }
            while wake_rx.try_recv().is_ok() {}
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::WakeDrained);
            let changed = self
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .revision
                != revision;
            if changed || self.shutdown_waits_cancelled.load(Ordering::Acquire) {
                continue;
            }
            #[cfg(feature = "test-fakes")]
            self.cancellable_wait_event_for_test(CancellableWaitEvent::BeforeSleep);
            let _ = clock.wait_until_or_cancel(deadline, &wake_rx);
        }
    }

    /// P7 Task 3（測試替身）：固定 `rx_stats` 回報的 10 s bytes（`None` 恢復實際統計）。
    #[cfg(feature = "test-fakes")]
    pub fn set_rx_stats_override(&self, bytes: Option<u64>) {
        self.stats_override
            .store(bytes.unwrap_or(u64::MAX), Ordering::Release);
    }
}

/// reader 在 WAL append 後依序呼叫的 RX 觀察者（DF-15）；不得阻塞於跨 thread 等待、不得回呼 SessionManager。
/// 經 [`spawn_reader_observed`]／[`IoWorker::start_observed`] 傳入（06 `ReaderCtx` 欄位不變）。
pub trait RxObserver: Send + Sync {
    fn on_rx(&self, com: &str, data: &[u8], wal_seq: u64);
    /// 這個 COM 的 RX 目前是否必須逐段立即送到（C9）；預設是。回 `false` 才允許 reader 合併發布。
    fn needs_immediate_rx(&self, _com: &str) -> bool { true }
    /// C9：合併發布的內容；每一段到達時 [`Self::needs_immediate_rx`] 都是 `false`。
    fn on_held_rx(&self, com: &str, data: &[u8], wal_seq: u64) { self.on_rx(com, data, wal_seq) }
    fn prepare_session_event(&self, _com: &str, _event: &str) {}
    fn on_session_event(&self, _com: &str, _event: &str) -> bool { true }
}

/// 等 actor 排空 reader 已成功排入 data lane 的同 epoch RX；到期後保留 receipt 並回報排序證據缺口。
fn wait_for_rx_dispatch(
    safety: &ControlSender,
    epoch: u64,
    rx_seq: u64,
) -> Result<(), PalError> {
    wait_for_rx_dispatch_with_timeout(
        safety,
        epoch,
        rx_seq,
        Duration::from_millis(crate::resources::DRAIN_TIMEOUT_MS),
    )
}

fn wait_for_rx_dispatch_with_timeout(
    safety: &ControlSender,
    epoch: u64,
    rx_seq: u64,
    timeout: Duration,
) -> Result<(), PalError> {
    let (reply, ack) = bounded(1);
    let expired = Arc::new(crate::mailbox::DrainExpiry::new());
    let deadline = Instant::now() + timeout;
    if let Err(error) = safety.send_timeout(
        ControlEvent::DrainDataBarrier {
            epoch,
            rx_seq,
            reply,
            expired: expired.clone(),
        },
        deadline.saturating_duration_since(Instant::now()),
    ) {
        expired.store(true, Ordering::Release);
        return Err(PalError::plain(
            PalErrorKind::Io,
            format!("RX drain barrier 未能送入 actor：{error:?}"),
        ));
    }
    // 測試決定性（二）：以停放狀態等屏障確認就緒（不取出），就緒後回到忙再取出。
    #[cfg(feature = "test-fakes")]
    let _ = sw_pal::fakes::settle::wait_ready_parked(
        "drain 等 RX dispatch 屏障",
        &ack,
        deadline.saturating_duration_since(Instant::now()),
    );
    match ack.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(()) => Ok(()),
        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
            expired.store(true, Ordering::Release);
            Err(PalError::plain(
                PalErrorKind::Io,
                "回收者排空，無 actor 確認 RX dispatch".to_string(),
            ))
        }
        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
            expired.store(true, Ordering::Release);
            Err(PalError::plain(
                PalErrorKind::Io,
                "RX drain barrier 等待逾時，capture 順序未確認：timed out waiting on channel"
                    .to_string(),
            ))
        }
    }
}

#[doc(hidden)]
pub fn wait_for_rx_dispatch_with_timeout_for_test(
    safety: &ControlSender,
    epoch: u64,
    rx_seq: u64,
    timeout: Duration,
) -> Result<(), PalError> {
    wait_for_rx_dispatch_with_timeout(safety, epoch, rx_seq, timeout)
}

#[cfg(all(test, feature = "test-fakes"))]
mod r15_tests {
    use super::RxShared;
    use crossbeam_channel::bounded;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn i294_r15_blocked_human_enqueue_does_not_hold_rescue_gate() {
        let rx = RxShared::new(1024, 0);
        let (jobs_tx, jobs_rx) = bounded(1);
        jobs_tx.send(10_u8).expect("先佔滿 writer queue");
        let (capacity_wait_tx, capacity_wait_rx) = bounded(1);
        let (capacity_release_tx, capacity_release_rx) = bounded(1);
        let producer_rx = Arc::clone(&rx);
        let producer = std::thread::spawn(move || {
            let mut in_flight = producer_rx.begin_human_submit();
            let result = producer_rx.with_human_submit_gate(
                &mut in_flight,
                20_u8,
                |job| {
                    jobs_tx.try_send(job).map_err(|error| match error {
                        crossbeam_channel::TrySendError::Full(job) => {
                            crate::tx_writer::QueueEnqueueError::Full(Box::new(job))
                        }
                        crossbeam_channel::TrySendError::Disconnected(_) => {
                            crate::tx_writer::QueueEnqueueError::Disconnected
                        }
                    })
                },
                || 0,
                |_| {
                    capacity_wait_tx.send(()).expect("容量等待 hook");
                    capacity_release_rx.recv().expect("釋放容量等待");
                },
            );
            drop(in_flight);
            result
        });

        capacity_wait_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("writer queue 滿載後 producer 已在 gate 外等待容量");
        assert!(rx.timeout_rescue_gate_available_for_test());

        let decision_rx = Arc::clone(&rx);
        let decision = std::thread::spawn(move || {
            decision_rx.timeout_rescue_human_seen_for_test(0, 0)
        });
        assert!(
            decision.join().expect("timeout decision thread 正常結束"),
            "尚未排入 writer 的 HumanInFlightGuard 仍須使決策選 human tuple"
        );
        assert_eq!(jobs_rx.recv().expect("取出 queue blocker"), 10);
        capacity_release_tx.send(()).expect("producer 等待容量中");
        assert_eq!(
            jobs_rx.recv_timeout(Duration::from_secs(5)).expect("human job 重試後入列"),
            20
        );
        assert!(producer.join().expect("producer thread 正常結束").is_ok());
    }
}

#[cfg(test)]
mod issue311_window_tests {
    use super::RxShared;
    use sw_pal::fakes::clock::FakeClock;
    use sw_proto::pyre::{compile, PyFlags};

    #[test]
    fn issue311_daemon_secret_tx_consumes_password_prompt_for_human_window() {
        let rx = RxShared::new(1024, 0);
        rx.set_password_prompt_matcher(None, Some("SW_I311_UNLOCK".into()));
        rx.observe_password_prompt_bytes(b"Password:");
        assert!(rx.human_password_window_active(), "密碼提示出現時 human 窗口啟用");
        let answered = rx.password_prompt_generation();
        rx.consume_password_prompt_after_secret_tx(answered);
        assert!(
            !rx.human_password_window_active(),
            "daemon 已回答這一代提示：之後 human 輸入的一行不得再當成 secret"
        );
        rx.observe_password_prompt_bytes(b"\r\nPassword:");
        assert!(rx.human_password_window_active(), "新的密碼提示照常啟用 human 窗口");

        // secret 寫出期間才出現的新提示不得被消耗：只消耗送出當下記下的世代。
        let before_tx = rx.password_prompt_generation();
        rx.observe_password_prompt_bytes(b"\r\nPassword:");
        rx.consume_password_prompt_after_secret_tx(before_tx);
        assert!(
            rx.human_password_window_active(),
            "寫出期間出現的新密碼提示仍須啟用 human 窗口"
        );
    }

    #[test]
    fn issue311_human_secret_echo_registration_storage_is_bounded() {
        let rx = RxShared::new(1024, 0);
        rx.set_password_prompt_matcher(None, Some("SW_I311_UNLOCK".into()));
        rx.observe_password_prompt_bytes(b"Password:");
        let stream = vec![b'Z'; 1024 * 2 + 37];
        let clock = FakeClock::new();

        for chunk in stream.chunks(113) {
            let ((), secret_len, confirmed) =
                rx.with_human_tx_window(chunk, &*clock, |classified| {
                    assert_eq!(classified, chunk.len());
                    ((), chunk.len(), false)
                });
            assert_eq!(secret_len, chunk.len());
            assert_eq!(confirmed, chunk.len());
            assert_eq!(
                rx.issue311_test_human_secret_echo_storage_len(),
                0,
                "手動 echo 窗口不得保存 secret bytes"
            );
        }

        for byte in stream {
            assert_eq!(
                rx.issue311_test_mask_secret_echo(&[byte]),
                b"*".to_vec(),
                "跨上限後無換行 RX 每個 byte 都必須遮罩"
            );
            assert_eq!(
                rx.issue311_test_human_secret_echo_storage_len(),
                0,
                "連續 RX 不得讓手動 echo 窗口保存 secret bytes"
            );
        }
    }

    #[test]
    fn issue311_reader_drain_success_reenables_settlement_without_spending_line() {
        let rx = RxShared::new(1024, 0);
        {
            let mut window = rx.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
            window.human_rx_newlines_pending = 2;
            window.human_rx_newline_can_end = false;
            window.human_rx_resync_extra_newline = true;
            window.human_window_deadline = Some(5_000_000_000);
        }

        rx.reader_drain_succeeded();
        {
            let window = rx.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(window.human_rx_newlines_pending, 2);
            assert!(window.human_rx_newline_can_end);
            assert!(window.human_rx_resync_extra_newline);
        }

        assert_eq!(
            rx.issue311_test_mask_secret_echo(b"password\r\nfirst\r\nsecond\r\n"),
            b"********\r\n*****\r\nsecond\r\n",
            "成功 drain 不能提早消耗行數；reader 追上後只保留最多一行額外遮罩"
        );
    }

    fn r2f4_mask_state(
        input_open: bool,
        pending_newlines: u32,
        deadline: Option<u64>,
        prompt_candidate: &[u8],
    ) -> super::HumanSecretMaskState {
        let mut window = super::SecretEchoWindow::default();
        window.human_input_open = input_open;
        window.human_input_written = input_open || pending_newlines > 0;
        window.human_writes_in_flight = usize::from(input_open);
        window.human_rx_newlines_pending = pending_newlines;
        window.human_rx_newline_can_end = !input_open && pending_newlines > 0;
        window.human_window_deadline = deadline;
        window.human_prompt_candidate = prompt_candidate.to_vec();
        super::HumanSecretMaskState::from(&window)
    }

    #[test]
    fn r2f4_bc16_nonempty_at_expired_deadline_stays_masked() {
        let deadline = 5_000_000_000;
        let mut state = r2f4_mask_state(false, 1, Some(deadline), b"");

        let chunk = RxShared::mask_human_secret_state(&mut state, b"abc", None);

        assert_eq!(chunk.bytes, b"***", "deadline 到期的非空資料仍逐 byte 遮罩");
        assert_eq!(
            state.human_window_deadline,
            Some(deadline),
            "非空資料不得清除 idle settlement deadline"
        );
        assert_eq!(
            state.human_rx_newlines_pending, 1,
            "沒有 RX 行尾不得結束窗口"
        );
    }

    #[test]
    fn r2f4_bc16_input_open_and_unconfirmed_write_ignore_idle_expiry() {
        let mut state = r2f4_mask_state(true, 0, None, b"");

        let chunk = RxShared::mask_human_secret_state(&mut state, b"abc", None);

        assert_eq!(chunk.bytes, b"***");
        assert!(state.human_input_open);
        assert_eq!(state.human_window_deadline, None);
        assert_eq!(state.human_rx_newlines_pending, 0);
    }

    #[test]
    fn r2f4_bc16_newline_and_crlf_boundaries() {
        let mut cr = r2f4_mask_state(false, 1, Some(5_000_000_000), b"");
        let first = RxShared::mask_human_secret_state(&mut cr, b"abc\r", None);
        assert_eq!(first.bytes, b"***\r");
        assert_eq!(cr.human_rx_newlines_pending, 0);
        assert_eq!(cr.human_window_deadline, None);

        let mut lf = r2f4_mask_state(false, 1, Some(5_000_000_000), b"");
        let lf_chunk = RxShared::mask_human_secret_state(&mut lf, b"abc\n", None);
        assert_eq!(lf_chunk.bytes, b"***\n");
        assert_eq!(lf.human_rx_newlines_pending, 0);

        let mut packed = r2f4_mask_state(false, 1, Some(5_000_000_000), b"");
        let packed_chunk = RxShared::mask_human_secret_state(&mut packed, b"abc\r\nP", None);
        assert_eq!(packed_chunk.bytes, b"***\r\nP");

        let mut split = r2f4_mask_state(false, 1, Some(5_000_000_000), b"");
        let cr_chunk = RxShared::mask_human_secret_state(&mut split, b"abc\r", None);
        let lf_chunk = RxShared::mask_human_secret_state(&mut split, b"\nP", None);
        assert_eq!([cr_chunk.bytes, lf_chunk.bytes].concat(), b"***\r\nP");
    }

    #[test]
    fn r2f4_bc16_continuous_data_has_no_forced_cap() {
        let deadline = 5_000_000_000;
        let mut state = r2f4_mask_state(false, 1, Some(deadline), b"");
        let input = vec![b'Z'; 70 * 1024];

        let chunk = RxShared::mask_human_secret_state(&mut state, &input, None);

        assert_eq!(chunk.bytes.len(), input.len());
        assert!(chunk.bytes.iter().all(|byte| *byte == b'*'));
        assert_eq!(state.human_rx_newlines_pending, 1);
        assert_eq!(state.human_window_deadline, Some(deadline));
        assert!(
            state.human_prompt_candidate.is_empty(),
            "保護狀態不得保存 RX secret"
        );
    }

    #[test]
    fn r2f4_bc16_late_echo_after_boundary_is_plain() {
        let mut after_idle = r2f4_mask_state(false, 0, None, b"");
        let late = RxShared::mask_human_secret_state(&mut after_idle, b"abc\r\n", None);
        assert_eq!(late.bytes, b"abc\r\n");

        let mut after_rx_line = r2f4_mask_state(false, 1, Some(5_000_000_000), b"");
        let async_line = RxShared::mask_human_secret_state(&mut after_rx_line, b"A\r\n", None);
        let late_echo = RxShared::mask_human_secret_state(&mut after_rx_line, b"abc", None);
        assert_eq!(async_line.bytes, b"*\r\n");
        assert_eq!(late_echo.bytes, b"abc");
    }

    #[test]
    fn r2f4_bc16_write_outcomes_keep_window_boundaries() {
        for (label, confirmed, unknown, expected_open, expected_written) in [
            ("NotSubmitted", 0, false, false, false),
            ("WouldBlock", 0, false, false, false),
            ("Unknown", 0, true, true, true),
            ("Partial", 2, false, true, true),
        ] {
            let rx = RxShared::new(1024, 0);
            rx.set_password_prompt_matcher(None, Some("R2F4_UNLOCK".into()));
            rx.observe_password_prompt_bytes(b"Password:");
            let clock = FakeClock::new();
            let (outcome, secret_len, accepted) =
                rx.with_human_tx_window(b"abc\r", &*clock, |classified| {
                    assert_eq!(classified, 3, "{label} 應辨識三個 secret bytes");
                    (label, confirmed, unknown)
                });

            assert_eq!(outcome, label);
            assert_eq!(secret_len, 3);
            assert_eq!(accepted, confirmed);
            let window = rx.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(window.human_input_open, expected_open, "{label}");
            assert_eq!(window.human_input_written, expected_written, "{label}");
            assert_eq!(window.human_writes_in_flight, 0, "{label}");
            assert_eq!(window.human_rx_newlines_pending, 0, "{label}");
            assert_eq!(window.human_window_deadline, None, "{label}");
            drop(window);

            let bytes = rx.issue311_test_mask_secret_echo(b"abc");
            assert_eq!(
                bytes,
                if expected_open { b"***".to_vec() } else { b"abc".to_vec() },
                "{label} outcome 的既有遮罩結果"
            );
        }
    }

    #[cfg(feature = "test-fakes")]
    #[test]
    fn r2f4_bc16_human_idle_does_not_disarm_login_matcher() {
        let rx = RxShared::new(1024, 0);
        {
            let mut window = rx.secret_echo.lock().unwrap_or_else(|e| e.into_inner());
            window.human_rx_newlines_pending = 1;
            window.human_rx_newline_can_end = true;
            window.human_window_deadline = Some(0);
        }
        let _guard = rx.arm_secret_echo(b"secret");
        let prefix = rx.issue311_test_mask_secret_echo(b"sec");

        assert_eq!(prefix, b"***");
        assert_eq!(rx.issue311_test_pending_secret_echo_len(), 3);
        let idle = rx
            .r2f4_settle_human_idle_for_test(0)
            .expect("D 時 idle 結算手動窗口");
        assert!(idle.is_empty(), "human idle 不發布自動 matcher 前綴");
        assert_eq!(
            rx.secret_echo
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .human_rx_newlines_pending,
            0,
            "human idle 結束手動窗口"
        );
        assert_eq!(rx.issue311_test_pending_secret_echo_len(), 3);
        assert_eq!(rx.issue311_test_mask_secret_echo(b"ret"), b"***");
        assert_eq!(rx.issue311_test_pending_secret_echo_len(), 0);
    }

    #[test]
    fn r2f4_bc16_idle_settles_candidate_without_republication() {
        let mut state = r2f4_mask_state(false, 1, Some(5_000_000_000), b"root@t:/# ");

        let rx_window = RxShared::settle_human_secret_state(&mut state, 5_000_000_000)
            .expect("D 時有效讀空結算窗口");

        assert_eq!(rx_window, b"**********");
        assert_eq!(state.human_window_deadline, None);
        assert!(state.human_prompt_candidate.is_empty());
        assert_eq!(state.human_rx_newlines_pending, 0);
    }

    #[test]
    fn r2f4_bc16_drain_uses_same_idle_settlement() {
        let mut state = r2f4_mask_state(false, 2, Some(5_000_000_000), b"");
        state.human_rx_newline_can_end = false;
        state.human_rx_resync_extra_newline = true;

        let rx_window = RxShared::settle_human_secret_state(&mut state, 5_000_000_000)
            .expect("drain D 時有效讀空結算窗口");

        assert_eq!(rx_window, b"");
        assert_eq!(state.human_rx_newlines_pending, 0);
        assert_eq!(state.human_window_deadline, None);
    }

    #[test]
    fn r2f4_bc16_resync_line_budget_and_idle_are_distinct() {
        let mut continuous = r2f4_mask_state(false, 2, Some(5_000_000_000), b"");
        continuous.human_rx_newline_can_end = true;
        continuous.human_rx_resync_extra_newline = true;

        let chunk = RxShared::mask_human_secret_state(
            &mut continuous,
            b"abc\r\nfirst\r\nsecond\r\n",
            None,
        );

        assert_eq!(chunk.bytes, b"***\r\n*****\r\nsecond\r\n");
        assert_eq!(continuous.human_rx_newlines_pending, 0);

        let mut idle = r2f4_mask_state(false, 2, Some(5_000_000_000), b"");
        idle.human_rx_newline_can_end = false;
        idle.human_rx_resync_extra_newline = true;
        let settled = RxShared::settle_human_secret_state(&mut idle, 5_000_000_000)
            .expect("drain D 時有效讀空結算 resync 窗口");
        assert_eq!(settled, b"");
        assert_eq!(idle.human_rx_newlines_pending, 0);
        let after_idle = RxShared::mask_human_secret_state(&mut idle, b"A\r\n", None);
        assert_eq!(after_idle.bytes, b"A\r\n");
    }

    #[test]
    fn r2f4_bc16_split_prompt_candidate_stays_internal() {
        let shell = compile("(?m)^root@t:/# ", PyFlags(0)).expect("shell prompt regex");
        let mut shell_state = r2f4_mask_state(true, 0, None, b"");
        let shell_chunk = RxShared::mask_human_secret_state(
            &mut shell_state,
            b"abc\r\nWelcome\r\nroot@t:/# ",
            Some(&shell),
        );
        assert_eq!(shell_chunk.bytes, b"***\r\n*******\r\n**********");
        assert_eq!(
            shell_chunk.rx_window,
            b"***\r\n*******\r\nroot@t:/# "
        );
        assert!(shell_state.human_prompt_seen);
        assert!(shell_state.human_input_open);

        let bcm = compile("(?m)^router> ", PyFlags(0)).expect("BCM prompt regex");
        let mut bcm_state = r2f4_mask_state(true, 0, None, b"");
        let first =
            RxShared::mask_human_secret_state(&mut bcm_state, b"abc\r\nrouter>", Some(&bcm));
        let tail = RxShared::mask_human_secret_state(&mut bcm_state, b" ", Some(&bcm));
        assert_eq!(first.bytes, b"***\r\n*******");
        assert_eq!(tail.bytes, b"*");
        assert_eq!(
            [first.rx_window, tail.rx_window].concat(),
            b"***\r\nrouter> "
        );
        assert!(bcm_state.human_prompt_seen);
    }

    #[test]
    fn r2f4_bc16_terminal_events_keep_epoch_cleanup() {
        let mut window = super::SecretEchoWindow::default();
        window.human_input_open = true;
        window.human_input_written = true;
        window.human_writes_in_flight = 1;
        window.human_rx_newlines_pending = 2;
        window.human_window_deadline = Some(0);

        RxShared::reset_human_secret_window(&mut window);

        assert!(!window.human_input_open);
        assert_eq!(window.human_rx_newlines_pending, 0);
        assert_eq!(window.human_window_deadline, None);
        assert!(window.human_prompt_candidate.is_empty());
    }
}

#[cfg(test)]
mod issue364_resume_scan_tests {
    //! issue 364 R2：續掃起點（`resume`）是先前已確認的完整段終點，本身就是可證明的行首。
    //! 視窗剛好修剪到 `resume`（相對偏移 0）時，該行的 prompt 候選仍須採用；只有被修剪強迫跳到
    //! 視窗開頭（起點不是 `resume`）時，才因無法證明行首而不採。
    use super::{scan_prompt_candidates, RxWindow};
    use sw_proto::pyre::{compile, PyFlags};

    fn window(trimmed: u64, text: &str) -> RxWindow {
        RxWindow {
            text: text.to_owned(),
            text_chars: text.chars().count(),
            trimmed,
            ..RxWindow::default()
        }
    }

    #[test]
    fn i364_resume_at_trimmed_window_start_is_a_proven_line_start() {
        let prompt = compile("(?m)^root@t:/# ", PyFlags(0)).expect("shell prompt regex");
        // 視窗修剪到偏移 10，恰好等於續掃起點：prompt 位於已證明的行首，必須採用。
        let scan = scan_prompt_candidates(&window(10, "root@t:/# "), 4, Some(10), &[], &prompt, 1);
        assert_eq!(scan.adopted, vec![10], "resume 恰為視窗開頭時，該行 prompt 仍須採用");
    }

    #[test]
    fn i364_trim_forced_window_start_is_not_a_proven_line_start() {
        let prompt = compile("(?m)^root@t:/# ", PyFlags(0)).expect("shell prompt regex");
        // 修剪越過續掃起點（12 > 10）：起點被強迫跳到視窗開頭，無法證明行首，不採。
        let scan = scan_prompt_candidates(&window(12, "root@t:/# "), 4, Some(10), &[], &prompt, 1);
        assert!(scan.adopted.is_empty(), "修剪強迫的視窗開頭不得當成行首");
    }

    #[test]
    fn i364_resume_inside_window_stays_eligible() {
        let prompt = compile("(?m)^root@t:/# ", PyFlags(0)).expect("shell prompt regex");
        // 續掃起點在視窗內部（相對偏移 > 0）：照舊採用。
        let scan = scan_prompt_candidates(
            &window(6, "abcd\nroot@t:/# "),
            4,
            Some(11),
            &[],
            &prompt,
            1,
        );
        assert_eq!(scan.adopted, vec![11]);
    }
}

#[cfg(test)]
mod published_snapshot_tests {
    use super::{ActorDispatchGate, PublishedBatch, RxShared, RxSnapshot};
    use crate::command_completion::allocation_bytes;

    /// D6／G2：取較早一批發布當下的內容時，只複製到該批為止的文字，其餘欄位與原快照相同。
    #[test]
    fn earlier_published_view_copies_only_the_text_it_keeps() {
        for unit in ["x", "中"] {
            let gate = ActorDispatchGate::new_for_session(r"(?m)^root@t:.*# ");
            let rx = RxShared::new_with_actor_dispatch_gate(65_536, 0, gate);
            rx.activate_epoch(1);
            rx.append(unit.repeat(32_000).as_bytes(), 1, 1, 1);
            let snapshot = rx.snapshot_from(0);
            assert_eq!(snapshot.text.chars().count(), 32_000);
            for kept in [0usize, 10, 32_000, 40_000] {
                let batch = PublishedBatch {
                    end_offset: snapshot.base + kept as u64,
                    watermark: (1, 7),
                    published_at: 1,
                };
                let (view, total, _) = allocation_bytes::measure(|| snapshot.as_published_at(&batch));
                let text: String = snapshot.text.chars().take(kept).collect();
                assert!(total <= text.len() + 256, "保留 {} bytes 卻配置 {total}", text.len());
                let expected = RxSnapshot { text, watermark: (1, 7), ..snapshot.clone() };
                assert_eq!(format!("{view:?}"), format!("{expected:?}"));
            }
        }
    }
}

#[cfg(test)]
mod issue264_half_line_tests {
    //! issue 264：實機端到端測試台（`tests/i264_half_line.rs`）做不出的交錯與板端畫面。
    //! - Windows 重疊寫入：OS submit 先回 `Pending`，寫入期間 RX 照常發布，最後才回報確認的位元組數。
    //! - 200 ms 判定只看期滿當下的 RX，期滿之後才到的內容不得改變結果。
    //! - 最後一個未換行的行以板端畫面判斷（控制序列、CR 重畫、退格、寬字元、視窗裁切）。
    //! - 跨連線世代的寫入回報（規則 E）：正式路徑先收完舊 writer 才開新連線，整合測試台做不出「重連之後舊回報才到」。
    use super::{
        ActorDispatchGate, HumanLineTx, HumanStateEventKind, HumanTxState, LeaseTxSubmit, RxShared,
        HALF_LINE_SETTLE_NS,
    };
    use crate::tx_writer::{Fence, FenceReject, FenceSubmitGate, OpId, TxClass, TxPermit};
    use crate::Mono;
    use std::cell::Cell;
    use std::sync::Arc;
    use std::time::Duration;
    use sw_pal::fakes::clock::FakeClock;
    use sw_pal::traits::{Clock, SubmitGate, SubmitStep};

    const SHELL_REGEX: &str = ".*[$#] $";
    const PROMPT: &str = "root@t:/# ";
    const MS: u64 = 1_000_000;

    struct Rig {
        rx: Arc<RxShared>,
        clock: Arc<FakeClock>,
        rx_seq: Cell<u64>,
        op: Cell<u64>,
        /// 這條連線的世代（writer 與 RX 視窗共用）。
        epoch: u64,
    }

    impl Rig {
        fn new(max_chars: usize) -> Rig {
            let gate = ActorDispatchGate::new_for_session(SHELL_REGEX);
            let rig = Rig {
                rx: RxShared::new_with_actor_dispatch_gate(max_chars, 0, gate),
                clock: FakeClock::new(),
                rx_seq: Cell::new(0),
                op: Cell::new(0),
                epoch: 1,
            };
            rig.rx.activate_epoch(1);
            rig.advance(MS);
            rig.publish(PROMPT);
            rig
        }

        fn advance(&self, ns: u64) {
            self.clock.advance(Duration::from_nanos(ns));
        }

        fn publish(&self, text: &str) {
            self.rx_seq.set(self.rx_seq.get() + 1);
            self.rx
                .append(text.as_bytes(), self.clock.mono_ns(), self.epoch, self.rx_seq.get());
        }

        fn human_with(&self, keys: &[u8], step: SubmitStep, during: impl FnOnce(&Rig)) {
            let op = self.submit_human(keys, step);
            during(self);
            self.report_human(op, keys, keys.len(), false);
        }

        /// human TX 交給 UART（尚未回報）；回傳 op id。
        fn submit_human(&self, keys: &[u8], step: SubmitStep) -> u64 {
            self.op.set(self.op.get() + 1);
            let line = human_line(self.op.get());
            let human = Some((keys, true, 0));
            let mut submit = || step.clone();
            self.rx.observe_tx_submit(
                None,
                false,
                self.epoch,
                human,
                Some(line),
                &*self.clock,
                &mut submit,
            );
            self.op.get()
        }

        /// 本連線的 writer 回報 human TX 的寫入結果。
        fn report_human(&self, op: u64, keys: &[u8], confirmed: usize, unknown: bool) {
            self.rx
                .finish_human_raw_tx(self.epoch, keys, confirmed, unknown, Some(human_line(op)));
        }

        /// 本連線的 writer 回報 agent 命令的寫入結果。
        fn report_command(&self, payload: &[u8], confirmed: usize) {
            self.rx.finish_command_tx(self.epoch, payload, confirmed);
        }

        /// 本連線的 writer 回報 interactive_send 的寫入結果。
        fn report_lease(&self, accepted: &[u8], submit: Option<LeaseTxSubmit>) {
            self.rx.finish_lease_tx(accepted, submit);
        }

        /// 重新連線：新連線有自己的 RX 視窗並接管同一個 session gate；`self` 留給舊 writer 回報。
        fn reconnect(&self) -> Rig {
            let gate = self.rx.actor_dispatch_gate();
            let next = Rig {
                rx: RxShared::new_with_actor_dispatch_gate(4096, self.clock.mono_ns(), gate),
                clock: Arc::clone(&self.clock),
                rx_seq: Cell::new(0),
                op: Cell::new(self.op.get() + 100),
                epoch: self.epoch + 1,
            };
            next.rx.activate_epoch(next.epoch);
            next.advance(MS);
            next.publish(PROMPT);
            next
        }

        /// 閘門狀態（在途 human 行、半行與輔助欄位、最後一次 human TX）與 BC-22 的 pending 欄位；不含送出中的脈絡。
        fn gate_facts(&self) -> String {
            let gate = self.rx.actor_dispatch_gate();
            let human = gate.state.lock().unwrap();
            format!(
                "lines={:?} open={} half={:?} seq={} last={:?} pending={:?}",
                (
                    human.human_lines,
                    human.human_line_boundary,
                    human.human_line_scan,
                    &human.human_line_adopted,
                    &human.human_line_client,
                    human.human_line_job,
                ),
                human.human_raw_line_open,
                human.half_line,
                human.raw_human_tx_seq,
                (
                    human.last_human_tx_mono,
                    human.human_tx_epoch,
                    human.last_human_tx_rx_offset,
                    human.human_tx_generation,
                ),
                (
                    human.pending_human,
                    human.pending_human_epoch,
                    human.pending_human_rx_offset,
                ),
            )
        }

        /// BC-22 的 human 狀態事件紀錄。
        fn history(&self) -> Vec<(Mono, HumanStateEventKind, HumanTxState)> {
            let gate = self.rx.actor_dispatch_gate();
            let human = gate.state.lock().unwrap();
            human
                .human_state_events
                .iter()
                .map(|event| (event.mono_ns, event.kind, event.state))
                .collect()
        }

        /// 一般 human TX：submit 當下即確認。
        fn human(&self, keys: &[u8]) {
            self.human_with(keys, SubmitStep::Accepted(keys.len()), |_| {});
        }

        /// Windows 重疊寫入：submit 回 `Pending`，`during` 期間發布 RX，最後確認全部位元組。
        fn human_pending(&self, keys: &[u8], during: impl FnOnce(&Rig)) {
            self.human_with(keys, SubmitStep::Pending, during);
        }

        /// 閘門此刻看到的半行狀態。
        fn half_line(&self) -> bool {
            self.rx.human_line_snapshot(self.clock.mono_ns()).half_line
        }

        fn lines(&self) -> usize {
            self.rx.human_line_snapshot(self.clock.mono_ns()).lines
        }
    }

    fn human_line(op_id: u64) -> HumanLineTx<'static> {
        HumanLineTx { op_id, client_id: Some("c"), opens_lines: true }
    }

    /// J23：沒有 RX 或控制事件時只等命令期限，不以 50 ms 定時重查。
    #[test]
    #[cfg(feature = "test-fakes")]
    fn j23_command_wait_does_not_advance_injected_clock() {
        let rx = RxShared::new(1024, 0);
        let clock = FakeClock::new();
        let (entered, waiting) = crossbeam_channel::bounded(1);
        let (resume, resumed) = crossbeam_channel::bounded(1);
        *rx.snapshot_wait_sleep_hook.lock().unwrap() = Some(Arc::new(move |_, wait| {
            assert_eq!(wait, Duration::from_secs(120));
            entered.send(()).unwrap();
            resumed.recv_timeout(Duration::from_secs(30)).unwrap();
        }));
        let waiting_rx = rx.clone();
        let waiting_clock = clock.clone();
        let (finished, result) = crossbeam_channel::bounded(1);
        let waiter = std::thread::spawn(move || {
            let found = waiting_rx.wait_for_match_from(0, Duration::from_secs(120),
                &*waiting_clock, || false, |_| false);
            finished.send(found.is_some()).unwrap();
        });
        // 期限與訂閱已建立才推進；邏輯期限長於保護時間，真實逾時不能掩蓋漏訂閱。
        waiting.recv_timeout(Duration::from_secs(30)).expect("等待者已建立期限");
        assert_eq!(clock.mono_ns(), 0, "命令等待者不得推進注入的時鐘");
        clock.advance(Duration::from_nanos(120_000_000_000 - 1));
        // J30：第一次放行後必須重判，再以剩餘 1 ns 進入第二次停放。
        let (reentered, rewaiting) = crossbeam_channel::bounded(1);
        let (reresume, reresumed) = crossbeam_channel::bounded(1);
        *rx.snapshot_wait_sleep_hook.lock().unwrap() = Some(Arc::new(move |at, wait| {
            assert_eq!(at, 120_000_000_000 - 1);
            assert_eq!(wait, Duration::from_nanos(1));
            reentered.send(()).unwrap();
            reresumed.recv_timeout(Duration::from_secs(30)).unwrap();
        }));
        resume.send(()).unwrap();
        let parked_again = rewaiting.recv_timeout(Duration::from_secs(30));
        if parked_again.is_err() { clock.advance(Duration::from_nanos(1)); rx.wake_all(); }
        assert!(parked_again.is_ok(), "期限前重判必須再次停放，提早逾時不可通過");
        assert!(result.try_recv().is_err(), "期限前 1 ns 不得逾時");
        clock.advance(Duration::from_nanos(1));
        reresume.send(()).unwrap();
        // 成功路徑只有時鐘通知；RX 喚醒只能用於失敗後清理。
        let done = result.recv_timeout(Duration::from_secs(30));
        if done.is_err() { rx.wake_all(); }
        waiter.join().unwrap();
        assert!(!done.expect("只靠時鐘通知必須在期限當下返回"));
        // 剩 1 ns 時真實逾時也會立刻返回；兩次都必須確實收到時鐘通知，才算沒有漏訂閱。
        assert_eq!(*rx.clock_wakes_for_test.lock().unwrap(), [true, true], "期限前與期限當下各有一次時鐘通知");
    }

    #[test]
    #[cfg(feature = "test-fakes")]
    fn j23_command_wait_has_no_fifty_ms_poll() {
        let rig = Rig::new(4096);
        let (tx, seen) = crossbeam_channel::bounded(1);
        *rig.rx.snapshot_wait_sleep_hook.lock().unwrap() = Some(Arc::new(move |_, wait| {
            tx.send(wait).unwrap();
        }));
        let rx = rig.rx.clone();
        let clock = rig.clock.clone();
        let waiter = std::thread::spawn(move || {
            rx.wait_for_snapshot_from(0, Duration::from_secs(10), &*clock, |_| None::<()>)
        });
        let observed = seen.recv_timeout(Duration::from_secs(30));
        rig.advance(10_000 * MS);
        rig.rx.wake_all();
        assert!(matches!(waiter.join().unwrap(), super::SnapshotWaitResult::TimedOut { .. }));
        assert_eq!(observed.unwrap(), Duration::from_secs(10), "只等命令真正期限");
    }

    /// V053-6744bd9-3：pending 比輪詢早到期時，實際睡眠只到 pending，而不是再多等 50 ms。
    #[test]
    #[cfg(feature = "test-fakes")]
    fn i415_pending_deadline_shortens_actual_snapshot_sleep() {
        let rig = Rig::new(4096);
        rig.rx.set_line_quiet_override_for_test(Some(40 * MS));
        rig.human(b"ls\r");
        rig.publish("\r\nroot@t:/# ");
        let due = rig.clock.mono_ns() + 40 * MS;
        rig.advance(30 * MS);
        let (tx, seen) = crossbeam_channel::bounded(1);
        *rig.rx.snapshot_wait_sleep_hook.lock().unwrap() = Some(Arc::new(move |at, wait_for| {
            tx.send((at, wait_for)).unwrap();
        }));
        let rx = rig.rx.clone();
        let clock = rig.clock.clone();
        let waiter = std::thread::spawn(move || {
            rx.wait_for_snapshot_from(0, Duration::from_secs(2), &*clock, |snapshot| {
                (!snapshot.human_tx_state.pending_human).then_some(())
            })
        });
        let observed = seen.recv_timeout(Duration::from_secs(30));
        // 即使斷言失敗也先通知並收回本測試的執行緒。
        rig.advance(10 * MS);
        rig.rx.wake_all();
        assert!(matches!(waiter.join().unwrap(), super::SnapshotWaitResult::Matched { .. }));
        let (at, sleep) = observed.expect("等待實際 Condvar 睡眠事件");
        assert_eq!(at + sleep.as_nanos() as u64, due, "應在 pending 到期重判");
        assert_eq!(sleep, Duration::from_millis(10), "舊實作會睡 50 ms");
    }

    /// C2：不足期間的間隔 Q−1 不重設，Q 與 Q＋1 重設；之後先有不足 RX 也等真正足夠的那批。
    #[test]
    #[cfg(feature = "test-fakes")]
    fn i415_c2_insufficient_gap_boundary_and_sufficient_publish_time() {
        for gap in [40 * MS - 1, 40 * MS, 40 * MS + 1] {
            let rig = Rig::new(4096);
            rig.rx.set_line_quiet_override_for_test(Some(40 * MS));
            rig.human(b"sh job.sh\r");
            rig.publish("\r\nroot@t:/# \r\npartial");
            let first = rig.clock.mono_ns();
            rig.advance(gap);
            rig.publish("more");
            rig.advance(MS);
            rig.publish("end\r\n");
            let restored = rig.clock.mono_ns();
            let [line, pending] = rig.rx.human_gate_quiet_for_test();
            assert_eq!(line, pending, "gap={gap}：同一份邏輯");
            let expected = if gap < 40 * MS { first } else { restored };
            assert_eq!(line.unwrap().0, expected, "gap={gap}：C 起點");
            assert_eq!(line.unwrap().2, Some(restored + 40 * MS), "恢復後等滿 Q");
        }
    }

    /// V053-1dc74e3-2：實際 PromptSettled 事件及完成擷取的歷史快照都不得倒填。
    #[test]
    #[cfg(feature = "test-fakes")]
    fn i415_restored_candidate_preserves_pending_history() {
        let rig = Rig::new(4096);
        rig.rx.set_line_quiet_override_for_test(Some(40 * MS));
        rig.rx.begin_command_completion_observation(1);
        rig.human(b"sh job.sh\r");
        let before = rig.rx.human_tx_state();
        rig.publish("\r\nroot@t:/# ");
        let first = rig.clock.mono_ns();
        for _ in 1..40 {
            rig.advance(20 * MS);
            rig.publish("x");
        }
        assert!(rig.rx.human_tx_state().pending_human);
        rig.advance(20 * MS);
        let restored = rig.clock.mono_ns();
        assert_eq!(restored, first + 800 * MS);
        rig.publish("\r\n");
        assert!(!rig.rx.human_tx_state().pending_human);
        let settled = rig.history().into_iter()
            .find(|(_, kind, _)| *kind == HumanStateEventKind::PromptSettled).unwrap();
        assert_eq!(settled.0, restored, "事件不得倒填 C");
        let gate = rig.rx.actor_dispatch_gate();
        let human = gate.state.lock().unwrap();
        let window = rig.rx.inner.lock().unwrap();
        for (at, pending) in [(restored - 1, true), (restored, false)] {
            let snapshot = super::snapshot_from_window_at(
                &window, 0, at, before, window.watermark, &human, gate.prompt_regex(),
            );
            assert_eq!(snapshot.human_tx_state.pending_human, pending, "deadline={at}");
        }
    }

    /// 115200 8N1 持續 log、每行 80 bytes；每段 40 行以批次實際線速推時鐘，只量 RX 發布成本。
    #[test]
    #[cfg(feature = "test-fakes")]
    fn i415_rx_cost_115200() {
        for lines in [1, 10] {
            let batch = format!("{}log:", format!("{}\r\n", "x".repeat(78)).repeat(lines));
            let batches_per_trace = 40 / lines;
            for active in [false, true] {
                let mut elapsed = Duration::ZERO;
                let samples = 400;
                for _ in 0..samples / batches_per_trace {
                    let rig = Rig::new(4096);
                    rig.rx.set_line_quiet_override_for_test(Some(crate::line_quiet::quiet_ns(115_200, 8, false, 1)));
                    if active { rig.human(b"sh job.sh\r"); }
                    rig.publish("\r\nroot@t:/# \r\nlog:");
                    for _ in 0..batches_per_trace {
                        rig.advance(batch.len() as u64 * 10 * 1_000_000_000 / 115_200);
                        let started = std::time::Instant::now();
                        rig.publish(&batch);
                        elapsed += started.elapsed();
                    }
                    if active {
                        assert_eq!(rig.lines(), 1, "取樣期間須持續有 human 行在途");
                        assert!(rig.rx.human_tx_state().pending_human);
                    }
                }
                println!("115200 lines={lines} active={active} samples={samples} ns_per_batch={}", elapsed.as_nanos() / samples as u128);
            }
        }
    }

    /// D4：閒置 RX 不進 split／掃描；在途時只有共同 helper 處理各段，每段都沿用原批次時刻。
    #[test]
    #[cfg(feature = "test-fakes")]
    fn i415_d4_idle_skips_segments_and_active_uses_batch_times() {
        let rig = Rig::new(4096);
        let gate = rig.rx.actor_dispatch_gate();
        {
            let mut human = gate.state.lock().unwrap();
            let mut window = rig.rx.inner.lock().unwrap();
            assert_eq!(super::append_human_gate_segments_locked(
                &mut human, &mut window, "a\nb\nc", None, rig.epoch, 5 * MS, 7 * MS,
            ), 0, "沒有在途行與 pending，不切段也不掃描");
        }
        rig.human(b"less f\r");
        rig.human(b"q");
        let prompt = gate.prompt_regex();
        let mut human = gate.state.lock().unwrap();
        let mut window = rig.rx.inner.lock().unwrap();
        human.line_quiet_override_for_test = Some(40 * MS);
        assert_eq!(super::append_human_gate_segments_locked(
            &mut human, &mut window, "\r\nroot@t:/# \r\nlog:", prompt.as_deref(), rig.epoch, 10 * MS, 12 * MS,
        ), 3);
        let quiet = human.line_quiet.as_ref().unwrap();
        assert_eq!((quiet.first_at, quiet.last_rx_at), (12 * MS, 10 * MS));
        assert_eq!(quiet.candidate.as_ref().unwrap().settled.as_ref().unwrap().published_at, 12 * MS);
    }

    /// E1：human 行與 pending 使用同一個實際 prompt 起點；單純 log 重畫不換身分。
    #[test]
    #[cfg(feature = "test-fakes")]
    fn i415_e1_human_and_pending_share_redraw_identity() {
        for (before, after) in [
            ("\r\n", "root@t:/# \rlog\r\n"),
            ("\r\nroot@t:/old# \r", "\x1b[2Kroot@t:/new# "),
            ("\r\nroot@t:/old# \x1b[1G", "\x1b[2Kroot@t:/new# "),
            ("\r\nroot@t:/old# \x1b[G", "\x1b[2Kroot@t:/new# \rlog\r\n"),
            ("\r\n雜訊\r\n", "root@t:/# \rlog\r\n"),
        ] {
            let rig = Rig::new(4096);
            rig.rx.set_line_quiet_override_for_test(Some(40 * MS));
            rig.human(b"less f\r");
            rig.human(b"q");
            let base = {
                let window = rig.rx.inner.lock().unwrap();
                window.trimmed + window.text.chars().count() as u64
            };
            rig.publish(&format!("{before}{after}"));
            let expected = base + before.chars().count() as u64;
            let gate = rig.rx.actor_dispatch_gate();
            let human = gate.state.lock().unwrap();
            for quiet in [&human.line_quiet, &human.pending_quiet] {
                assert_eq!(quiet.as_ref().unwrap().candidate.as_ref().unwrap().prompt_start,
                    expected, "before={before:?} after={after:?}");
            }
        }
    }

    /// V053-c9c2508-1：每個重畫範圍獨立判定；片段不能拼成 prompt，真正的新 prompt 才換身分。
    #[test]
    fn i415_e1_prompt_segment_uses_independent_redraw_ranges() {
        let prompt = sw_proto::pyre::compile("(?m)^root@t:.*# ", sw_proto::pyre::PyFlags(0)).unwrap();
        for home in ["\r", "\x1b[G", "\x1b[1G"] {
            for prefix in ["", "root@t:/# q", "雜訊"] {
                let rig = Rig::new(4096);
                let base = rig.rx.inner.lock().unwrap().text.chars().count() as u64 + 2;
                rig.publish(&format!("\r\n{prefix}{home}\x1b[2Kroot@{home}\x1b[2Kt:/# \r\n"));
                {
                    let window = rig.rx.inner.lock().unwrap();
                    let found = super::prompt_segment(&window, base, &prompt);
                    assert_eq!(found.map(|(start, _)| start),
                        (prefix == "root@t:/# q").then_some(base), "home={home:?} prefix={prefix:?}");
                    if let Some((_, text)) = found {
                        assert!(!text.contains("t:/# \r\n"), "採用範圍不能包含後來的重畫");
                        assert!(!text.contains("\x1b[2Kroot@"), "字面不能跨下一次重畫");
                    }
                }
                let new_base = rig.rx.inner.lock().unwrap().text.chars().count() as u64;
                rig.publish(&format!("{home}\x1b[2Kroot@t:/new# {home}\x1b[2Klog\r\n"));
                let window = rig.rx.inner.lock().unwrap();
                assert_eq!(super::prompt_segment(&window, new_base, &prompt).map(|(start, _)| start),
                    Some(new_base + home.chars().count() as u64), "真的印出新 prompt 後，log 重畫不換身分");
            }
        }
    }

    /// E4：批次中途兩種仲裁皆結清，後綴直接走一次附加／修剪的閒置路徑。
    #[test]
    #[cfg(feature = "test-fakes")]
    fn i415_e4_mid_batch_idle_appends_remainder_once() {
        let rig = Rig::new(4096);
        rig.rx.set_line_quiet_override_for_test(Some(0));
        rig.human(b"sh job.sh\r");
        let gate = rig.rx.actor_dispatch_gate();
        let prompt = gate.prompt_regex();
        let mut human = gate.state.lock().unwrap();
        let mut window = rig.rx.inner.lock().unwrap();
        let before = window.text.clone();
        let batch = "\r\nroot@t:/# \r\nlog1\nlog2\nend";
        assert_eq!(super::append_human_gate_segments_locked(
            &mut human, &mut window, batch, prompt.as_deref(), rig.epoch, 10 * MS, 12 * MS,
        ), 2, "結清後不再逐段仲裁後綴");
        assert_eq!(human.human_lines, 0);
        assert!(!human.pending_human);
        assert_eq!(window.text, format!("{before}{batch}"));
    }

    /// D2：暫不可採用、只能 C 與 Q／C 三種資格切換，仍交出原 prompt 的半行資料。
    #[test]
    #[cfg(feature = "test-fakes")]
    fn i415_d2_unavailable_keeps_prompt_identity() {
        let rig = Rig::new(4096);
        rig.rx.set_line_quiet_override_for_test(Some(40 * MS));
        rig.human(b"less f\r");
        rig.human(b"q");
        rig.publish("\r\nroot@t:/# ");
        let first = rig.clock.mono_ns();
        rig.advance(MS);
        rig.publish("ec");
        {
            let gate = rig.rx.actor_dispatch_gate();
            let human = gate.state.lock().unwrap();
            let candidate = human.line_quiet.as_ref().unwrap().candidate.as_ref().unwrap();
            assert_eq!(candidate.adoption, super::PromptAdoption::Unavailable);
            assert_eq!(candidate.settled.as_ref().unwrap().published_at, first);
        }
        rig.advance(MS);
        rig.publish("\r\nlog:");
        let gate = rig.rx.actor_dispatch_gate();
        let human = gate.state.lock().unwrap();
        let candidate = human.line_quiet.as_ref().unwrap().candidate.as_ref().unwrap();
        assert_eq!(candidate.adoption, super::PromptAdoption::CapOnly);
        assert_eq!(candidate.settled.as_ref().unwrap().published_at, first);
    }

    #[test]
    fn i264_pending_write_ctrl_c_prompt_before_completion() {
        let rig = Rig::new(4096);
        rig.human(b"e");
        rig.publish("e");
        rig.human_pending(b"\x03", |rig| rig.publish("^C\r\nroot@t:/# "));
        assert!(!rig.half_line(), "寫入完成回報時 prompt 已在邊界之後，半行應立即結束");
    }

    #[test]
    fn i264_pending_write_quit_key_prompt_before_completion() {
        let rig = Rig::new(4096);
        rig.human(b"less f\r");
        rig.publish("less f\r\nline1\r\n(END)");
        rig.human_pending(b"q", |rig| {
            rig.publish("\r\nroot@t:/# ");
            rig.advance(50 * MS);
        });
        assert_eq!(rig.lines(), 0);
        rig.advance(HALF_LINE_SETTLE_NS - 50 * MS - 1);
        assert!(rig.half_line(), "prompt 發布後未滿 200 ms");
        rig.advance(1);
        assert!(!rig.half_line(), "prompt 發布後滿 200 ms");
    }

    /// 同一次 TX 先以 Enter 啟動程式再送 `q`：`q` 是給程式的輸入，即使整段都在寫入完成之前發生。
    #[test]
    fn i264_pending_write_line_and_quit_key_together() {
        let rig = Rig::new(4096);
        rig.human_pending(b"less f\rq", |rig| {
            rig.publish("less f\r\nline1\r\n(END)");
            rig.advance(MS);
            rig.publish("\r\nroot@t:/# ");
        });
        assert_eq!(rig.lines(), 0, "human 行應以 prompt 結案");
        rig.advance(HALF_LINE_SETTLE_NS - 1);
        assert!(rig.half_line(), "prompt 發布後未滿 200 ms");
        rig.advance(1);
        assert!(!rig.half_line(), "prompt 發布後滿 200 ms");
    }

    /// 沒有命令等待時判定延到下一次需要閘門狀態；期滿之後才到的 log 換行不得蓋掉期滿當下還顯示的半行。
    #[test]
    fn i264_settle_uses_rx_as_of_due_time() {
        let rig = Rig::new(4096);
        rig.human(b"sleep 5\r");
        rig.publish("sleep 5\r\n");
        rig.human(b"ec");
        rig.publish("\r\nroot@t:/# ");
        rig.advance(2 * MS);
        rig.publish("ec");
        rig.advance(HALF_LINE_SETTLE_NS + 30_000 * MS);
        rig.publish("\r\nKDBG:tick:0\r\n");
        assert!(rig.half_line(), "期滿當下 prompt 之後仍有 `ec`");
    }

    /// 同上，但寫入完成的回報晚於期滿，期間也有新的 log。
    #[test]
    fn i264_late_report_uses_rx_as_of_due_time() {
        let rig = Rig::new(4096);
        rig.human(b"sleep 5\r");
        rig.publish("sleep 5\r\n");
        rig.human_pending(b"ec", |rig| {
            rig.publish("\r\nroot@t:/# ");
            rig.advance(2 * MS);
            rig.publish("ec");
            rig.advance(HALF_LINE_SETTLE_NS);
            rig.publish("\r\nKDBG:tick:0\r\n");
        });
        assert!(rig.half_line(), "期滿當下 prompt 之後仍有 `ec`");
    }

    /// 重新連線後每個世代各有自己的 RX 視窗；接管新世代時半行歸零，舊 writer 晚到的回報不得再把它打開（規則 E）。
    #[test]
    fn i264_late_report_after_reconnect_uses_new_window() {
        let rig = Rig::new(4096);
        let next = RxShared::new_with_actor_dispatch_gate(4096, 0, rig.rx.actor_dispatch_gate());
        rig.human_pending(b"\x03", |rig| {
            next.activate_epoch(2);
            rig.advance(MS);
            next.append(PROMPT.as_bytes(), rig.clock.mono_ns(), 2, 1);
        });
        let snapshot = next.human_line_snapshot(rig.clock.mono_ns());
        assert!(!snapshot.half_line, "半行應以新世代的 prompt 結束");
    }

    /// 只有前半確認、其餘結果不明的 Enter：human 行到回報時才開，邊界之後已有 prompt 就要立即結案。
    #[test]
    fn i264_unknown_enter_prompt_before_report() {
        let rig = Rig::new(4096);
        let keys = b"ls\r";
        let line = HumanLineTx { op_id: 1, client_id: Some("c"), opens_lines: true };
        let human = Some((&keys[..], true, 0));
        let mut submit = || SubmitStep::Accepted(2);
        rig.rx
            .observe_tx_submit(None, false, 1, human, Some(line), &*rig.clock, &mut submit);
        rig.publish("ls\r\nfile1\r\nroot@t:/# ");
        rig.rx.finish_human_raw_tx(1, keys, 2, true, Some(line));
        assert_eq!(rig.lines(), 0, "human 行應以邊界之後的 prompt 結案");
        assert!(rig.half_line(), "寫入結果不明時半行保守維持在途");
    }

    /// UART 已接受 `q`、submit 還沒返回時 prompt 先到：human 行已結案，`q` 的半行要到 submit 返回才登記，這段期間閘門也
    /// 不得打開。
    #[test]
    fn i264_gate_stays_closed_until_submit_returns() {
        let rig = Rig::new(4096);
        rig.human(b"less f\r");
        rig.publish("less f\r\nline1\r\n(END)");
        let line = HumanLineTx { op_id: 99, client_id: Some("c"), opens_lines: true };
        let mut submit = || {
            rig.publish("\r\nroot@t:/# ");
            let snapshot = rig.rx.human_line_snapshot(rig.clock.mono_ns());
            assert_eq!(snapshot.lines, 0);
            assert!(snapshot.half_line, "submit 尚未返回，閘門應維持關閉");
            assert_eq!(snapshot.client_id.as_deref(), Some("c"));
            assert_eq!(snapshot.settle_due, Some(rig.clock.mono_ns() + HALF_LINE_SETTLE_NS));
            SubmitStep::Accepted(1)
        };
        let human = Some((&b"q"[..], true, 0));
        rig.rx
            .observe_tx_submit(None, false, 1, human, Some(line), &*rig.clock, &mut submit);
        rig.rx.finish_human_raw_tx(1, b"q", 1, false, Some(line));
        assert!(rig.half_line(), "prompt 發布後未滿 200 ms");
        rig.advance(HALF_LINE_SETTLE_NS);
        assert!(!rig.half_line(), "prompt 發布後滿 200 ms");
    }

    /// 同上，但 `q` 最後沒有送出：回報之後閘門照 human 行結案打開，不得卡住。
    #[test]
    fn i264_gate_opens_after_unsent_key() {
        let rig = Rig::new(4096);
        rig.human(b"less f\r");
        rig.publish("less f\r\nline1\r\n(END)");
        let line = HumanLineTx { op_id: 99, client_id: Some("c"), opens_lines: true };
        let mut submit = || {
            rig.publish("\r\nroot@t:/# ");
            SubmitStep::WouldBlock
        };
        let human = Some((&b"q"[..], true, 0));
        rig.rx
            .observe_tx_submit(None, false, 1, human, Some(line), &*rig.clock, &mut submit);
        rig.rx.finish_human_raw_tx(1, b"q", 0, false, Some(line));
        assert!(!rig.half_line(), "沒有位元組送出，不留半行");
    }

    /// BC-22 依狀態事件紀錄回看期限當下的 human 狀態：TX 登記之後才由 RX 結束的半行，寫入完成的回報不得改寫登記當下的
    /// 紀錄。
    #[test]
    fn i264_late_report_keeps_registered_half_line_in_history() {
        let rig = Rig::new(4096);
        rig.human(b"e");
        let gate = rig.rx.actor_dispatch_gate();
        {
            // 命令的完成判定正在擷取，而 human 寫入仍在進行（回報之前不結清 pending_human）。
            let mut state = gate.state.lock().unwrap();
            state.completion_capture_op_id = Some(1);
            state.human_in_flight = 1;
        }
        rig.human_with(b"\x03", SubmitStep::Accepted(1), |rig| rig.publish("^C\r\nroot@t:/# "));
        assert!(!rig.half_line(), "prompt 已在 Ctrl-C 邊界之後，半行應結束");
        let state = gate.state.lock().unwrap();
        let event = state.human_state_events.back().expect("應有 TX 登記事件");
        assert!(event.state.raw_line_open, "登記當下半行仍在途");
    }

    /// 程式執行中按的鍵在 `prompt` 發布後，依序發布 `after`；滿 200 ms 時半行是否仍在途。
    fn kept_after(max_chars: usize, prompt: &str, after: &[&str]) -> bool {
        let rig = Rig::new(max_chars);
        rig.human(b"sleep 5\r");
        rig.human(b"ec");
        rig.publish(prompt);
        assert_eq!(rig.lines(), 0, "human 行應以 {prompt:?} 結案");
        for text in after {
            rig.advance(MS);
            rig.publish(text);
        }
        rig.advance(HALF_LINE_SETTLE_NS - after.len() as u64 * MS - 1);
        assert!(rig.half_line(), "滿 200 ms 之前一律在途");
        rig.advance(1);
        rig.half_line()
    }

    #[test]
    fn i264_settle_reads_last_line_as_displayed() {
        const COLOR: &str = "\r\n\x1b[1;32mroot@t\x1b[0m:\x1b[34m/\x1b[0m# ";
        const TITLE: &str = "\r\n\x1b]0;root@t: /\x07root@t:/# ";
        let plain = "\r\nroot@t:/# ";
        // （說明, prompt 批, 之後各批, 半行是否仍顯示在板子上）
        let echoed = "ecroot@t:/# ";
        // prompt 之前先查詢終端機大小：儲存游標、移到右下角、查位置、還原。
        let sized = "\r\n\x1b7\x1b[r\x1b[999;999H\x1b[6n\x1b8root@t:/# ";
        let rows: [(&str, &str, &[&str], bool); 64] = [
            ("只有空白", plain, &["  "], false),
            ("未完成的控制序列", plain, &["\x1b["], false),
            ("色碼 prompt：沒有其他內容", COLOR, &["\x1b[0m"], false),
            ("色碼 prompt：重新顯示", COLOR, &["ec"], true),
            ("色碼 prompt：雜訊後再次出現並重顯", COLOR, &["\r\nK:0\r\n", "\x1b[1;32mroot@t\x1b[0m:/# ec"], true),
            ("視窗標題 prompt：沒有其他內容", TITLE, &[], false),
            ("視窗標題 prompt：重新顯示", TITLE, &["ec"], true),
            ("CR 重畫：prompt 加文字", plain, &["\rroot@t:/# ec\x1b[J"], true),
            ("CR 重畫：只有 prompt", plain, &["\rroot@t:/# \x1b[J"], false),
            ("重顯後 CR 重畫並清到行尾", plain, &["ec", "\rroot@t:/# \x1b[K"], false),
            ("重顯後 CR 重畫但沒有清除", plain, &["ec", "\rroot@t:/# "], true),
            ("重顯後游標回到行首", plain, &["ec", "\r"], true),
            ("重顯後以退格刪光", plain, &["e", "\x08 \x08"], false),
            ("重顯後游標左移", plain, &["e", "\x08"], true),
            ("重顯後以 CSI D 左移再清到行尾", plain, &["ec", "\x1b[2D\x1b[K"], false),
            ("寬字元：重新顯示", plain, &["中文"], true),
            ("寬字元：刪掉最後一個字", plain, &["中文", "\x08\x08  \x08\x08"], true),
            ("寬字元：全部刪光", plain, &["中", "\x08\x08  \x08\x08"], false),
            ("雜訊行中間出現 prompt 字面", plain, &["\r\nK root@t:/# ec"], false),
            ("雜訊後 prompt 單獨再次出現", plain, &["\r\nK:0\r\n", "root@t:/# "], false),
            ("雜訊後 prompt 加文字再次出現", plain, &["\r\nK:0\r\n", "root@t:/# ec"], true),
            ("雜訊後以 CR 重畫 prompt 加文字", plain, &["\r\nK:0\r\n", "\rroot@t:/# ec"], true),
            ("prompt 前黏著 tty 回顯：重新顯示", echoed, &["ec"], true),
            ("prompt 前黏著 tty 回顯：沒有重顯", echoed, &[], false),
            ("prompt 前黏著 tty 回顯：雜訊後 prompt 加文字再次出現", echoed, &["\r\nK:0\r\n", "root@t:/# ec"], true),
            ("prompt 前黏著 tty 回顯：雜訊後 prompt 單獨再次出現", echoed, &["\r\nK:0\r\n", "root@t:/# "], false),
            ("prompt 前黏著 tty 回顯：雜訊行以 prompt 符號開頭", echoed, &["\r\n# tick"], false),
            ("prompt 前黏著 tty 回顯：CR 重畫 prompt 加文字", echoed, &["\rroot@t:/# ec\x1b[J"], true),
            ("prompt 前黏著 tty 回顯：CR 重畫只有 prompt", echoed, &["\rroot@t:/# \x1b[J"], false),
            ("整行被清空", plain, &["\r\x1b[K"], false),
            // V052-49c3201-1：清除字元（ECH）原位變空白，游標與後面的字都不動。
            ("ECH：左移後全部清除", plain, &["ec\x1b[2D\x1b[2X"], false),
            ("ECH：只清掉一個字", plain, &["ec\x1b[2D\x1b[X"], true),
            ("ECH：清除長度超過行尾", plain, &["ec\x1b[2D\x1b[999X"], false),
            ("ECH：清除後原位再寫字", plain, &["ec\x1b[2D\x1b[2Xl"], true),
            ("ECH：序列分兩批到達", plain, &["ec\x1b[2D\x1b[", "2X"], false),
            ("ECH：寬字元全部清除", plain, &["中文\x1b[4D\x1b[4X"], false),
            ("ECH：切到寬字元的一半", plain, &["中\x1b[2D\x1b[X"], false),
            ("ECH：private 前綴是別的功能", plain, &["ec\x1b[2D\x1b[?2X"], true),
            // V052-49c3201-1：儲存與還原游標。
            ("ESC 7/8：還原後清到行尾", plain, &["\x1b7ec\x1b8\x1b[K"], false),
            ("ESC 7/8：還原後沒有清除", plain, &["\x1b7ec\x1b8"], true),
            ("ESC 7/8：還原後以空白覆寫", plain, &["\x1b7ec\x1b8  "], false),
            ("ESC 7/8：同一個位置還原兩次", plain, &["\x1b7ec\x1b8l\x1b8\x1b[K"], false),
            ("ESC 8：這一行沒有儲存過", plain, &["ec\x1b8\x1b[K"], true),
            ("CSI s/u：還原後清到行尾", plain, &["\x1b[sec\x1b[u\x1b[K"], false),
            ("CSI ? u：鍵盤協定查詢不是還原", plain, &["\x1b[sec\x1b[?u\x1b[K"], true),
            ("查詢終端機大小後沒有重顯", plain, &["\x1b7\x1b[r\x1b[999;999H\x1b[6n\x1b8"], false),
            ("prompt 前查詢終端機大小：雜訊後 prompt 加文字再次出現", sized, &["\r\nK:0\r\n", "root@t:/# ec"], true),
            // 同類：其他會改變單行文字或游標欄位的控制。
            ("ICH：把重顯的文字往右推", plain, &["ec\x1b[2D\x1b[2@  "], true),
            ("ICH：在重顯的文字前插入 prompt", plain, &["\r\nK:0\r\n", "ec", "\r\x1b[10@root@t:/# "], true),
            ("插入模式：在重顯的文字前插入 prompt", plain, &["\r\nK:0\r\n", "ec", "\r\x1b[4hroot@t:/# \x1b[4l"], true),
            ("插入模式：關閉後恢復覆寫", plain, &["ec\x1b[2D\x1b[4h\x1b[4l  "], false),
            ("REP：重複的字全部清除", plain, &["e\x1b[3b\x1b[4D\x1b[K"], false),
            ("HPA：定位後清到行尾", plain, &["ec\x1b[11`\x1b[K"], false),
            ("HPR：右移後以空白覆寫", plain, &["ec\r\x1b[10a  "], false),
            ("CHT：跳到下一個定位點顯示後清除", plain, &["\x1b[Iec\x1b[17G\x1b[K"], false),
            ("CBT：退回上一個定位點再清除", plain, &["ec\x1b[Z\x1b[2C\x1b[K"], false),
            ("CSI 3J：只清捲動緩衝區", plain, &["ec\x1b[3J"], true),
            ("CSI ? J：與沒有前綴時相同", plain, &["ec\x1b[2D\x1b[?J"], false),
            ("CSI 1K：只清到游標為止", plain, &["ec\x1b[2D\x1b[1K"], true),
            ("CSI K：切到寬字元的一半", plain, &["中\x1b[D\x1b[K"], false),
            ("CSI P：切到寬字元的一半", plain, &["中\x1b[D\x1b[P"], false),
            ("零寬字元：以退格刪光", plain, &["e\u{301}", "\x08 \x08"], false),
            ("零寬字元：重新顯示", plain, &["e\u{301}"], true),
            ("ESC c：整個畫面重設", plain, &["ec\x1bc"], false),
        ];
        let wrong: Vec<&str> = rows
            .into_iter()
            .filter(|(_, prompt, after, kept)| kept_after(4096, prompt, after) != *kept)
            .map(|(name, ..)| name)
            .collect();
        assert!(wrong.is_empty(), "判定與板端畫面不符：{wrong:#?}");
    }

    /// 控制參數來自板端，而判定持有 RX window 鎖：反覆的大參數不得讓一行無限增長。
    #[test]
    fn i264_displayed_line_bounds_repeated_large_counts() {
        for (name, control) in [
            ("ICH", "\x1b[99999@"),
            ("REP", "\x1b[99999b"),
            ("CHT", "\x1b[99999I"),
            ("HPR", "\x1b[99999a"),
            ("ECH", "\x1b[99999X"),
            ("參數溢位", "\x1b[99999999999999999999999@"),
        ] {
            let shown = super::displayed_line(&format!("{PROMPT}ec\r{}x", control.repeat(50)));
            let columns = shown.chars().count();
            assert!(columns <= super::DISPLAY_COLUMNS_MAX + 1, "{name}：{columns} 欄");
        }
    }

    /// 候選被 RX 視窗裁掉之後，只看最後一個未換行的行。
    #[test]
    fn i264_settle_after_candidate_trimmed_from_window() {
        let flood = "\r\n".to_string() + &"KDBG:tick\r\n".repeat(12);
        assert!(kept_after(64, "\r\nroot@t:/# ", &[&flood, "root@t:/# ec"]));
        assert!(!kept_after(64, "\r\nroot@t:/# ", &[&flood, "root@t:/# "]));
        assert!(!kept_after(64, "\r\nroot@t:/# ", &[&flood]));
        assert!(!kept_after(64, "\r\nroot@t:/# ", &[&flood, "KDBG:ti"]));
    }

    // -----------------------------------------------------------------------
    // 規則 E：跨連線世代的寫入回報不得改動目前世代的閘門狀態（情況表 E1～E6）
    // -----------------------------------------------------------------------

    /// 舊 human TX 的寫入結果怎麼回報。
    #[derive(Clone, Copy, Debug)]
    enum HumanReport {
        /// submit 回 `Pending`，最後結果不明。
        Unknown,
        /// submit 回 `Pending`，最後確認全部位元組（Windows 重疊寫入）。
        PendingThenConfirmed,
        /// submit 當下即接受全部位元組，回報只是確認。
        AcceptedThenConfirmed,
    }

    const HUMAN_REPORTS: [HumanReport; 3] = [
        HumanReport::Unknown,
        HumanReport::PendingThenConfirmed,
        HumanReport::AcceptedThenConfirmed,
    ];

    /// 舊回報到達時新連線上的 human 狀態。
    #[derive(Clone, Copy, Debug)]
    enum NewInput {
        /// 還沒有輸入。
        Idle,
        /// 打了半行。
        HalfLine,
        /// 執行 `less` 並按了 `q`，兩者都還沒結案。
        ProgramKey,
        /// 半行的寫入還沒回報。
        InFlight,
    }

    const NEW_INPUTS: [NewInput; 4] = [
        NewInput::Idle,
        NewInput::HalfLine,
        NewInput::ProgramKey,
        NewInput::InFlight,
    ];

    impl NewInput {
        fn apply(self, rig: &Rig) {
            match self {
                NewInput::Idle => {}
                NewInput::HalfLine => rig.human(b"x"),
                NewInput::ProgramKey => {
                    rig.human(b"less f\r");
                    rig.publish("less f\r\nline1\r\n(END)");
                    rig.human(b"q");
                }
                NewInput::InFlight => {
                    rig.submit_human(b"x", SubmitStep::Accepted(1));
                }
            }
        }
    }

    /// E1：human raw 的回報 × {結果不明、已確認} × {無終止符、有終止符、Ctrl-C}，重連一次或兩次之後才到：在途 human
    /// 行、半行與輔助欄位、最後一次 human TX 都不變。
    #[test]
    fn i264_stale_epoch_human_report_changes_nothing() {
        let mut changed = Vec::new();
        for reconnects in [1, 2] {
            for input in NEW_INPUTS {
                for report in HUMAN_REPORTS {
                    for keys in [&b"e"[..], b"ls\r", b"\x03"] {
                        let old = Rig::new(4096);
                        let step = match report {
                            HumanReport::AcceptedThenConfirmed => SubmitStep::Accepted(keys.len()),
                            _ => SubmitStep::Pending,
                        };
                        let op = old.submit_human(keys, step);
                        let mut new = old.reconnect();
                        for _ in 1..reconnects {
                            new = new.reconnect();
                        }
                        input.apply(&new);
                        let before = new.gate_facts();
                        match report {
                            HumanReport::Unknown => old.report_human(op, keys, 0, true),
                            _ => old.report_human(op, keys, keys.len(), false),
                        }
                        let after = new.gate_facts();
                        if after != before {
                            let keys = String::from_utf8_lossy(keys);
                            changed.push(format!(
                                "重連 {reconnects} 次／{input:?}／{report:?}／{keys:?}\n  前 {before}\n  後 {after}"
                            ));
                        }
                    }
                }
            }
        }
        assert!(changed.is_empty(), "{} 格被舊回報改動：\n{}", changed.len(), changed.join("\n"));
    }

    fn fence_permit(op: u64, epoch: u64) -> TxPermit {
        TxPermit {
            op_id: OpId(op),
            epoch,
            owner_gen: 0,
            fsm_gen: 0,
            class: TxClass::HumanRaw,
            source: "human:c".into(),
            cmd_id: None,
            log: false,
            secret_tx: None,
            input_epoch: Some(0),
            replay_hold: None,
            probe_id: None,
        }
    }

    /// E2：`observe_tx_submit` 的 Pending 與接受分支不會遇到世代改變，因此不另外判斷世代。整個 `observe_tx_submit` 都在
    /// Fence 鎖內執行（[`FenceSubmitGate`]），而換世代必須先以同一把鎖改掉 `active_epoch`（停止與接手新 bridge 都是），
    /// 之後才呼叫 `activate_epoch`：
    /// - 送出期間取不到 Fence 鎖，世代換不了；
    /// - 世代換過之後，舊 op 的後續分段被 Fence 拒絕，進不了 `observe_tx_submit`。
    ///
    /// 舊 op 只剩寫入結果會跨世代回報，同樣什麼都不改。
    #[test]
    fn i264_stale_epoch_pending_submit_changes_nothing() {
        for (name, step) in [
            ("Pending", SubmitStep::Pending),
            ("接受前半", SubmitStep::Accepted(1)),
        ] {
            let old = Rig::new(4096);
            let fence = Fence::new();
            fence.with(|state| {
                state.active_epoch = Some(old.epoch);
                state.frozen = false;
            });
            let permit = fence_permit(7, old.epoch);
            let gate = FenceSubmitGate { fence: &fence, permit: &permit, last_reject: Cell::new(None) };
            let keys = &b"e\r"[..];
            // 與 `tx_writer` 的 `ObservedTxSubmitGate` 相同：觀察整段都在 Fence 准許的提交之內。
            let segment = |offset: usize, step: &SubmitStep| {
                gate.submit(&mut || {
                    let mut os_submit = || {
                        assert!(fence.try_with(|_| ()).is_none(), "{name}：送出期間不得換世代");
                        step.clone()
                    };
                    let (step, _) = old.rx.observe_tx_submit(
                        None,
                        false,
                        old.epoch,
                        Some((keys, true, offset)),
                        Some(human_line(7)),
                        &*old.clock,
                        &mut os_submit,
                    );
                    assert!(fence.try_with(|_| ()).is_none(), "{name}：登記期間不得換世代");
                    step
                })
            };
            assert!(segment(0, &step).is_ok(), "{name}：同世代的提交應被准許");

            fence.with(|state| state.active_epoch = None);
            fence.with(|state| state.active_epoch = Some(old.epoch + 1));
            let new = old.reconnect();
            new.human(b"x");
            let before = new.gate_facts();
            assert!(segment(1, &step).is_err(), "{name}：舊世代的後續分段應被拒絕");
            assert_eq!(gate.last_reject.get(), Some(FenceReject::StaleEpoch), "{name}");
            assert_eq!(new.gate_facts(), before, "{name}：被拒絕的分段不得改動閘門狀態");
            old.report_human(7, keys, 1, true);
            assert_eq!(new.gate_facts(), before, "{name}：寫入結果不得改動閘門狀態");
        }
    }

    /// interactive_send 的四種清行按鍵。
    const LEASE_KEYS: [&[u8]; 4] = [b"\r", b"\n", b"\x15", b"\x03"];

    /// E3：新世代已有半行，舊 interactive_send 的 CR、LF、Ctrl-U、Ctrl-C 回報不影響它。
    ///
    /// 新半行另以「寫入結果不明」開啟：這種半行不增加 `raw_human_tx_seq`，只有世代能分辨舊回報。
    #[test]
    fn i264_stale_epoch_lease_report_does_not_clear_new_half_line() {
        let mut changed = Vec::new();
        for (when, captured_late) in [("重連前取得送出脈絡", false), ("重連後才取得送出脈絡", true)] {
            for (how, unknown) in [("已確認的半行", false), ("結果不明的半行", true)] {
                for keys in LEASE_KEYS {
                    let old = Rig::new(4096);
                    old.human(b"e");
                    let mut submit = old.rx.lease_tx_submit(old.epoch);
                    assert!(submit.is_some(), "舊世代有半行在途");
                    let new = old.reconnect();
                    if unknown {
                        let op = new.submit_human(b"x", SubmitStep::Pending);
                        new.report_human(op, b"x", 0, true);
                    } else {
                        new.human(b"x");
                    }
                    assert!(new.half_line(), "新世代有半行在途");
                    if captured_late {
                        submit = old.rx.lease_tx_submit(old.epoch);
                    }
                    let before = new.gate_facts();
                    old.report_lease(keys, submit);
                    let after = new.gate_facts();
                    if after != before {
                        changed.push(format!(
                            "{when}／{how}／{keys:02x?}\n  前 {before}\n  後 {after}"
                        ));
                    }
                }
            }
        }
        assert!(changed.is_empty(), "{} 格被舊回報改動：\n{}", changed.len(), changed.join("\n"));
    }

    /// E4：新世代已有半行，舊 agent 命令的換行回報不影響它。
    #[test]
    fn i264_stale_epoch_command_report_does_not_clear_new_half_line() {
        for payload in [&b"printf X\n"[..], b"printf X\r", b"\n"] {
            let old = Rig::new(4096);
            let new = old.reconnect();
            new.human(b"x");
            let before = new.gate_facts();
            old.report_command(payload, payload.len());
            assert_eq!(new.gate_facts(), before, "{payload:02x?}：舊命令的換行不得清掉新半行");
            assert!(new.half_line(), "{payload:02x?}：半行仍在途");
        }
    }

    /// E5（守門）：世代相同時各種回報的結果與加入規則 E 之前相同。除了一般情況，也涵蓋測試台會用到的兩種：RX 尚未被
    /// 任何世代接管，以及 writer 比接管的世代新（`human_boundary_after_submit` 以保守邊界處理）。
    #[test]
    fn i264_same_epoch_reports_unchanged() {
        #[derive(Clone, Copy, Debug)]
        enum Path {
            Human(HumanReport),
            Lease,
            Command(usize),
        }
        use HumanReport::{AcceptedThenConfirmed, PendingThenConfirmed, Unknown};
        // （回報路徑, 位元組, 之後的在途 human 行數, 半行是否在途, 是否等 Ctrl-C 之後的 prompt）
        let rows: [(Path, &[u8], usize, bool, bool); 15] = [
            (Path::Human(Unknown), b"e", 0, true, false),
            (Path::Human(Unknown), b"ls\r", 1, true, false),
            (Path::Human(Unknown), b"\x03", 0, true, false),
            (Path::Human(PendingThenConfirmed), b"e", 0, true, false),
            (Path::Human(PendingThenConfirmed), b"ls\r", 1, false, false),
            (Path::Human(PendingThenConfirmed), b"\x03", 0, true, true),
            (Path::Human(AcceptedThenConfirmed), b"e", 0, true, false),
            (Path::Human(AcceptedThenConfirmed), b"ls\r", 1, false, false),
            (Path::Human(AcceptedThenConfirmed), b"\x03", 0, true, true),
            (Path::Lease, b"\r", 0, false, false),
            (Path::Lease, b"\n", 0, false, false),
            (Path::Lease, b"\x15", 0, false, false),
            (Path::Lease, b"\x03", 0, true, true),
            (Path::Command(9), b"printf X\n", 0, false, false),
            (Path::Command(8), b"printf X\n", 0, true, false),
        ];
        for setup in ["同世代", "尚未接管", "writer 較新"] {
            for (path, bytes, lines, half_line, ctrl_c) in rows {
                let mut rig = Rig::new(4096);
                match setup {
                    "尚未接管" => rig.rx.actor_dispatch_gate().state.lock().unwrap().active_rx_epoch = None,
                    "writer 較新" => rig.epoch = 2,
                    _ => {}
                }
                match path {
                    Path::Human(report) => {
                        let step = match report {
                            AcceptedThenConfirmed => SubmitStep::Accepted(bytes.len()),
                            _ => SubmitStep::Pending,
                        };
                        let op = rig.submit_human(bytes, step);
                        let unknown = matches!(report, Unknown);
                        rig.report_human(op, bytes, if unknown { 0 } else { bytes.len() }, unknown);
                    }
                    Path::Lease => {
                        rig.human(b"e");
                        let submit = rig.rx.lease_tx_submit(rig.epoch);
                        rig.report_lease(bytes, submit);
                    }
                    Path::Command(confirmed) => {
                        rig.human(b"e");
                        rig.report_command(bytes, confirmed);
                    }
                }
                let what = format!("{setup}／{path:?}／{:?}", String::from_utf8_lossy(bytes));
                assert_eq!(rig.lines(), lines, "{what}：在途 human 行數");
                assert_eq!(rig.half_line(), half_line, "{what}：半行");
                let gate = rig.rx.actor_dispatch_gate();
                let waits_prompt = gate.state.lock().unwrap().half_line.ctrl_c.is_some();
                assert_eq!(waits_prompt, ctrl_c, "{what}：Ctrl-C 邊界");
            }
        }
    }

    /// E6：BC-22 的事件紀錄保留舊 TX 登記當下的狀態；晚到的舊回報不把它改寫成新世代的現況，也不改寫新世代自己的事件。
    #[test]
    fn i264_stale_epoch_report_keeps_completion_history() {
        let mut changed = Vec::new();
        for input in NEW_INPUTS {
            for report in HUMAN_REPORTS {
                for keys in [&b"e"[..], b"ls\r"] {
                    let old = Rig::new(4096);
                    // 命令的完成判定正在擷取。
                    old.rx.actor_dispatch_gate().state.lock().unwrap().completion_capture_op_id = Some(1);
                    let step = match report {
                        HumanReport::AcceptedThenConfirmed => SubmitStep::Accepted(keys.len()),
                        _ => SubmitStep::Pending,
                    };
                    let op = old.submit_human(keys, step);
                    let registered = old.history();
                    assert_eq!(registered.len(), 1, "應有舊 TX 的登記事件");
                    assert_eq!(registered[0].2.epoch, Some(1), "登記當下是舊世代");
                    let new = old.reconnect();
                    input.apply(&new);
                    let before = new.history();
                    assert_eq!(before[0], registered[0], "換世代不改寫登記事件");
                    let unknown = matches!(report, HumanReport::Unknown);
                    old.report_human(op, keys, if unknown { 0 } else { keys.len() }, unknown);
                    if new.history() != before {
                        let keys = String::from_utf8_lossy(keys);
                        let after = new.history();
                        changed.push(format!(
                            "{input:?}／{report:?}／{keys:?}\n  前 {before:?}\n  後 {after:?}"
                        ));
                    }
                }
            }
        }
        assert!(changed.is_empty(), "{} 格被舊回報改寫：\n{}", changed.len(), changed.join("\n"));
    }
}

#[cfg(all(test, feature = "test-fakes"))]
mod cancellable_wait_tests;

#[cfg(all(test, feature = "test-fakes"))]
mod replaced_rx_wait_tests;

#[cfg(all(test, feature = "test-fakes"))]
mod c6_rx_cost {
    use super::*;
    /// X4：守住整窗掃描入口；只還原產品的 chars().count() 那行也必須紅燈。
    #[test]
    fn x4_trim_rejects_full_window_rescan() {
        let source = include_str!("uart_bridge.rs");
        let body = source.split("fn trim_to_limit(&mut self) {").nth(1).unwrap()
            .split("fn push_rx_event").next().unwrap();
        let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(!compact.contains("self.text.chars().count()"), "X4：截斷不得重掃整窗");
    }
    #[test]
    fn x4_trim_tracks_unicode_without_rescanning_window() {
        let rx = RxShared::new(131072, 0);
        for n in 0..100 { rx.append("中🦀abc".as_bytes(), n, 1, n); }
        let w = rx.inner.lock().unwrap();
        assert_eq!(w.text.chars().count(), 500);
        assert_eq!(w.c6_scanned, 0, "X4：不得重掃既有視窗");
    }
    #[test]
    fn x4_unicode_trim_and_clear_match_character_offsets() {
        let rx = RxShared::new(7, 0);
        let mut all = String::new();
        for n in 0..40 {
            all.push_str("中🦀a"); rx.append("中🦀a".as_bytes(), n, 1, n);
            let w = rx.inner.lock().unwrap();
            let count = all.chars().count();
            assert_eq!(w.text, all.chars().skip(count.saturating_sub(7)).collect::<String>());
            assert_eq!(w.trimmed, count.saturating_sub(7) as u64);
        }
        rx.clear(); rx.append(b"ok", 42, 1, 42);
        assert_eq!(rx.snapshot_len(), 122);
    }
    #[test]
    fn x5_registered_waiter_is_not_lost() {
        let pair = Arc::new((Mutex::new(false), RxChanged::new()));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let other = pair.clone();
        let worker = std::thread::spawn(move || {
            let (lock, changed) = &*other;
            let mut state = lock.lock().unwrap(); ready_tx.send(()).unwrap();
            while !*state {
                let (next, timeout) = changed.wait_timeout(state, Duration::from_secs(30)).unwrap();
                assert!(!timeout.timed_out(), "X5：等待者不得漏喚醒"); state = next;
            }
            done_tx.send(()).unwrap();
        });
        ready_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let (lock, changed) = &*pair;
        let mut state = lock.lock().unwrap(); *state = true;
        assert!(changed.notify_all()); drop(state);
        done_rx.recv_timeout(Duration::from_secs(30)).unwrap(); worker.join().unwrap();
    }
    #[test]
    fn x5_without_waiters_does_not_notify_condvar() {
        let rx = RxShared::new(128, 0);
        rx.append(b"before console open", 1, 1, 1);
        assert_eq!(rx.c6_notifies.load(Ordering::Relaxed), 0, "X5：沒有等待者不通知");
    }
}

/// X5：等待登記在呼叫者仍持有視窗鎖時完成，先登記再交給 condvar 原子釋鎖。
struct RxChanged { cv: Condvar, waiters: AtomicU64 }
impl RxChanged {
    fn new() -> Self { Self { cv: Condvar::new(), waiters: AtomicU64::new(0) } }
    fn notify_all(&self) -> bool {
        if self.waiters.load(Ordering::SeqCst) == 0 { return false; }
        self.cv.notify_all(); true
    }
    fn wait_timeout<'a, T>(&self, guard: MutexGuard<'a, T>, timeout: Duration)
        -> std::sync::LockResult<(MutexGuard<'a, T>, std::sync::WaitTimeoutResult)>
    {
        self.waiters.fetch_add(1, Ordering::SeqCst);
        let result = self.cv.wait_timeout(guard, timeout);
        self.waiters.fetch_sub(1, Ordering::SeqCst);
        result
    }
}

#[cfg(feature = "test-fakes")]
impl RxShared {
    /// C6：視窗維護掃描量與實際 condvar 通知數；不含 prompt 比對的必要掃描。
    pub fn c6_cost_counts(&self) -> (usize, u64) {
        (self.inner.lock().unwrap().c6_scanned, self.c6_notifies.load(Ordering::Relaxed))
    }
}

#[cfg(all(test, feature = "test-fakes"))]
mod idle_reader_handoff_tests {
    use super::*;

    struct WakeReader(crossbeam_channel::Sender<()>);
    impl IoWaker for WakeReader {
        fn wake(&self) { let _ = self.0.try_send(()); }
    }

    #[test]
    fn j23_idle_reader_observer_wakes_and_waits_for_publication() {
        let rx = RxShared::new(64, 0);
        let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
        let waker = Arc::new(WakeReader(wake_tx));
        rx.install_reader_drain(1, waker.clone());
        let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
        let reader_rx = rx.clone();
        let reader = std::thread::spawn(move || {
            let in_flight = reader_rx.begin_reader_read();
            entered_tx.send(()).unwrap();
            wake_rx.recv().unwrap();
            // 模擬可讀等待解除後，先發布這筆 RX，才解除在途標記。
            reader_rx.append(b"published", 1, 1, 1);
            drop(in_flight);
        });
        entered_rx.recv().unwrap();
        let idle = rx.wait_for_reader_idle_for_test(Duration::from_millis(200));
        waker.wake();
        reader.join().unwrap();
        assert!(idle, "觀察者必須主動解除永久 read，不能等待下一次週期讀空");
        assert_eq!(rx.text_from(0), "published", "回覆靜止之前必須完成發布");
    }
}
