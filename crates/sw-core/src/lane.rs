//! 0.5.3 D1（記憶體）：mailbox 與 TX 工作佇列的通道包裝。
//!
//! 兩種有界通道，容量、先後順序與滿載行為都和 crossbeam 的 `bounded(cap)` 相同，只改變記憶體的配置方式：
//!
//! - [`BoxSender`]／[`BoxReceiver`]（規則 M1）：底層仍是 `crossbeam_channel::bounded(cap)`，每一格只放
//!   `Box<T>`（指標大小）。crossbeam 的有界佇列在建立時就寫滿每一格，`ControlEvent` 每格 784 bytes，256 格的
//!   control 與 safety 各佔約 200 KB；改放指標後每格 16 bytes（stamp＋指標）。代價是每筆送出多一次小配置。
//! - [`GatedSender`]／[`GatedReceiver`]（規則 M2）：底層是 `crossbeam_channel::unbounded()`（以 31 格為一塊按需
//!   配置，讀完的塊立即釋放，大量輸入過後容量自然歸還），另以原子計數的容量閘門維持 `cap` 上限：滿載時
//!   `try_send` 回 `Full`、`send`／`send_timeout` 阻塞到騰出空位、期限到或接收端全部關閉。
//!
//! 錯誤型別一律是 crossbeam 的型別、帶回原本送出的值（解 box 後），呼叫端的 `Full`／`Timeout`／`Disconnected`
//! 分支不必改寫。接收端另提供 `raw()` 給 `select!`／`Select` 使用；閘門通道從 `raw()` 收到值之後，必須呼叫
//! [`GatedReceiver::mark_received`] 歸還一個名額（mailbox 是唯一這樣用的地方）。

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{
    bounded, unbounded, Receiver, RecvError, RecvTimeoutError, SendError, SendTimeoutError, Sender, TryRecvError,
    TrySendError,
};

// ---------------------------------------------------------------------------------------------------------------
// M1：每格只放指標的有界通道
// ---------------------------------------------------------------------------------------------------------------

/// 有界通道的送出端：每格只放 `Box<T>`；方法與 crossbeam `Sender<T>` 同名同語意。
pub struct BoxSender<T>(Sender<Box<T>>);

/// 有界通道的接收端：收到的值已解 box。
pub struct BoxReceiver<T>(Receiver<Box<T>>);

/// 建立容量 `cap` 的有界通道（容量、FIFO 與滿載行為同 `crossbeam_channel::bounded(cap)`）。
pub fn box_bounded<T>(cap: usize) -> (BoxSender<T>, BoxReceiver<T>) {
    let (tx, rx) = bounded(cap);
    (BoxSender(tx), BoxReceiver(rx))
}

/// 建立無上限的通道（同 `crossbeam_channel::unbounded()`；元素同樣只放指標）。供原本就是無上限的內部通道使用
/// （reaper 事件、探測用 TX writer 的回饋、接收端已關閉的替代送出端）。
pub fn box_unbounded<T>() -> (BoxSender<T>, BoxReceiver<T>) {
    let (tx, rx) = unbounded();
    (BoxSender(tx), BoxReceiver(rx))
}

impl<T> Clone for BoxSender<T> {
    #[inline]
    fn clone(&self) -> Self {
        BoxSender(self.0.clone())
    }
}

impl<T> Clone for BoxReceiver<T> {
    #[inline]
    fn clone(&self) -> Self {
        BoxReceiver(self.0.clone())
    }
}

impl<T> fmt::Debug for BoxSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("BoxSender { .. }")
    }
}

impl<T> fmt::Debug for BoxReceiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("BoxReceiver { .. }")
    }
}

#[inline]
fn unbox_try_send<T>(e: TrySendError<Box<T>>) -> TrySendError<T> {
    match e {
        TrySendError::Full(b) => TrySendError::Full(*b),
        TrySendError::Disconnected(b) => TrySendError::Disconnected(*b),
    }
}

#[inline]
fn unbox_send_timeout<T>(e: SendTimeoutError<Box<T>>) -> SendTimeoutError<T> {
    match e {
        SendTimeoutError::Timeout(b) => SendTimeoutError::Timeout(*b),
        SendTimeoutError::Disconnected(b) => SendTimeoutError::Disconnected(*b),
    }
}

impl<T> BoxSender<T> {
    /// 讓多個 lane 的送出與回覆共用同一個 Select 期限。
    pub(crate) fn raw(&self) -> &Sender<Box<T>> {
        &self.0
    }

    #[inline]
    pub fn send(&self, msg: T) -> Result<(), SendError<T>> {
        self.0.send(Box::new(msg)).map_err(|SendError(b)| SendError(*b))
    }

    #[inline]
    pub fn try_send(&self, msg: T) -> Result<(), TrySendError<T>> {
        self.0.try_send(Box::new(msg)).map_err(unbox_try_send)
    }

    #[inline]
    pub fn send_timeout(&self, msg: T, timeout: Duration) -> Result<(), SendTimeoutError<T>> {
        self.0.send_timeout(Box::new(msg), timeout).map_err(unbox_send_timeout)
    }

    #[inline]
    pub fn send_deadline(&self, msg: T, deadline: Instant) -> Result<(), SendTimeoutError<T>> {
        self.0.send_deadline(Box::new(msg), deadline).map_err(unbox_send_timeout)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.0.is_full()
    }

    #[inline]
    pub fn capacity(&self) -> Option<usize> {
        self.0.capacity()
    }

    #[inline]
    pub fn same_channel(&self, other: &BoxSender<T>) -> bool {
        self.0.same_channel(&other.0)
    }
}

impl<T> BoxReceiver<T> {
    #[inline]
    pub fn recv(&self) -> Result<T, RecvError> {
        self.0.recv().map(|b| *b)
    }

    #[inline]
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        self.0.try_recv().map(|b| *b)
    }

    #[inline]
    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        self.0.recv_timeout(timeout).map(|b| *b)
    }

    #[inline]
    pub fn recv_deadline(&self, deadline: Instant) -> Result<T, RecvTimeoutError> {
        self.0.recv_deadline(deadline).map(|b| *b)
    }

    /// 不阻塞地取出目前所有的值。
    pub fn try_iter(&self) -> impl Iterator<Item = T> + '_ {
        self.0.try_iter().map(|b| *b)
    }

    /// 阻塞地依序取值，直到所有送出端關閉。
    pub fn iter(&self) -> impl Iterator<Item = T> + '_ {
        self.0.iter().map(|b| *b)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.0.is_full()
    }

    #[inline]
    pub fn capacity(&self) -> Option<usize> {
        self.0.capacity()
    }

    /// 底層 crossbeam 接收端（給 `select!`／`Select`；收到的是 `Box<T>`）。
    #[inline]
    pub fn raw(&self) -> &Receiver<Box<T>> {
        &self.0
    }
}

// ---------------------------------------------------------------------------------------------------------------
// M2：按需成長、上限不變的有界通道
// ---------------------------------------------------------------------------------------------------------------

/// 容量閘門：`count`＝已預留與已排入、尚未被取出的筆數；`count < cap` 才可預留。
///
/// 喚醒協定：等待中的送出端先在鎖內把 `waiters` 加一、再重試預留，失敗才 `wait`（釋放鎖）；接收端先把 `count`
/// 減一、再讀 `waiters`，大於零才拿鎖通知。兩邊都用 SeqCst：接收端的減一若發生在送出端重試之後，必然讀到
/// `waiters > 0`，而它要等送出端進入 `wait`（放開鎖）才拿得到鎖，通知不會遺失。
struct Gate {
    cap: usize,
    count: AtomicUsize,
    waiters: AtomicUsize,
    /// 存活中的 [`GatedReceiver`] 數；歸零即視為接收端關閉（與 crossbeam 一致：所有接收端都關閉才算）。
    receivers: AtomicUsize,
    lock: Mutex<()>,
    cond: Condvar,
}

impl Gate {
    #[inline]
    fn try_reserve(&self) -> bool {
        let mut cur = self.count.load(Ordering::SeqCst);
        loop {
            if cur >= self.cap {
                return false;
            }
            match self
                .count
                .compare_exchange_weak(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn unreserve(&self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
        if self.waiters.load(Ordering::SeqCst) > 0 {
            self.notify_waiters();
        }
    }

    #[cold]
    fn notify_waiters(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cond.notify_all();
    }

    #[inline]
    fn closed(&self) -> bool {
        self.receivers.load(Ordering::SeqCst) == 0
    }

    /// 等到可預留（回 `Ok(())`）、接收端全部關閉（`Err(true)`）或期限到（`Err(false)`）。`deadline=None` 不設期限。
    #[cold]
    fn wait_reserve(&self, deadline: Option<Instant>) -> Result<(), bool> {
        let mut guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.waiters.fetch_add(1, Ordering::SeqCst);
        let result = loop {
            if self.closed() {
                break Err(true);
            }
            if self.try_reserve() {
                break Ok(());
            }
            match deadline {
                None => guard = self.cond.wait(guard).unwrap_or_else(|e| e.into_inner()),
                Some(at) => {
                    let now = Instant::now();
                    if now >= at {
                        break Err(false);
                    }
                    guard = self
                        .cond
                        .wait_timeout(guard, at - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            }
        };
        self.waiters.fetch_sub(1, Ordering::SeqCst);
        drop(guard);
        result
    }
}

/// 按需成長的有界通道送出端；方法與 crossbeam `Sender<T>` 同名同語意。
pub struct GatedSender<T> {
    tx: Sender<T>,
    gate: Arc<Gate>,
}

/// 按需成長的有界通道接收端。
pub struct GatedReceiver<T> {
    rx: Receiver<T>,
    gate: Arc<Gate>,
}

/// 建立上限 `cap` 的按需成長通道。`cap` 必須大於 0（crossbeam 的 `bounded(0)` 是交會通道，語意不同）。
pub fn gated<T>(cap: usize) -> (GatedSender<T>, GatedReceiver<T>) {
    assert!(cap > 0, "gated 通道的容量必須大於 0");
    let (tx, rx) = unbounded();
    let gate = Arc::new(Gate {
        cap,
        count: AtomicUsize::new(0),
        waiters: AtomicUsize::new(0),
        receivers: AtomicUsize::new(1),
        lock: Mutex::new(()),
        cond: Condvar::new(),
    });
    (
        GatedSender {
            tx,
            gate: Arc::clone(&gate),
        },
        GatedReceiver { rx, gate },
    )
}

impl<T> Clone for GatedSender<T> {
    #[inline]
    fn clone(&self) -> Self {
        GatedSender {
            tx: self.tx.clone(),
            gate: Arc::clone(&self.gate),
        }
    }
}

impl<T> Clone for GatedReceiver<T> {
    #[inline]
    fn clone(&self) -> Self {
        self.gate.receivers.fetch_add(1, Ordering::SeqCst);
        GatedReceiver {
            rx: self.rx.clone(),
            gate: Arc::clone(&self.gate),
        }
    }
}

impl<T> Drop for GatedReceiver<T> {
    fn drop(&mut self) {
        if self.gate.receivers.fetch_sub(1, Ordering::SeqCst) == 1 {
            // 最後一個接收端：喚醒卡在滿載的送出端，讓它們回 Disconnected。
            self.gate.notify_waiters();
        }
    }
}

impl<T> fmt::Debug for GatedSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("GatedSender { .. }")
    }
}

impl<T> fmt::Debug for GatedReceiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("GatedReceiver { .. }")
    }
}

impl<T> GatedSender<T> {
    /// 已預留名額後排入；接收端已全部關閉時歸還名額並回傳原值。
    #[inline]
    fn push(&self, msg: T) -> Result<(), T> {
        match self.tx.send(msg) {
            Ok(()) => Ok(()),
            Err(SendError(msg)) => {
                self.gate.unreserve();
                Err(msg)
            }
        }
    }

    #[inline]
    pub fn try_send(&self, msg: T) -> Result<(), TrySendError<T>> {
        if self.gate.closed() {
            return Err(TrySendError::Disconnected(msg));
        }
        if !self.gate.try_reserve() {
            return Err(TrySendError::Full(msg));
        }
        self.push(msg).map_err(TrySendError::Disconnected)
    }

    pub fn send(&self, msg: T) -> Result<(), SendError<T>> {
        if self.gate.closed() {
            return Err(SendError(msg));
        }
        if !self.gate.try_reserve() && self.gate.wait_reserve(None).is_err() {
            return Err(SendError(msg));
        }
        self.push(msg).map_err(SendError)
    }

    pub fn send_timeout(&self, msg: T, timeout: Duration) -> Result<(), SendTimeoutError<T>> {
        match Instant::now().checked_add(timeout) {
            Some(deadline) => self.send_deadline(msg, deadline),
            None => self.send(msg).map_err(|SendError(m)| SendTimeoutError::Disconnected(m)),
        }
    }

    pub fn send_deadline(&self, msg: T, deadline: Instant) -> Result<(), SendTimeoutError<T>> {
        if self.gate.closed() {
            return Err(SendTimeoutError::Disconnected(msg));
        }
        if !self.gate.try_reserve() {
            match self.gate.wait_reserve(Some(deadline)) {
                Ok(()) => {}
                Err(true) => return Err(SendTimeoutError::Disconnected(msg)),
                Err(false) => return Err(SendTimeoutError::Timeout(msg)),
            }
        }
        self.push(msg).map_err(SendTimeoutError::Disconnected)
    }

    /// 只等名額、不帶值：等待期間要送的值留在呼叫端的共用狀態，讓別的執行緒仍可接手。`Err(true)` 表示接收端已全部關閉，
    /// `Err(false)` 表示期限到。
    pub(crate) fn reserve_timeout(&self, timeout: Duration) -> Result<Slot<'_, T>, bool> {
        if self.gate.closed() {
            return Err(true);
        }
        if !self.gate.try_reserve() {
            self.gate.wait_reserve(Instant::now().checked_add(timeout))?;
        }
        Ok(Slot(Some(self)))
    }

    /// 已排入（含已預留、尚未排入）的筆數。
    #[inline]
    pub fn len(&self) -> usize {
        self.gate.count.load(Ordering::SeqCst).min(self.gate.cap)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.gate.count.load(Ordering::SeqCst) >= self.gate.cap
    }

    #[inline]
    pub fn capacity(&self) -> Option<usize> {
        Some(self.gate.cap)
    }
}

/// [`GatedSender::reserve_timeout`] 取得的名額；沒有送出就 drop 時歸還，並喚醒其他等待者。
pub(crate) struct Slot<'a, T>(Option<&'a GatedSender<T>>);

impl<T> Slot<'_, T> {
    /// 使用名額排入；接收端已全部關閉時回傳原值。
    pub(crate) fn send(mut self, msg: T) -> Result<(), T> {
        match self.0.take() {
            Some(sender) => sender.push(msg),
            None => Err(msg),
        }
    }
}

impl<T> Drop for Slot<'_, T> {
    fn drop(&mut self) {
        if let Some(sender) = self.0 {
            sender.gate.unreserve();
        }
    }
}

impl<T> GatedReceiver<T> {
    #[inline]
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let msg = self.rx.try_recv()?;
        self.gate.unreserve();
        Ok(msg)
    }

    #[inline]
    pub fn recv(&self) -> Result<T, RecvError> {
        let msg = self.rx.recv()?;
        self.gate.unreserve();
        Ok(msg)
    }

    #[inline]
    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        let msg = self.rx.recv_timeout(timeout)?;
        self.gate.unreserve();
        Ok(msg)
    }

    /// 不阻塞地取出目前所有的值（每取一筆歸還一個名額）。
    pub fn try_iter(&self) -> impl Iterator<Item = T> + '_ {
        std::iter::from_fn(move || self.try_recv().ok())
    }

    /// 阻塞地依序取值（每取一筆歸還一個名額），直到所有送出端關閉。
    pub fn iter(&self) -> impl Iterator<Item = T> + '_ {
        std::iter::from_fn(move || self.recv().ok())
    }

    /// 已排入、尚未取出的筆數。
    #[inline]
    pub fn len(&self) -> usize {
        self.rx.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rx.is_empty()
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.gate.count.load(Ordering::SeqCst) >= self.gate.cap
    }

    #[inline]
    pub fn capacity(&self) -> Option<usize> {
        Some(self.gate.cap)
    }

    /// 底層 crossbeam 接收端（給 `select!`／`Select`）。從這裡收到值之後必須呼叫 [`GatedReceiver::mark_received`]。
    #[inline]
    pub fn raw(&self) -> &Receiver<T> {
        &self.rx
    }

    /// 經 [`GatedReceiver::raw`] 收到一筆值之後歸還它的名額。
    #[inline]
    pub fn mark_received(&self) {
        self.gate.unreserve();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 預留的名額：送出時照常排入；放棄時歸還並喚醒正在等名額的送出端；滿載與接收端關閉照原本的方式回報。
    #[test]
    fn reserved_slot_is_used_or_returned() {
        let (tx, rx) = gated::<u8>(1);
        let slot = tx.reserve_timeout(Duration::ZERO).ok().expect("有空位");
        assert!(matches!(tx.try_send(9), Err(TrySendError::Full(9))), "名額已被預留");
        assert!(matches!(tx.reserve_timeout(Duration::ZERO), Err(false)));
        let other = tx.clone();
        let waiter = std::thread::spawn(move || other.send(1));
        drop(slot);
        waiter.join().unwrap().unwrap();
        assert_eq!(rx.recv(), Ok(1));
        assert_eq!(tx.reserve_timeout(Duration::ZERO).ok().expect("有空位").send(2), Ok(()));
        assert_eq!(rx.try_recv(), Ok(2));
        let slot = tx.reserve_timeout(Duration::ZERO).ok().expect("有空位");
        drop(rx);
        assert_eq!(slot.send(3), Err(3));
        assert!(matches!(tx.reserve_timeout(Duration::ZERO), Err(true)));
        assert_eq!(tx.len(), 0, "名額全部歸還");
    }

    /// M2 閘門：多個送出端併發時排入的筆數不超過上限；每筆取出（含經 `raw()`＋`mark_received`）恰好歸還一個名額；
    /// 每個送出端的值依送出順序到達；全部取完後計數歸零。
    #[test]
    fn gated_concurrent_senders_never_exceed_cap_and_release_exactly_once() {
        const CAP: usize = 8;
        const PER: u64 = 5_000;
        let (tx, rx) = gated::<(u64, u64)>(CAP);
        let producers: Vec<_> = (0..4u64)
            .map(|p| {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    for i in 0..PER {
                        let mut msg = (p, i);
                        loop {
                            match if i % 2 == 0 {
                                tx.try_send(msg).map_err(|e| match e {
                                    TrySendError::Full(m) => m,
                                    TrySendError::Disconnected(_) => panic!("接收端仍在"),
                                })
                            } else {
                                tx.send_timeout(msg, Duration::from_millis(5)).map_err(|e| match e {
                                    SendTimeoutError::Timeout(m) => m,
                                    SendTimeoutError::Disconnected(_) => panic!("接收端仍在"),
                                })
                            } {
                                Ok(()) => break,
                                Err(m) => msg = m,
                            }
                        }
                    }
                })
            })
            .collect();
        drop(tx);
        let mut next = [0u64; 4];
        let mut received = 0u64;
        let mut max_len = 0usize;
        let mut toggle = false;
        while received < 4 * PER {
            max_len = max_len.max(rx.len());
            toggle = !toggle;
            let got = if toggle {
                rx.recv_timeout(Duration::from_secs(5)).ok()
            } else {
                let msg = rx.raw().recv_timeout(Duration::from_secs(5)).ok();
                if msg.is_some() {
                    rx.mark_received();
                }
                msg
            };
            let (p, i) = got.expect("送出端仍在送");
            assert_eq!(i, next[p as usize], "送出端 {p} 的值應依序到達");
            next[p as usize] += 1;
            received += 1;
        }
        for h in producers {
            h.join().unwrap();
        }
        assert!(max_len <= CAP, "排入筆數 {max_len} 超過上限 {CAP}");
        assert_eq!(rx.gate.count.load(Ordering::SeqCst), 0, "全部取完後名額應全數歸還");
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
    }

    /// M2 閘門：送出端全部關閉後接收端仍可取完已排入的值，再回 Disconnected（與 crossbeam 相同）。
    #[test]
    fn gated_receiver_drains_after_senders_drop() {
        let (tx, rx) = gated::<u32>(4);
        for i in 0..4 {
            tx.try_send(i).unwrap();
        }
        drop(tx);
        let got: Vec<u32> = rx.try_iter().collect();
        assert_eq!(got, [0, 1, 2, 3]);
        assert!(matches!(rx.recv(), Err(RecvError)));
    }

    /// M1：無上限版本與 crossbeam `unbounded()` 相同——永不回 Full；接收端關閉後回 Disconnected 並帶回原值。
    #[test]
    fn box_unbounded_never_full_and_returns_value_on_disconnect() {
        let (tx, rx) = box_unbounded::<u32>();
        for i in 0..10_000 {
            tx.try_send(i).unwrap();
        }
        assert_eq!(rx.len(), 10_000);
        drop(rx);
        assert!(matches!(tx.try_send(7), Err(TrySendError::Disconnected(7))));
        assert!(matches!(tx.send(8), Err(SendError(8))));
    }
}
