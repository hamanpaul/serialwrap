//! 0.5.3 D1（記憶體第一段）：每個 session 的佇列配置（規則 M1、M2）。
//!
//! M1：control、safety 與 TX 工作佇列每格只放指標大小的內容；容量、優先序、先後順序與滿載行為不變。
//! M2：`deferred_control` 與 data 佇列按需成長，上限不變；大量輸入過後把多出的容量還回去。
//!
//! 配置量以本執行緒的存活 bytes 計（全域配置器只在本測試執行檔生效；其他執行緒的配置不計入）。

#![cfg(feature = "test-fakes")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{SendTimeoutError, TrySendError};
use sw_core::mailbox::{ControlEvent, DataEvent, Mailbox, MailboxItem};
use sw_core::resources::{MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP, TX_WRITER_JOBS_CAP};
use sw_core::tx_writer::{spawn_tx_writer, Fence, TxWriterContext};
use sw_core::uart_bridge::RxShared;
use sw_core::wal::{WalConfig, WalWriter};
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::serial::FakeSerialBackend;
use sw_pal::fakes::wal_fs::FakeWalFs;
use sw_pal::traits::{CancelToken, Clock, DevicePath, SerialBackend, SerialConfig};

/// 只計本執行緒的存活 bytes（配置加、釋放減）。
struct Counting;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = LIVE.try_with(|c| c.set(c.get() + layout.size() as isize));
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let _ = LIVE.try_with(|c| c.set(c.get() + layout.size() as isize));
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = LIVE.try_with(|c| c.set(c.get() - layout.size() as isize));
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = LIVE.try_with(|c| c.set(c.get() + new_size as isize - layout.size() as isize));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn live() -> isize {
    LIVE.with(|c| c.get())
}

/// 量 `f` 執行期間本執行緒淨增的存活 bytes，連同 `f` 的回傳值。
fn measure<R>(f: impl FnOnce() -> R) -> (isize, R) {
    let before = live();
    let out = f();
    (live() - before, out)
}

fn tick_count(n: usize) -> ControlEvent {
    ControlEvent::ConsoleCountChanged { count: n }
}

fn count_of(item: &MailboxItem) -> Option<usize> {
    match item {
        MailboxItem::Control(ControlEvent::ConsoleCountChanged { count }) => Some(*count),
        _ => None,
    }
}

fn rx_chunk(epoch: u64, rx_seq: u64) -> DataEvent {
    DataEvent::UartRxChunk {
        epoch,
        rx_seq,
        received_at: 0,
        wal_seq: rx_seq,
        bytes: Vec::new(),
    }
}

fn data_seq(item: &MailboxItem) -> Option<u64> {
    match item {
        MailboxItem::Data(DataEvent::UartRxChunk { rx_seq, .. }) => Some(*rx_seq),
        _ => None,
    }
}

/// 取下一個項目（不設期限；呼叫端確保 mailbox 內已有項目）。
fn recv(mb: &mut Mailbox, clock: &dyn Clock) -> Option<MailboxItem> {
    mb.recv_next((0, 0), Some(1), None, clock)
}

// ---------------------------------------------------------------------------------------------------------------
// M1：每格只放指標
// ---------------------------------------------------------------------------------------------------------------

/// M1：建立 mailbox 時，control 與 safety 兩條 256 格的佇列每格只佔指標大小（修正前每格 784 bytes，兩條約 400 KB，
/// 另有預留 256 格的 deferred 佇列約 200 KB 與 16 格 stash 約 12 KB）。data 佇列取 1 格，不計入本項（屬 M2）。
#[test]
fn m1_mailbox_control_lanes_allocate_pointer_sized_slots() {
    let (bytes, mb) = measure(|| Mailbox::new(MAILBOX_CONTROL_CAP, 1));
    // 兩條 256 格 × 16 bytes（stamp＋指標）＝8 KB；其餘為 crossbeam 通道本體與 mailbox 的小型欄位。
    assert!(
        bytes <= 16 * 1024,
        "Mailbox::new({MAILBOX_CONTROL_CAP}, 1) 配置 {bytes} bytes，應 ≤ 16 KB（每格只放指標）"
    );
    drop(mb);
}

/// M1：TX 工作佇列（64 格）每格只佔指標大小（修正前每格約 370 bytes，約 23 KB）。
#[test]
fn m1_tx_writer_job_queue_allocates_pointer_sized_slots() {
    let be = FakeSerialBackend::new();
    let _dev = be.add_device("/dev/f");
    let h = be
        .open_exclusive(
            &DevicePath("/dev/f".into()),
            &SerialConfig::from_uart_profile(115200, 8, "N", 1, "none", false),
        )
        .unwrap();
    let (_r, w, waker, _c) = h.split();
    let clock: Arc<dyn Clock> = FakeClock::at(1, 1);
    let wal = Arc::new(WalWriter::open(
        WalConfig {
            dir: "/w".into(),
            rotate_bytes: 1 << 26,
        },
        FakeWalFs::new(),
        clock.clone(),
    ));
    let fence = Fence::new();
    let cancel = CancelToken::new(waker);
    let rx = RxShared::new(1024, 0);
    let (ctl_tx, _ctl_rx) = sw_core::mailbox::control_channel(16);
    let context = TxWriterContext {
        rx,
        epoch: 7,
        control: ctl_tx,
        clock: FakeClock::new(),
    };
    let (bytes, (handle, stop, join)) =
        measure(|| spawn_tx_writer("COM0".into(), w, cancel.clone(), fence, wal, context));
    // 64 格 × 16 bytes＝1 KB；其餘（約 9 KB）為 settle 佇列、stop 通道、帳本 gauge 與 thread 建立的配置。
    let job_queue_full_size = TX_WRITER_JOBS_CAP * std::mem::size_of::<sw_core::tx_writer::TxJob>();
    assert!(
        bytes <= 16 * 1024,
        "spawn_tx_writer 在呼叫端配置 {bytes} bytes，應 ≤ 16 KB；TX 工作佇列若每格放完整 TxJob 會佔 {job_queue_full_size} bytes"
    );
    assert_eq!(handle.jobs.capacity(), Some(TX_WRITER_JOBS_CAP), "TX 工作佇列容量不變");
    stop.send();
    let _ = join.join();
}

/// M1：control 與 safety 各填到上限前一格、上限、超過一格（255 可排、256 可排、257 回 Full 並帶回原事件）。
#[test]
fn m1_control_and_safety_fill_to_cap_boundaries() {
    let mb = Mailbox::new(MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP);
    for (name, lane) in [("control", mb.control_sender()), ("safety", mb.safety_sender())] {
        for i in 0..MAILBOX_CONTROL_CAP - 1 {
            lane.try_send(tick_count(i)).unwrap_or_else(|_| panic!("{name} 第 {} 筆應可排入", i + 1));
        }
        assert!(!lane.is_full(), "{name} 上限前一格不應滿");
        assert_eq!(lane.len(), MAILBOX_CONTROL_CAP - 1);
        lane.try_send(tick_count(MAILBOX_CONTROL_CAP - 1)).expect("第 256 筆應可排入");
        assert!(lane.is_full(), "{name} 第 256 筆後應滿");
        match lane.try_send(tick_count(9999)) {
            Err(TrySendError::Full(ControlEvent::ConsoleCountChanged { count: 9999 })) => {}
            Err(TrySendError::Full(_)) => panic!("{name} Full 應帶回原事件"),
            Err(TrySendError::Disconnected(_)) => panic!("{name} 不應回 Disconnected"),
            Ok(()) => panic!("{name} 第 257 筆應回 Full"),
        }
        assert_eq!(lane.capacity(), Some(MAILBOX_CONTROL_CAP));
    }
}

/// M1：滿載時送出端的行為——`send_timeout` 等到期限回 Timeout 並帶回原事件；騰出一格後同一個送出端可再送；
/// mailbox 關閉後回 Disconnected 並帶回原事件。
#[test]
fn m1_full_control_lane_sender_behaviour() {
    let clock = FakeClock::at(0, 0);
    let mut mb = Mailbox::new(MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP);
    let ctl = mb.control_sender();
    for i in 0..MAILBOX_CONTROL_CAP {
        ctl.try_send(tick_count(i)).unwrap();
    }
    let t0 = Instant::now();
    match ctl.send_timeout(tick_count(7777), Duration::from_millis(60)) {
        Err(SendTimeoutError::Timeout(ControlEvent::ConsoleCountChanged { count: 7777 })) => {}
        _ => panic!("滿載 send_timeout 應回 Timeout 並帶回原事件"),
    }
    assert!(t0.elapsed() >= Duration::from_millis(50), "滿載 send_timeout 應等到期限");

    // 取出一筆（FIFO：第一筆是 0）後可再送一筆。
    let first = recv(&mut mb, &*clock).expect("應取得 control");
    assert_eq!(count_of(&first), Some(0));
    ctl.send_timeout(tick_count(256), Duration::from_millis(500))
        .expect("騰出一格後應可送出");
    assert!(ctl.is_full());

    drop(mb);
    match ctl.try_send(tick_count(5555)) {
        Err(TrySendError::Disconnected(ControlEvent::ConsoleCountChanged { count: 5555 })) => {}
        _ => panic!("mailbox 關閉後應回 Disconnected 並帶回原事件"),
    }
    match ctl.send_timeout(tick_count(5556), Duration::from_millis(10)) {
        Err(SendTimeoutError::Disconnected(ControlEvent::ConsoleCountChanged { count: 5556 })) => {}
        _ => panic!("mailbox 關閉後 send_timeout 應回 Disconnected"),
    }
}

/// M1：卡在滿載的 control 送出端，在 mailbox 關閉時立即回 Disconnected（不等到期限）。
#[test]
fn m1_blocked_control_sender_released_by_mailbox_drop() {
    let mb = Mailbox::new(4, 4);
    let ctl = mb.control_sender();
    for i in 0..4 {
        ctl.try_send(tick_count(i)).unwrap();
    }
    let sender = std::thread::spawn(move || {
        let t0 = Instant::now();
        let r = ctl.send_timeout(tick_count(42), Duration::from_secs(10));
        (matches!(r, Err(SendTimeoutError::Disconnected(ControlEvent::ConsoleCountChanged { count: 42 }))), t0.elapsed())
    });
    std::thread::sleep(Duration::from_millis(50));
    drop(mb);
    let (disconnected, waited) = sender.join().unwrap();
    assert!(disconnected, "mailbox 關閉後卡住的送出端應回 Disconnected");
    assert!(waited < Duration::from_secs(5), "不應等到 10 s 期限：{waited:?}");
}

/// M1：混合優先序的取出順序——safety 先於 control、control 先於 data，各 lane 內 FIFO。
#[test]
fn m1_mixed_lane_priority_order_unchanged() {
    let clock = FakeClock::at(0, 0);
    let mut mb = Mailbox::new(MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP);
    let data = mb.data_sender();
    let ctl = mb.control_sender();
    let safety = mb.safety_sender();
    data.try_send(rx_chunk(1, 1)).unwrap();
    ctl.try_send(tick_count(10)).unwrap();
    safety.try_send(tick_count(20)).unwrap();
    data.try_send(rx_chunk(1, 2)).unwrap();
    ctl.try_send(tick_count(11)).unwrap();
    safety.try_send(tick_count(21)).unwrap();

    let mut order = Vec::new();
    while let Some(item) = recv(&mut mb, &*clock) {
        order.push(match (&item, count_of(&item), data_seq(&item)) {
            (_, Some(c), _) => format!("c{c}"),
            (_, _, Some(s)) => format!("d{s}"),
            _ => "?".into(),
        });
        if order.len() == 6 {
            break;
        }
    }
    assert_eq!(order, ["c20", "c21", "c10", "c11", "d1", "d2"]);
}

// ---------------------------------------------------------------------------------------------------------------
// M2：按需成長、上限不變、用完歸還
// ---------------------------------------------------------------------------------------------------------------

#[cfg(unix)]
use sw_pal::clock::posix::NativeClock;
#[cfg(windows)]
use sw_pal::clock::windows::NativeClock;

/// 依賴 RX（epoch 1、rx_seq 100）的登入結果：在 current_epoch 為 1、processed 未到 100 時進入 stash／pending／deferred。
fn dependent(n: u64) -> ControlEvent {
    ControlEvent::LoginFinished {
        epoch: 1,
        fsm_gen: n,
        result: sw_core::login_fsm::LoginOutcome::Ready,
        after_rx_seq: Some(100),
    }
}

/// 以實際時鐘收到期限為止（依賴未就緒的事件被收進暫存佇列；期限到回 `None`）。回傳期間取出的項目數。
fn absorb_until_idle(mb: &mut Mailbox, ms: u64) -> usize {
    let clock = NativeClock;
    let mut n = 0;
    while mb
        .recv_next((1, 0), Some(1), Some(clock.mono_ns() + ms * 1_000_000), &clock)
        .is_some()
    {
        n += 1;
    }
    n
}

/// M2：建立 mailbox 時 data 佇列不預先配置 1024 格（修正前約 82 KB）；control／safety 已是指標格（M1）。
#[test]
fn m2_mailbox_data_lane_not_preallocated() {
    let (bytes, mb) = measure(|| Mailbox::new(MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP));
    assert!(
        bytes <= 16 * 1024,
        "Mailbox::new({MAILBOX_CONTROL_CAP}, {MAILBOX_DATA_CHUNKS_CAP}) 配置 {bytes} bytes，應 ≤ 16 KB（data 佇列按需成長）"
    );
    drop(mb);
}

/// M2：data 佇列 0 → 上限 → 0 的配置量：填滿時成長、上限一格不多；全部取出後歸還到建立時的水準（最多留兩個區塊）。
#[test]
fn m2_data_lane_grows_to_cap_and_returns_capacity() {
    let clock = FakeClock::at(0, 0);
    let (_, mut mb) = measure(|| Mailbox::new(MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP));
    let data = mb.data_sender();
    let base = live();
    for i in 1..=MAILBOX_DATA_CHUNKS_CAP as u64 {
        data.try_send(rx_chunk(1, i)).expect("上限內應可排入");
    }
    let full = live() - base;
    let payload = (MAILBOX_DATA_CHUNKS_CAP * std::mem::size_of::<DataEvent>()) as isize;
    assert!(full >= payload, "填滿 {MAILBOX_DATA_CHUNKS_CAP} 筆後應配置至少 {payload} bytes，實際 {full}");
    assert!(
        matches!(data.try_send(rx_chunk(1, 9999)), Err(TrySendError::Full(DataEvent::UartRxChunk { rx_seq: 9999, .. }))),
        "上限後一筆應回 Full 並帶回原事件"
    );
    for i in 1..=MAILBOX_DATA_CHUNKS_CAP as u64 {
        let item = recv(&mut mb, &*clock).expect("應取得 data");
        assert_eq!(data_seq(&item), Some(i), "FIFO");
    }
    let after = live() - base;
    assert!(after <= 8 * 1024, "全部取出後應歸還容量，仍多 {after} bytes（填滿時 {full}）");
    // 歸還後可再成長到上限（不會因歸還而縮小上限）。
    for i in 1..=MAILBOX_DATA_CHUNKS_CAP as u64 {
        data.try_send(rx_chunk(2, i)).expect("歸還後上限內仍應可排入");
    }
    assert!(matches!(data.try_send(rx_chunk(2, 0)), Err(TrySendError::Full(_))));
}

/// M2：data 佇列上限前後一格與滿載時送出端的行為（Full／Timeout 帶回原事件、騰出一格後可送、關閉後 Disconnected）。
#[test]
fn m2_data_lane_full_behaviour_unchanged() {
    let clock = FakeClock::at(0, 0);
    let mut mb = Mailbox::new(MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP);
    let data = mb.data_sender();
    for i in 1..MAILBOX_DATA_CHUNKS_CAP as u64 {
        data.try_send(rx_chunk(1, i)).unwrap();
    }
    assert!(!data.is_full(), "上限前一格不應滿");
    data.try_send(rx_chunk(1, MAILBOX_DATA_CHUNKS_CAP as u64)).expect("第 1024 筆應可排入");
    assert!(data.is_full(), "第 1024 筆後應滿");
    let t0 = Instant::now();
    match data.send_timeout(rx_chunk(1, 7777), Duration::from_millis(60)) {
        Err(SendTimeoutError::Timeout(DataEvent::UartRxChunk { rx_seq: 7777, .. })) => {}
        _ => panic!("滿載 send_timeout 應回 Timeout 並帶回原事件"),
    }
    assert!(t0.elapsed() >= Duration::from_millis(50), "滿載 send_timeout 應等到期限");

    // 另一個執行緒卡在滿載；取出一筆後它應立即送出（不等到期限）。
    let blocked = data.clone();
    let waiter = std::thread::spawn(move || {
        let t0 = Instant::now();
        let r = blocked.send_timeout(rx_chunk(1, 1025), Duration::from_secs(10));
        (r.is_ok(), t0.elapsed())
    });
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(data_seq(&recv(&mut mb, &*clock).unwrap()), Some(1));
    let (sent, waited) = waiter.join().unwrap();
    assert!(sent, "騰出一格後卡住的送出端應送出");
    assert!(waited < Duration::from_secs(5), "不應等到期限：{waited:?}");
    assert!(data.is_full());

    // 卡在滿載的送出端在 mailbox 關閉時立即回 Disconnected。
    let blocked = data.clone();
    let waiter = std::thread::spawn(move || {
        let t0 = Instant::now();
        let r = blocked.send_timeout(rx_chunk(1, 4242), Duration::from_secs(10));
        (matches!(r, Err(SendTimeoutError::Disconnected(DataEvent::UartRxChunk { rx_seq: 4242, .. }))), t0.elapsed())
    });
    std::thread::sleep(Duration::from_millis(50));
    drop(mb);
    let (disconnected, waited) = waiter.join().unwrap();
    assert!(disconnected, "mailbox 關閉後卡住的送出端應回 Disconnected");
    assert!(waited < Duration::from_secs(5), "不應等到 10 s 期限：{waited:?}");
    assert!(matches!(
        data.try_send(rx_chunk(1, 1)),
        Err(TrySendError::Disconnected(DataEvent::UartRxChunk { rx_seq: 1, .. }))
    ));
}

/// M2：`deferred_control` 0 → 上限 → 0：建立時不預留；依賴事件超過 stash＋pending 才成長，上限仍是 256（滿了之後
/// control lane 不再被讀取、再送 256 筆後回 Full）；依賴全部釋放後把多出的容量還回去。
#[test]
fn m2_deferred_control_grows_to_cap_and_returns_capacity() {
    let mut mb = Mailbox::new(MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP);
    assert_eq!(mb.deferred_control_for_test(), (0, 0), "建立時不預留 deferred 容量");
    let ctl = mb.control_sender();
    let stash = sw_core::resources::MAILBOX_STASH_MAX;

    // 先送 stash＋pending 的量：不應動到 deferred。
    for n in 0..(stash + 1) as u64 {
        ctl.try_send(dependent(n)).unwrap();
    }
    assert_eq!(absorb_until_idle(&mut mb, 30), 0, "依賴未就緒不應回傳");
    assert_eq!(mb.deferred_control_for_test(), (0, 0), "stash 與 pending 還有空位時不動 deferred");

    // 再送滿 deferred 的上限。
    let mut sent = stash + 1;
    while sent < stash + 1 + MAILBOX_CONTROL_CAP {
        for _ in 0..MAILBOX_CONTROL_CAP.min(stash + 1 + MAILBOX_CONTROL_CAP - sent) {
            ctl.try_send(dependent(sent as u64)).unwrap();
            sent += 1;
        }
        assert_eq!(absorb_until_idle(&mut mb, 30), 0);
    }
    let (len, cap) = mb.deferred_control_for_test();
    assert_eq!(len, MAILBOX_CONTROL_CAP, "deferred 上限 256");
    assert!(cap >= MAILBOX_CONTROL_CAP);

    // deferred 滿載後 control lane 不再被讀取：lane 再收 256 筆後回 Full（與修正前相同的阻塞點）。
    for _ in 0..MAILBOX_CONTROL_CAP {
        ctl.try_send(dependent(sent as u64)).unwrap();
        sent += 1;
    }
    assert_eq!(absorb_until_idle(&mut mb, 30), 0);
    assert_eq!(mb.deferred_control_for_test().0, MAILBOX_CONTROL_CAP, "deferred 不得超過上限");
    assert!(matches!(ctl.try_send(tick_count(1)), Err(TrySendError::Full(_))), "lane 滿載應回 Full");

    // 換 epoch：舊 epoch 依賴立即釋放；全部取出（不得丟棄）。
    let clock = NativeClock;
    let mut released = 0;
    while let Some(item) = mb.recv_next((1, 0), Some(2), Some(clock.mono_ns() + 30_000_000), &clock) {
        assert!(matches!(item, MailboxItem::Control(ControlEvent::LoginFinished { .. })));
        released += 1;
    }
    assert_eq!(released, sent, "所有依賴事件都應被取出");
    let (len, cap) = mb.deferred_control_for_test();
    assert_eq!(len, 0);
    assert!(cap <= sw_core::resources::MAILBOX_STASH_MAX, "依賴釋放後應歸還 deferred 容量，仍配置 {cap} 格");
}
