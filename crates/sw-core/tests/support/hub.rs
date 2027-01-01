//! P6 Slice 2.2：ConsoleHub 測試 harness（07 Task 1 簽章；本體由 Task 9 補齊）。
//!
//! 以 `FakeConsoleFactory` 驅動真的 hub thread；hub 的 control／data lane 經容量 1 的 channel 交給 pump thread
//! 收集。`block_mailbox(true)` 等 pump 確認已離開 `recv`，再以佔位事件填滿 data channel，之後 data lane 的
//! `try_send` 一律 Full（D-17(1)；不會有 channel 緩衝或在途 `recv` 多收的那 1～2 筆）。佔位事件不計入 `data_events`。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sw_core::human_console::hub::{spawn_hub, HubCmd, HubHandle, HubStatus, HubTap, StallGate};
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::console::{FakeConsoleFactory, FakeConsoleRef, FakeIo};
use sw_pal::fakes::settle::{SETTLE_HARD_LIMIT, SETTLE_LIMIT};
use sw_pal::traits::Clock;
use sw_pal::ConsoleKind;

/// 以 `FakeConsoleFactory` 驅動真的 hub thread。
pub struct HubHarness {
    pub hub: HubHandle,
    pub fake: FakeConsoleFactory,
    pub clock: Arc<FakeClock>,
    control: Arc<Mutex<Vec<ControlEvent>>>,
    data: Arc<Mutex<Vec<DataEvent>>>,
    blocked: Arc<AtomicBool>,
    /// data pump 已觀察到 blocked 並停在 `recv` 之外。
    paused: Arc<AtomicBool>,
    /// block 時填滿 data channel 的入口（佔位事件）。
    data_fill: sw_core::mailbox::DataSender,
    pumps_stop: Arc<AtomicBool>,
    /// 兩個 pump thread（control、data）各自看到 channel 已空的次數。
    pumps_empty: [Arc<AtomicU64>; 2],
    tap: HubTap,
    reader_warnings: Arc<Mutex<Vec<String>>>,
    next_pty: AtomicU64,
    gate: Mutex<Option<Arc<StallGate>>>,
    start: u64,
    // 其他測試更新替身的全域通知世代，會使本測試的靜止觀察者戳醒 hub；期限／喚醒斷言須隔離測試台。
    _console_scope: MutexGuard<'static, ()>,
}

impl Drop for HubHarness {
    fn drop(&mut self) {
        self.unstall();
        self.hub.shutdown();
        if let Some(join) = self.hub.join.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let result = join.join();
            if !std::thread::panicking() { assert!(result.is_ok(), "hub 執行緒異常結束"); }
        }
        self.pumps_stop.store(true, Ordering::Release);
    }
}

/// `block_mailbox` 佔位事件的 client id（不會與 12-hex client id 衝突）。
const FILL_CID: &str = "__mailbox_fill__";

/// `pump` 可讀的接收端（crossbeam 原生通道與 0.5.3 D1 的 lane 包裝）。
trait PumpRecv<T>: Send + 'static {
    fn recv_for(&self, timeout: Duration) -> Option<T>;
}

impl<T: Send + 'static> PumpRecv<T> for crossbeam_channel::Receiver<T> {
    fn recv_for(&self, timeout: Duration) -> Option<T> {
        self.recv_timeout(timeout).ok()
    }
}

impl<T: Send + 'static> PumpRecv<T> for sw_core::lane::BoxReceiver<T> {
    fn recv_for(&self, timeout: Duration) -> Option<T> {
        self.recv_timeout(timeout).ok()
    }
}

impl<T: Send + 'static> PumpRecv<T> for sw_core::lane::GatedReceiver<T> {
    fn recv_for(&self, timeout: Duration) -> Option<T> {
        self.recv_timeout(timeout).ok()
    }
}

fn pump<T: Send + 'static>(
    rx: impl PumpRecv<T>,
    sink: Arc<Mutex<Vec<T>>>,
    blocked: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> Arc<AtomicU64> {
    let empty = Arc::new(AtomicU64::new(0));
    let seen_empty = empty.clone();
    std::thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            if blocked.load(Ordering::Acquire) {
                paused.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            paused.store(false, Ordering::Release);
            if let Some(ev) = rx.recv_for(Duration::from_millis(2)) {
                sink.lock().unwrap().push(ev);
            } else {
                seen_empty.fetch_add(1, Ordering::AcqRel);
            }
        }
    });
    empty
}

impl HubHarness {
    fn with_kind(com: &str, kind: ConsoleKind) -> HubHarness {
        static CONSOLE_SCOPE: Mutex<()> = Mutex::new(());
        let console_scope = CONSOLE_SCOPE.lock().unwrap_or_else(|e| e.into_inner());
        let fake = FakeConsoleFactory::new(kind);
        let clock = FakeClock::at(5_000_000_000, 1_000_000);
        let platform = sw_pal::fakes::platform::platform()
            .console(Arc::new(fake.clone()))
            .clock(clock.clone())
            .build();
        let (ctl_tx, ctl_rx) = sw_core::mailbox::control_channel(1);
        let (data_tx, data_rx) = sw_core::mailbox::data_channel(1);
        let data_fill = data_tx.clone();
        let control = Arc::new(Mutex::new(Vec::new()));
        let data = Arc::new(Mutex::new(Vec::new()));
        let blocked = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let pumps_stop = Arc::new(AtomicBool::new(false));
        let control_empty = pump(
            ctl_rx,
            control.clone(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            pumps_stop.clone(),
        );
        let data_empty = pump(
            data_rx,
            data.clone(),
            blocked.clone(),
            paused.clone(),
            pumps_stop.clone(),
        );
        let start = clock.mono_ns();
        let hub = spawn_hub(
            com.to_string(),
            &platform,
            ctl_tx,
            data_tx,
            clock.clone(),
            Arc::new(AtomicU64::new(0)),
        );
        let tap = hub.tap();
        HubHarness {
            hub,
            fake,
            clock,
            control,
            data,
            blocked,
            paused,
            data_fill,
            pumps_stop,
            pumps_empty: [control_empty, data_empty],
            tap,
            reader_warnings: Arc::new(Mutex::new(Vec::new())),
            next_pty: AtomicU64::new(0),
            gate: Mutex::new(None),
            start,
            _console_scope: console_scope,
        }
    }

    pub fn tcp(com: &str) -> HubHarness {
        HubHarness::with_kind(com, ConsoleKind::TcpTelnet)
    }
    pub fn pty(com: &str) -> HubHarness {
        HubHarness::with_kind(com, ConsoleKind::Pty)
    }
    pub fn adopt_pty_with(&self, io: FakeIo) -> FakeConsoleRef {
        let r = io.reference();
        let n = self.next_pty.fetch_add(1, Ordering::Relaxed) + 1;
        let cid = format!("p{n}");
        r.set_client_id(&cid);
        let pair = self.fake.pty_pair_from(io);
        self.hub
            .cmd
            .try_send(HubCmd::AdoptPty {
                client_id: cid.clone(),
                client_lifetime: n,
                label: cid,
                pair,
                close_generation: self.hub.close_generation(),
            })
            .unwrap_or_else(|_| panic!("AdoptPty 送出失敗"));
        self.hub.waker.wake();
        r
    }
    /// 回 `try_send` 是否成功（與 reader 相同的 `HubTap::push`）。
    pub fn reader_push(&self, b: &[u8]) -> bool {
        let warnings = self.reader_warnings.clone();
        self.tap.push(b, &move |line: &str| {
            warnings.lock().unwrap().push(line.to_string())
        })
    }
    /// 等 hub 處理完目前所有 channel 內容。
    ///
    /// 實時安全網自「最後一次進展」起算 [`SETTLE_LIMIT`]（總計以 [`SETTLE_HARD_LIMIT`] 為限），不是固定秒數：hub 逐筆
    /// 處理（含注入延遲）時每筆都是進展，只有 hub 真的停住才算逾時。靜止由假時鐘的靜止追蹤器判定（hub 是其中一個單位；
    /// mux 內尚未讀取的 console 輸入、cmd／rx 佇列、pending 隊首可送出都算忙），不再每毫秒戳醒 hub——注入延遲下
    /// 每次戳醒都會多出一筆要處理的喚醒事件，hub 永遠清不完。另外要求 pending 已送完（或 data lane 被測試刻意擋住），
    /// 因為 pump thread 不在追蹤範圍內。
    pub fn settle(&self) {
        let tracker = self.clock.settle_tracker().clone();
        let now = || self.clock.mono_ns();
        let status = &self.hub.status;
        let started = Instant::now();
        let hard = started + SETTLE_HARD_LIMIT;
        let mut deadline = started + SETTLE_LIMIT;
        let mut seen = None;
        self.hub.waker.wake();
        loop {
            if let Err(busy) = tracker.wait_settled(&now, SETTLE_LIMIT) {
                panic!("HubHarness::settle 逾時（{SETTLE_LIMIT:?} 內沒有進展）：{busy}");
            }
            let drained = self.hub.cmd.is_empty()
                && self.hub.rx.is_empty()
                && (self.blocked.load(Ordering::Acquire)
                    || status.pending.load(Ordering::Acquire) == 0);
            if drained || self.gate.lock().unwrap().is_some() || status.exited.load(Ordering::Acquire) {
                break;
            }
            // pending 尚未送完：等 pump thread 騰出 channel 空間；hub 自己的 10 ms 重試會再處理。
            let key = (
                status.loops.load(Ordering::Acquire),
                tracker.activity(),
                status.pending.load(Ordering::Acquire),
            );
            if seen != Some(key) {
                seen = Some(key);
                deadline = (Instant::now() + SETTLE_LIMIT).min(hard);
            }
            assert!(
                Instant::now() < deadline,
                "HubHarness::settle 逾時（{SETTLE_LIMIT:?} 內沒有進展）：pending={}",
                status.pending.load(Ordering::Acquire)
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        self.wait_pumps_drained();
    }

    /// hub 已送出的事件都收進紀錄：每個 pump 在此之後再看到兩次「channel 已空」。第一次可能在呼叫前就已判定，第二次一定晚於
    /// 呼叫，所以呼叫前送出的事件都已收取。被測試刻意擋住的 data pump 不等。
    fn wait_pumps_drained(&self) {
        let deadline = Instant::now() + SETTLE_LIMIT;
        for (index, empty) in self.pumps_empty.iter().enumerate() {
            let from = empty.load(Ordering::Acquire);
            while empty.load(Ordering::Acquire) < from + 2 && !(index == 1 && self.blocked.load(Ordering::Acquire)) {
                assert!(Instant::now() < deadline, "HubHarness::settle 逾時：pump thread 沒有收完");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    pub fn control_events(&self) -> Vec<ControlEvent> {
        self.control
            .lock()
            .unwrap()
            .iter()
            .map(clone_control)
            .collect()
    }
    pub fn data_events(&self) -> Vec<DataEvent> {
        self.data
            .lock()
            .unwrap()
            .iter()
            .filter(|e| !matches!(e, DataEvent::ConsoleDisconnected { client_id, .. } if client_id == FILL_CID))
            .map(clone_data)
            .collect()
    }
    pub fn status(&self) -> &HubStatus {
        &self.hub.status
    }
    pub fn ring_display_bytes(&self, cid: &str) -> usize {
        self.hub
            .status
            .ring_display
            .lock()
            .unwrap()
            .get(cid)
            .copied()
            .unwrap_or(0)
    }
    /// 等 hub 的 `pending` 長度達 `target`。實時安全網自 pending 最後一次變動起算 [`SETTLE_LIMIT`]（總計以
    /// [`SETTLE_HARD_LIMIT`] 為限）：hub 逐筆處理（含注入延遲）時每多一筆就是進展，不是固定秒數。
    pub fn wait_pending_at_least(&self, target: u64) {
        let started = Instant::now();
        let hard = started + SETTLE_HARD_LIMIT;
        let mut deadline = started + SETTLE_LIMIT;
        let mut last = self.hub.status.pending.load(Ordering::Acquire);
        loop {
            let now = self.hub.status.pending.load(Ordering::Acquire);
            if now >= target {
                return;
            }
            if now != last {
                last = now;
                deadline = (Instant::now() + SETTLE_LIMIT).min(hard);
            }
            assert!(
                Instant::now() < deadline,
                "pending 未達 {target}（{SETTLE_LIMIT:?} 內沒有進展，目前 {now}）"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    pub fn block_mailbox(&self, on: bool) {
        self.blocked.store(on, Ordering::Release);
        if on {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !self.paused.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline, "data pump 未暫停");
                std::thread::sleep(Duration::from_millis(1));
            }
            // channel 若尚有空位，以佔位事件填滿（已滿則代表 block 前已送入一筆，照常計入）。
            let _ = self.data_fill.try_send(DataEvent::ConsoleDisconnected {
                client_id: FILL_CID.into(),
                client_lifetime: 0,
            });
        }
    }

    // ---- P6 Task 9 追加（Task 1 簽章之外） ----
    /// hub 在下一輪停住（`HubCmd::TestStall`），直到 `unstall`。
    pub fn stall(&self) {
        let gate = Arc::new(StallGate::default());
        self.hub
            .cmd
            .try_send(HubCmd::TestStall(gate.clone()))
            .unwrap_or_else(|_| panic!("TestStall 送出失敗"));
        self.hub.waker.wake();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !gate.entered.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "hub 未進入停住狀態");
            self.hub.waker.wake();
            std::thread::sleep(Duration::from_millis(1));
        }
        *self.gate.lock().unwrap() = Some(gate);
    }
    /// 安裝關窗交握；不送 HubCmd、不改 rx_immediate，也不喚醒 mux。
    pub fn stall_before_rx_close(&self) {
        let gate = Arc::new(StallGate::default());
        *self.hub.status.c6_rx_wait_gate.lock().unwrap() = Some(gate.clone());
        *self.gate.lock().unwrap() = Some(gate);
    }
    pub fn assert_stalled(&self) {
        assert!(self.gate.lock().unwrap().as_ref().unwrap().entered.load(Ordering::Acquire),
            "hub 尚未抵達關窗交握");
    }
    pub fn unstall(&self) {
        if let Some(gate) = self.gate.lock().unwrap().take() {
            *gate.released.lock().unwrap() = true;
            gate.cond.notify_all();
        }
    }
    /// hub 的 WARNING。
    pub fn warnings(&self) -> Vec<String> {
        self.hub
            .status
            .warnings
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect()
    }
    /// `reader_push` 經 `HubTap::push` 產生的 WARNING。
    pub fn reader_warnings(&self) -> Vec<String> {
        self.reader_warnings.lock().unwrap().clone()
    }
    /// hub 迴圈輪數。
    pub fn loops(&self) -> u64 {
        self.hub.status.loops.load(Ordering::Acquire)
    }
    /// 推進注入的 FakeClock 並喚醒 hub。
    pub fn advance(&self, d: Duration) {
        self.clock.advance(d);
        self.hub.waker.wake();
    }
    /// harness 建立時的 monotonic 時刻。
    pub fn start_mono(&self) -> u64 {
        self.start
    }
    /// `shutdown` 後等 hub thread 結束（逾時 panic）。
    pub fn join_within(&self, d: Duration) {
        let deadline = Instant::now() + d;
        while !self.hub.status.exited.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "hub thread 未於期限內結束");
            self.hub.waker.wake();
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    /// 下一個 console 輸入處理 panic（#89）。
    pub fn panic_next_input_handler(&self) {
        self.hub
            .status
            .panic_next_input
            .store(true, Ordering::Release);
    }
}

fn clone_control(e: &ControlEvent) -> ControlEvent {
    match e {
        ControlEvent::ConsoleConnected {
            client_id,
            client_lifetime,
            label,
            vtty,
            kind,
            close_gen,
        } => ControlEvent::ConsoleConnected {
            client_id: client_id.clone(),
            client_lifetime: *client_lifetime,
            label: label.clone(),
            vtty: vtty.clone(),
            kind: *kind,
            close_gen: *close_gen,
        },
        ControlEvent::ConsoleScan { scan, source } => ControlEvent::ConsoleScan {
            scan: scan.clone(),
            source: source.clone(),
        },
        _ => ControlEvent::Tick,
    }
}

fn clone_data(e: &DataEvent) -> DataEvent {
    match e {
        DataEvent::UartRxChunk {
            epoch,
            rx_seq,
            received_at,
            wal_seq,
            bytes,
        } => DataEvent::UartRxChunk {
            epoch: *epoch,
            rx_seq: *rx_seq,
            received_at: *received_at,
            wal_seq: *wal_seq,
            bytes: bytes.clone(),
        },
        DataEvent::UartRxMerged { epoch, rx_seq, segments, bytes } => DataEvent::UartRxMerged {
            epoch: *epoch,
            rx_seq: *rx_seq,
            segments: segments.clone(),
            bytes: bytes.clone(),
        },
        DataEvent::ConsoleInputBytes {
            client_id,
            client_lifetime,
            input_epoch,
            bytes,
        } => DataEvent::ConsoleInputBytes {
            client_id: client_id.clone(),
            client_lifetime: *client_lifetime,
            input_epoch: *input_epoch,
            bytes: bytes.clone(),
        },
        DataEvent::ConsoleDisconnected {
            client_id,
            client_lifetime,
        } => DataEvent::ConsoleDisconnected {
            client_id: client_id.clone(),
            client_lifetime: *client_lifetime,
        },
        DataEvent::ConsoleInputBarrier { token, dropped } => DataEvent::ConsoleInputBarrier {
            token: *token,
            dropped: dropped.clone(),
        },
        #[cfg(feature = "test-fakes")]
        DataEvent::TestBarrier { reply } => DataEvent::TestBarrier {
            reply: reply.clone(),
        },
    }
}
