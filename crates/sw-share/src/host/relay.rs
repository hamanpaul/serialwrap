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
    time::Duration,
};

/// 每次有人連入時才解析目前的 daemon console；沒有可用端點回 `None`。
pub type Upstream = Arc<dyn Fn() -> Option<SocketAddr> + Send + Sync>;
/// 每條連線的兩端；停止時用來喚醒阻塞中的複製。
type Open = Mutex<BTreeMap<u64, [TcpStream; 2]>>;
const MAX_PEERS: usize = 8;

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
        let sockets = {
            let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
            self.run.store(false, Ordering::SeqCst);
            std::mem::take(&mut *open)
        };
        for socket in sockets.values().flatten() {
            let _ = socket.shutdown(Shutdown::Both);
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
    client.set_nonblocking(false)?;
    // 沒有上游時直接關閉，不讀取也不保留使用者已經輸入的按鍵。
    let Some(address) = upstream() else {
        return client.shutdown(Shutdown::Both);
    };
    let board = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    for socket in [&client, &board] {
        let _ = socket.set_nodelay(true);
        socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    }
    let (from_client, to_board) = (client.try_clone()?, board.try_clone()?);
    {
        let mut open = open.lock().unwrap_or_else(|e| e.into_inner());
        if !run.load(Ordering::SeqCst) {
            return Ok(());
        }
        open.insert(id, [client.try_clone()?, board.try_clone()?]);
    }
    let up = thread::spawn(move || copy(from_client, to_board));
    copy(board, client);
    let _ = up.join();
    open.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    Ok(())
}
/// 原樣複製到任一端結束，然後關閉兩端，另一方向的複製也會隨之結束。
fn copy(mut from: TcpStream, mut to: TcpStream) {
    let mut buf = [0; 8192];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
}
