//! 固定本機 Telnet 入口：同一次分享只綁一次 `127.0.0.1`，每次連入才接到當下的 daemon console。
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use sw_pal::{
    share_host::{Interest, SocketWaiter},
    IoWaker,
};

/// 每次有人連入時才解析目前的 daemon console；沒有可用端點回 `None`。
pub type Upstream = Arc<dyn Fn() -> Option<SocketAddr> + Send + Sync>;
/// 停止時用來喚醒各條連線。
type Open = Mutex<BTreeMap<u64, Arc<dyn IoWaker>>>;
const MAX_PEERS: usize = 8;
/// 任一方結束之後，另一方向最多再轉送這段時間。
const CLOSING: Duration = Duration::from_secs(5);
/// 要求停止之後，已到達的內容最多再送這段時間。
const STOPPING: Duration = Duration::from_secs(2);
/// 停止後這段時間都沒有新內容，就是已到達的都送完了。
const QUIET: Duration = Duration::from_millis(100);
/// 對方不收資料時最多等這段時間。
const STALLED: Duration = Duration::from_secs(5);
/// 送完最後的輸出之後，等終端自己關閉的時間。
const LINGER: Duration = Duration::from_millis(500);

pub struct Relay {
    address: SocketAddr,
    run: Arc<AtomicBool>,
    open: Arc<Open>,
    worker: Option<JoinHandle<()>>,
}
impl Relay {
    pub fn start(preferred: Option<u16>, upstream: Upstream) -> io::Result<Self> {
        let listener = match preferred.map(sw_pal::share_host::bind_loopback) {
            Some(Ok(listener)) => listener,
            _ => sw_pal::share_host::bind_loopback(0)?,
        };
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let run = Arc::new(AtomicBool::new(true));
        let open = Arc::new(Open::default());
        let (running, sockets) = (run.clone(), open.clone());
        let worker = thread::spawn(move || accept(listener, running, sockets, upstream));
        Ok(Self { address, run, open, worker: Some(worker) })
    }
    pub fn address(&self) -> SocketAddr {
        self.address
    }
    pub fn stop(&mut self) {
        // 與登錄共用同一把鎖：之後才接上的連線會看到停止並自行關閉。
        let wakers = {
            let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
            self.run.store(false, Ordering::SeqCst);
            std::mem::take(&mut *open)
        };
        for waker in wakers.values() {
            waker.wake();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Drop for Relay {
    fn drop(&mut self) {
        self.stop();
    }
}
fn accept(listener: TcpListener, run: Arc<AtomicBool>, open: Arc<Open>, upstream: Upstream) {
    let mut peers: Vec<JoinHandle<()>> = Vec::new();
    let mut id = 0;
    while run.load(Ordering::SeqCst) {
        peers.retain(|p| !p.is_finished());
        match listener.accept() {
            Ok((client, _)) if peers.len() < MAX_PEERS => {
                id += 1;
                let (run, open, upstream) = (run.clone(), open.clone(), upstream.clone());
                peers.push(thread::spawn(move || {
                    let _ = serve(id, client, &run, &open, &upstream);
                }));
            }
            Ok((client, _)) => {
                let _ = client.shutdown(Shutdown::Both);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(20)),
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
    // 先關閉入口，再等既有連線結束。
    drop(listener);
    for peer in peers {
        let _ = peer.join();
    }
}
fn serve(id: u64, client: TcpStream, run: &AtomicBool, open: &Open, upstream: &Upstream) -> io::Result<()> {
    // 沒有上游時直接關閉，不讀取也不保留使用者已經輸入的按鍵。
    let Some(address) = upstream() else {
        return client.shutdown(Shutdown::Both);
    };
    let board = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    for socket in [&client, &board] {
        let _ = socket.set_nodelay(true);
        socket.set_nonblocking(true)?;
    }
    let waiter = SocketWaiter::new()?;
    {
        let mut open = open.lock().unwrap_or_else(|e| e.into_inner());
        if !run.load(Ordering::SeqCst) {
            return Ok(());
        }
        open.insert(id, waiter.waker());
    }
    pump(&client, &board, &waiter, run);
    open.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    Ok(())
}
fn later(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
}
/// 一個方向的轉送；最多只暫存一次讀到的內容。
struct Lane {
    buf: Box<[u8]>,
    /// 還沒交出去的範圍。
    left: std::ops::Range<usize>,
    /// 最近一次有進展的時間。
    moved: Instant,
    /// 來源已結束，不會再有內容。
    ended: bool,
    /// 對方已經不收；之後讀到的都丟棄，只等來源結束。
    refused: bool,
    /// 內容都已交出，並已告訴對方不會再有。
    closed: bool,
}
impl Lane {
    fn new() -> Self {
        Self { buf: vec![0; 8192].into(), left: 0..0, moved: Instant::now(), ended: false, refused: false, closed: false }
    }
    fn reads(&self) -> bool {
        self.left.is_empty() && !self.ended
    }
    fn writes(&self) -> bool {
        !self.left.is_empty()
    }
    /// 不再送出：丟棄手上的內容，之後讀到的也都丟棄。
    fn refuse(&mut self) {
        (self.refused, self.left) = (true, 0..0);
    }
    /// 讀一次，不等待；回傳有沒有進展。
    fn fill(&mut self, mut from: &TcpStream) -> bool {
        if !self.reads() {
            return false;
        }
        match from.read(&mut self.buf) {
            Err(e) if later(&e) => return false,
            Ok(n) if n > 0 => self.left = if self.refused { 0..0 } else { 0..n },
            _ => {
                self.ended = true;
                return false;
            }
        }
        self.moved = Instant::now();
        true
    }
    /// 盡量送出，不等待；回傳有沒有進展。
    fn send(&mut self, mut to: &TcpStream) -> bool {
        let mut moved = false;
        while self.writes() {
            match to.write(&self.buf[self.left.clone()]) {
                Err(e) if later(&e) => break,
                Ok(n) if n > 0 => self.left.start += n,
                _ => self.refuse(),
            }
            moved = true;
        }
        if self.ended && !self.closed && !self.writes() {
            let _ = to.shutdown(Shutdown::Write);
            self.closed = true;
            moved = true;
        }
        if moved {
            self.moved = Instant::now();
        }
        moved
    }
}
/// 雙向原樣轉送，直到兩邊都結束、要求停止或到達期限。
///
/// 不靠 `shutdown` 叫醒誰，也不靠讀取逾時輪詢（見 [`SocketWaiter`]）；沒有內容時一直睡著。
/// 一方結束只關閉對應的方向，另一方向還在路上的內容照送。停止之後只送板子的輸出，終端的輸入一律丟棄。
fn pump(client: &TcpStream, board: &TcpStream, waiter: &SocketWaiter, run: &AtomicBool) {
    let (mut up, mut down) = (Lane::new(), Lane::new());
    let mut limit: Option<Instant> = None;
    let (mut stopping, mut ready) = (false, false);
    loop {
        let mut moved = up.fill(client) | down.fill(board);
        // 一定要在讀完終端之後、送往板子之前看：停止之後才輸入的內容讀得到時，這裡必定已看得到停止。
        if !stopping && !run.load(Ordering::SeqCst) {
            stopping = true;
            let at = Instant::now() + STOPPING;
            limit = Some(limit.map_or(at, |limit| limit.min(at)));
            // 只丟棄輸入，先不告訴板子那一端：daemon 可能因此關閉連線，還沒轉送的輸出就沒了。
            up.refuse();
        }
        moved |= up.send(board) | down.send(client);
        if up.closed && down.closed {
            return;
        }
        let now = Instant::now();
        if limit.is_none() && [&up, &down].iter().any(|lane| lane.ended || lane.refused) {
            limit = Some(now + CLOSING);
        }
        let busy = up.writes() || down.writes();
        let stalled = [&up, &down].iter().filter(|lane| lane.writes()).map(|lane| lane.moved + STALLED).min();
        let quiet = (stopping && !busy).then(|| now + QUIET);
        let next = [limit, stalled].into_iter().flatten().min();
        if next.is_some_and(|at| now >= at) {
            break;
        }
        if moved {
            continue;
        }
        if ready {
            // 說是就緒卻沒有進展（例如對方已關閉、我方只等可寫）；隔一下再試，不空轉。
            thread::sleep(Duration::from_millis(20));
        }
        let sockets = [Interest { socket: client, read: up.reads(), write: down.writes() }, Interest { socket: board, read: down.reads(), write: up.writes() }];
        let wait = [next, quiet].into_iter().flatten().min().map(|at| at.saturating_duration_since(now));
        let Ok(woken) = waiter.wait(&sockets, wait) else { break };
        ready = woken;
        if !ready && quiet.is_some_and(|at| Instant::now() >= at) {
            break;
        }
    }
    for socket in [client, board] {
        let _ = socket.shutdown(Shutdown::Write);
    }
    // 還有沒讀的輸入就關閉，連線會被重置，終端可能連帶失去還沒讀的輸出；先收到它結束為止。
    let end = Instant::now() + LINGER;
    up.refuse();
    while !up.ended && Instant::now() < end {
        if !up.fill(client) && !up.ended {
            let left = end.saturating_duration_since(Instant::now());
            if waiter.wait(&[Interest { socket: client, read: true, write: false }], Some(left)).is_err() {
                break;
            }
        }
    }
}
