//! 0.5.3 C9：低速接收的合併發布。
//!
//! reader 照常立即讀取並記下到達時間；沒有人在等這些資料時，相隔很近的小段先留在這裡，最多
//! [`RX_HOLD_WINDOW_NS`] 才一次寫入 WAL、通知 observer、寫入 RX 視窗、送 hub 與 actor。距上次發布已滿一個窗口的
//! 第一段一律立即發布。保留的內容到達當下就排進 WAL 的先後（`wal::staged`），別的寫入者一定排在它之後。情況表見 `docs/serialwrap-spec.md` 的「低速接收合併」。
//!
//! 預設不合併：actor 每次停下來等事件之前才發許可（[`RxShared::permit_rx_hold`]），處理任何非 RX 事件之前先收回許可
//! 並把保留的資料拿走（[`RxShared::settle_held_rx`]）。許可、保留內容與發布都在同一把鎖內，由需要資料的執行緒自己
//! 發布，不必喚醒 reader 再等它回覆，沒有漏喚醒的窗口。
//!
//! 鎖序：`receive_publication` → 本鎖 → WAL／observer／dispatch gate state／RX 視窗／hub 排序鎖。呼叫端不得持有後列
//! 任一把鎖；鎖內送 data lane 只用 `try_send` 或已預留的名額，不等待。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crossbeam_channel::TrySendError;
use sw_pal::traits::{Clock, PalError, PalErrorKind};
use sw_proto::pycompat::{clean_text, decode_utf8_replace_cow};

use crate::Mono;
use crate::human_console::hub::HubTap;
use crate::lane::Slot;
use crate::mailbox::{DataEvent, DataSender, RxSegment};
use crate::quiet_gate::QuietState;
use crate::template_patterns::TemplatePatterns;
use crate::tx_writer::EvidenceGap;
use crate::uart_bridge::{RawPublicationToken, RxObserver, RxShared};
use crate::wal::WalWriter;

/// 合併窗口：自上次發布起算，保留的資料最晚在此之後發布。`poll` 以毫秒進位，實際等待不超過 20 ms。
pub const RX_HOLD_WINDOW_NS: Mono = 16_000_000;
/// 單次讀到超過此長度時不保留（高速或大量輸出沿用逐段發布）。
pub const RX_HOLD_CHUNK_MAX: usize = 256;
/// 保留內容達到此長度即發布。
pub const RX_HOLD_BYTES_MAX: usize = 1024;

/// 115200 時一個窗口內常見的段數；只影響預留容量。
const RX_HOLD_SEGMENTS: usize = 8;

/// 保留的資料發布時要用到的依賴；reader 啟動時裝上、結束時取下。
pub(crate) struct HoldSink {
    pub(crate) com: String,
    pub(crate) epoch: u64,
    pub(crate) wal: Arc<WalWriter>,
    /// 本次連線在 WAL 內保留列的擁有者編號。
    pub(crate) wal_owner: u64,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) hub: Option<HubTap>,
    pub(crate) data: DataSender,
    pub(crate) observers: Vec<Arc<dyn RxObserver>>,
    pub(crate) after_rx_append: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) warning_sink: Arc<dyn Fn(&str) + Send + Sync>,
}

/// actor 發的許可：到 `processed` 為止的 RX 都已處理，而且沒有任何工作在等 RX。
struct Permit {
    epoch: u64,
    processed: u64,
    /// actor 目前的開機判定狀態；reader 據此判斷新資料會不會改變判定，會的話立即發布。
    quiet: QuietState,
    patterns: Arc<TemplatePatterns>,
}

struct Held {
    bytes: Vec<u8>,
    /// 每次讀取各一筆，與逐段發布時的事件一一對應；`wal_seq` 於發布時填入。
    segments: Vec<RxSegment>,
    /// 各段的視窗發布在途登記，順序同 `segments`。
    publications: Vec<Option<RawPublicationToken>>,
    /// 開機判定的尾段，含已保留的各段。許可可能在沒有收回的情況下重發，所以不放在許可內。
    tail: String,
    deadline: Mono,
}

impl Held {
    fn push(&mut self, arrival: &mut Arrival<'_>) {
        self.bytes.extend_from_slice(arrival.raw);
        self.segments.push(RxSegment {
            end: self.bytes.len(),
            rx_seq: arrival.rx_seq,
            received_at: arrival.at,
            wal_seq: 0,
        });
        self.publications.push(arrival.publication.take());
    }

    fn rx_seq(&self) -> u64 {
        self.segments.last().map_or(0, |segment| segment.rx_seq)
    }
}

#[derive(Default)]
struct HoldState {
    sink: Option<Arc<HoldSink>>,
    permit: Option<Permit>,
    held: Option<Held>,
    /// 已發布但 data lane 已滿的事件。送出之前一直留在這裡，由 reader 等到空位後送出，或由 actor 直接接手；與 `held`
    /// 不會同時存在。
    undelivered: Option<DataEvent>,
    /// 最近一次發布的時間（逐段與合併都算）。
    last_publish: Option<Mono>,
    /// 最後一筆合併發布的 RX 序號。
    published_seq: u64,
    /// 最後一筆已送進 data lane 的合併發布：（epoch, 序號）。序號在 session 內跨連線遞增，要連同 epoch 一起比較。
    lane: (u64, u64),
    gaps: Vec<EvidenceGap>,
}

/// [`RxShared`] 內的保留區。
#[derive(Default)]
pub(crate) struct RxHold(Mutex<HoldState>);

/// reader 剛讀到的一段。
pub(crate) struct Arrival<'a> {
    pub(crate) raw: &'a [u8],
    pub(crate) at: Mono,
    pub(crate) rx_seq: u64,
    pub(crate) publication: Option<RawPublicationToken>,
    /// reader 逐段發布、已送進 data lane 的最後序號。
    pub(crate) queued_seq: u64,
}

/// actor 處理非 RX 事件之前取回的內容。
#[derive(Default)]
pub(crate) struct SettledRx {
    /// 保留中的資料，已完成 WAL 與視窗發布，由 actor 直接處理。
    pub(crate) event: Option<DataEvent>,
    /// 已送進 data lane 的合併發布（epoch, 序號）；同一連線時 actor 要先處理到這裡。
    pub(crate) lane: (u64, u64),
}

/// reader 結束時交回的帳。
pub(crate) struct HoldExit {
    pub(crate) lane_seq: u64,
    pub(crate) gaps: Vec<EvidenceGap>,
}

impl RxHold {
    fn lock(&self) -> MutexGuard<'_, HoldState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl HoldState {
    fn permits(&self, arrival: &Arrival<'_>) -> bool {
        let (Some(sink), Some(permit)) = (&self.sink, &self.permit) else {
            return false;
        };
        permit.epoch == sink.epoch
            && permit.processed >= arrival.queued_seq.max(self.published_seq)
            && self.undelivered.is_none()
            && arrival.raw.len() <= RX_HOLD_CHUNK_MAX
            && sink.hub.as_ref().is_none_or(|hub| !hub.status.rx_immediate())
            && !sink.observers.iter().any(|o| o.needs_immediate_rx(&sink.com))
    }

    /// 剛保留的這一段交給 actor 時是否會改變開機靜默判定。與 actor 相同，逐段解碼與清理後接在尾段之後判斷；整份重清會讓
    /// 後一段開頭的退格刪掉前一段的字元。
    fn changes_boot_state(&mut self, raw: &[u8]) -> bool {
        let (Some(permit), Some(held)) = (&self.permit, &mut self.held) else {
            return false;
        };
        let chunk = clean_text(&decode_utf8_replace_cow(raw));
        permit.quiet.would_transition(&mut held.tail, &chunk, &permit.patterns)
    }

    /// 發布保留的內容；回傳要交給 actor 的事件。
    fn publish(&mut self, rx: &RxShared) -> Option<DataEvent> {
        let mut held = self.held.take()?;
        let sink = self.sink.clone()?;
        self.published_seq = held.rx_seq();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let rows = sink.wal.settle_rx(sink.wal_owner);
            for row in &rows {
                if let Some(message) = &row.error {
                    self.gap(row.len, message.clone());
                }
            }
            // 每一段完整落在一列之內；別的寫入者代寫過時會有多列。
            let mut rows = rows.iter();
            let (mut row_end, mut wal_seq) = (0, 0);
            let mut start = 0;
            for (segment, publication) in held.segments.iter_mut().zip(&mut held.publications) {
                let data = &held.bytes[start..segment.end];
                start = segment.end;
                if let Some(row) = (segment.end > row_end).then(|| rows.next()).flatten() {
                    row_end += row.len;
                    wal_seq = row.seq;
                }
                segment.wal_seq = wal_seq;
                for obs in &sink.observers {
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        obs.on_held_rx(&sink.com, data, wal_seq)
                    }));
                }
                rx.append_held(
                    data,
                    segment.received_at,
                    sink.epoch,
                    segment.rx_seq,
                    wal_seq,
                    publication.as_mut(),
                );
            }
            if let Some(hook) = &sink.after_rx_append {
                hook();
            }
            if let Some(hub) = &sink.hub {
                hub.push(&held.bytes, &*sink.warning_sink);
            }
        }));
        self.last_publish = Some(sink.clock.mono_ns());
        match result {
            Ok(()) => Some(DataEvent::UartRxMerged {
                epoch: sink.epoch,
                rx_seq: held.rx_seq(),
                segments: held.segments,
                bytes: held.bytes,
            }),
            Err(_) => {
                crate::uart_bridge::warn_rx_handler_panic(&sink.com, &*sink.warning_sink);
                None
            }
        }
    }

    /// 發布並送進 data lane；lane 已滿時留在 `undelivered`。回傳 reader 是否需要接手。
    fn publish_to_lane(&mut self, rx: &RxShared) -> bool {
        let Some(event) = self.publish(rx) else {
            return false;
        };
        self.undelivered = Some(event);
        match self.send_waiting(None) {
            Ok(()) => false,
            Err(TrySendError::Full(_)) => true,
            Err(TrySendError::Disconnected(len)) => {
                self.gap(len, "RX event 無法交付：接收端已關閉".to_string());
                false
            }
        }
    }

    /// 把 `undelivered` 送進 data lane（`slot` 為已預留的名額），同時記下已送到哪裡；沒有事件時視為成功。`Full` 時事件留在
    /// 原處。錯誤帶回事件的長度。
    fn send_waiting(&mut self, slot: Option<Slot<'_, DataEvent>>) -> Result<(), TrySendError<usize>> {
        let (Some(event), Some(sink)) = (self.undelivered.take(), &self.sink) else {
            return Ok(());
        };
        let len = |event: &DataEvent| match event {
            DataEvent::UartRxMerged { bytes, .. } => bytes.len(),
            _ => 0,
        };
        let sent = match slot {
            Some(slot) => slot.send(event).map_err(TrySendError::Disconnected),
            None => sink.data.try_send(event),
        };
        match sent {
            Ok(()) => {
                self.lane = (sink.epoch, self.published_seq);
                Ok(())
            }
            Err(TrySendError::Full(event)) => {
                let len = len(&event);
                self.undelivered = Some(event);
                Err(TrySendError::Full(len))
            }
            Err(TrySendError::Disconnected(event)) => Err(TrySendError::Disconnected(len(&event))),
        }
    }

    fn gap(&mut self, len: usize, message: String) {
        if self.gaps.len() < crate::tx_writer::TX_LEDGER_UNRESOLVED_GAPS_MAX {
            self.gaps.push(EvidenceGap {
                op_id: None,
                dir: "RX",
                len,
                error: PalError::plain(PalErrorKind::Io, message),
            });
        }
    }
}

impl RxShared {
    /// reader 啟動時裝上發布依賴，前一次連線留下的狀態全部作廢；只有支援短等待的平台會呼叫。
    pub(crate) fn install_rx_hold(self: &Arc<Self>, sink: HoldSink) {
        if let Some(hub) = &sink.hub {
            hub.status.set_held_rx(Arc::downgrade(self));
        }
        *self.hold.lock() = HoldState {
            sink: Some(Arc::new(sink)),
            ..HoldState::default()
        };
    }

    /// reader 結束：取下依賴。呼叫前 reader 已發布並交付保留的內容。
    pub(crate) fn uninstall_rx_hold(&self) -> HoldExit {
        let mut state = self.hold.lock();
        state.sink = None;
        state.permit = None;
        HoldExit {
            lane_seq: state.lane.1,
            gaps: std::mem::take(&mut state.gaps),
        }
    }

    /// 目前的 reader 是否可能保留 RX。
    pub(crate) fn can_hold_rx(&self) -> bool {
        self.hold.lock().sink.is_some()
    }

    /// actor 停下來等事件之前呼叫；`quiet` 為 `None` 表示有工作在等 RX，維持逐段即時處理。
    pub(crate) fn permit_rx_hold(
        &self,
        processed: (u64, u64),
        quiet: Option<(&QuietState, &Arc<TemplatePatterns>)>,
    ) {
        let mut state = self.hold.lock();
        let Some((quiet, patterns)) = quiet else {
            state.permit = None;
            return;
        };
        if let Some(permit) = state.permit.as_mut() {
            permit.epoch = processed.0;
            permit.processed = processed.1;
            permit.quiet.copy_judgement_from(quiet);
            if !Arc::ptr_eq(&permit.patterns, patterns) {
                permit.patterns = patterns.clone();
            }
        } else {
            state.permit = Some(Permit {
                epoch: processed.0,
                processed: processed.1,
                quiet: quiet.clone(),
                patterns: patterns.clone(),
            });
        }
    }

    /// actor 處理非 RX 事件之前呼叫：收回許可，並取回保留的資料。
    pub(crate) fn settle_held_rx(&self) -> SettledRx {
        let mut state = self.hold.lock();
        state.permit = None;
        let event = state.undelivered.take().or_else(|| state.publish(self));
        SettledRx {
            event,
            lane: state.lane,
        }
    }

    /// 立即發布保留的資料（reader 的非資料結果、窗口到期，以及 hub 取 RX 界線之前）。
    pub(crate) fn flush_held_rx(&self) {
        if self.hold.lock().publish_to_lane(self) {
            // data lane 已滿：由可阻塞的 reader 交付。
            self.wake_reader();
        }
    }

    /// reader 每輪讀取前呼叫：到期即發布，否則回傳距離到期的時間。
    pub(crate) fn held_rx_wait(&self, now: Mono) -> Option<Duration> {
        let mut state = self.hold.lock();
        let deadline = state.held.as_ref()?.deadline;
        if now >= deadline {
            state.publish_to_lane(self);
            return None;
        }
        Some(Duration::from_nanos(deadline - now))
    }

    /// 是否有事件因 data lane 已滿而在等空位。
    pub(crate) fn rx_awaits_lane(&self) -> bool {
        self.hold.lock().undelivered.is_some()
    }

    /// reader 取得名額後送出等待中的事件；actor 已接手時不送。錯誤帶回未送出的長度。
    pub(crate) fn send_waiting_rx(&self, slot: Slot<'_, DataEvent>) -> Result<(), TrySendError<usize>> {
        self.hold.lock().send_waiting(Some(slot))
    }

    /// reader 停止或接收端已關閉：最後試一次，仍送不出去就不再等待。錯誤帶回未送出的長度。
    pub(crate) fn finish_waiting_rx(&self) -> Result<(), TrySendError<usize>> {
        let mut state = self.hold.lock();
        let sent = state.send_waiting(None);
        state.undelivered = None;
        sent
    }

    /// 測試決定性（二）：同 [`RxShared::rx_awaits_lane`]，不等鎖；鎖被占用時視為沒有在等。
    #[cfg(feature = "test-fakes")]
    pub(crate) fn rx_awaits_lane_hint(&self) -> bool {
        self.hold.0.try_lock().is_ok_and(|state| state.undelivered.is_some())
    }

    /// 最後一筆合併發布的 RX 序號。
    pub(crate) fn held_published_seq(&self) -> u64 {
        self.hold.lock().published_seq
    }

    /// reader 讀到一段未經遮罩改動的資料。回傳 `Ok` 表示已保留（或已併入先前保留的內容一起發布）；`Err` 表示先前保留的
    /// 內容已發布，這一段由 reader 照原路徑立即發布。
    pub(crate) fn hold_rx(
        &self,
        mut arrival: Arrival<'_>,
    ) -> Result<(), Option<RawPublicationToken>> {
        let waiting = self.has_rx_waiters();
        let mut guard = self.hold.lock();
        let state = &mut *guard;
        let recent = state
            .last_publish
            .is_some_and(|at| arrival.at.saturating_sub(at) < RX_HOLD_WINDOW_NS);
        if waiting || !state.permits(&arrival) || (state.held.is_none() && !recent) {
            state.publish_to_lane(self);
            state.last_publish = Some(arrival.at);
            return Err(arrival.publication.take());
        }
        let deadline = state
            .last_publish
            .unwrap_or(arrival.at)
            .saturating_add(RX_HOLD_WINDOW_NS);
        let HoldState { sink, permit, held, .. } = state;
        if let Some(sink) = sink {
            // 到達當下就排進 WAL 的先後；任何較晚的寫入都排在它之後。
            sink.wal.stage_rx(sink.wal_owner, &sink.com, arrival.raw);
        }
        let held = held.get_or_insert_with(|| Held {
            bytes: Vec::with_capacity(RX_HOLD_CHUNK_MAX),
            segments: Vec::with_capacity(RX_HOLD_SEGMENTS),
            publications: Vec::with_capacity(RX_HOLD_SEGMENTS),
            tail: permit.as_ref().map(|permit| permit.quiet.judgement_tail()).unwrap_or_default(),
            deadline,
        });
        held.push(&mut arrival);
        let full = held.bytes.len() >= RX_HOLD_BYTES_MAX;
        if full || arrival.at >= deadline || state.changes_boot_state(arrival.raw) {
            state.publish_to_lane(self);
        }
        Ok(())
    }

    /// 測試用：目前保留、尚未發布的位元組數。
    #[cfg(feature = "test-fakes")]
    pub fn held_rx_len_for_test(&self) -> usize {
        self.hold.lock().held.as_ref().map_or(0, |held| held.bytes.len())
    }

    /// 測試用：不經 actor 直接發許可（reader 單獨運作的測試台）。
    #[cfg(feature = "test-fakes")]
    pub fn permit_rx_hold_for_test(
        &self,
        processed: (u64, u64),
        quiet: &QuietState,
        template: &sw_proto::config_types::ProfileTemplate,
    ) {
        self.permit_rx_hold(processed, Some((quiet, &TemplatePatterns::for_template(template))));
    }

    /// 測試用：同 actor 處理非 RX 事件之前的收回；回傳取回的事件。
    #[cfg(feature = "test-fakes")]
    pub fn settle_held_rx_for_test(&self) -> Option<DataEvent> {
        self.settle_held_rx().event
    }

    /// 測試用：由 reader 以外的執行緒發布保留的 RX（hub 取界線的路徑）。
    #[cfg(feature = "test-fakes")]
    pub fn flush_held_rx_for_test(&self) {
        self.flush_held_rx();
    }

    /// 測試用：本次連線最後一筆合併發布、與已送進 data lane 的 RX 序號。
    #[cfg(feature = "test-fakes")]
    pub fn rx_hold_progress_for_test(&self) -> (u64, u64) {
        let state = self.hold.lock();
        (state.published_seq, state.lane.1)
    }

    /// 測試用：actor 目前是否許可合併。
    #[cfg(feature = "test-fakes")]
    pub fn rx_hold_permitted_for_test(&self) -> bool {
        self.hold.lock().permit.is_some()
    }
}
