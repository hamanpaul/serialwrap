//! 假板子：會回顯、會計算、有提示字元的 shell。Linux 接在 PTY，原生 Windows 接在 com0com 的另一端。
//!
//! `sum 17 25` 回 `total=42`：答案不出現在命令裡，所以只看到回顯不會被當成板子真的執行過。
#![allow(dead_code)]
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::Duration,
};
use sw_pal::{console_pty::{ConsoleTransportFactory, NativeConsoleFactory}, traits::*, ConsoleKind};

pub const PROMPT: &str = "root@board:~# ";

pub struct Board {
    /// daemon 要開啟的位置：PTY 路徑，或 COM 名稱。
    pub port: String,
    seen: Arc<Mutex<Vec<u8>>>,
    quit: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
fn answer(line: &str) -> String {
    let words: Vec<_> = line.split_whitespace().collect();
    match words[..] {
        [] => String::new(),
        ["echo", ..] => format!("{}\r\n", words[1..].join(" ")),
        ["sum", a, b] => format!("total={}\r\n", a.parse::<u64>().unwrap_or(0) + b.parse::<u64>().unwrap_or(0)),
        [name, ..] => format!("sh: {name}: not found\r\n"),
    }
}
impl Board {
    fn run(port: String, mut io: impl FnMut(&mut [u8], &[u8]) -> usize + Send + 'static) -> Self {
        let (seen, quit) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
        let (log, stop) = (seen.clone(), quit.clone());
        let worker = std::thread::spawn(move || {
            let (mut buf, mut line, mut out, mut last) = ([0; 512], Vec::new(), Vec::new(), 0);
            while !stop.load(Ordering::SeqCst) {
                let n = io(&mut buf, &out);
                out.clear();
                log.lock().unwrap().extend_from_slice(&buf[..n]);
                for &b in &buf[..n] {
                    match b {
                        b'\n' if last == b'\r' => {}
                        b'\r' | b'\n' => {
                            out.extend_from_slice(b"\r\n");
                            out.extend_from_slice(answer(&String::from_utf8_lossy(&line)).as_bytes());
                            out.extend_from_slice(PROMPT.as_bytes());
                            line.clear();
                        }
                        b => {
                            line.push(b);
                            out.push(b);
                        }
                    }
                    last = b;
                }
            }
        });
        Self { port, seen, quit, worker: Some(worker) }
    }
    pub fn on_pty() -> Self {
        let pair = NativeConsoleFactory::new(ConsoleKind::Pty).create_pty().unwrap();
        // 本行程不留 slave：否則 daemon 會看到埠仍被別人占用。
        drop(pair.slave_keepalive);
        let mut master = pair.master;
        Self::run(pair.slave_path, move |buf, out| {
            let mut left = out;
            while !left.is_empty() {
                match master.try_write(left) {
                    Ok(n) => left = &left[n..],
                    Err(_) => break,
                }
            }
            match master.read(buf, Some(Duration::from_millis(20))) {
                Ok(ReadOutcome::Data(n)) => n,
                // 還沒有人開啟 slave 時一直是 EOF。
                Ok(ReadOutcome::Eof) | Err(_) => {
                    std::thread::sleep(Duration::from_millis(10));
                    0
                }
                Ok(_) => 0,
            }
        })
    }
    /// 接在真正序列埠（com0com 的另一端）上。
    pub fn on_com(com: &str) -> Self {
        let config = SerialConfig::from_uart_profile(115200, 8, "N", 1, "none", false);
        let handle = sw_pal::native().serial.open_exclusive(&DevicePath(com.into()), &config).unwrap_or_else(|e| panic!("開啟 {com} 失敗：{e:?}"));
        let (mut reader, mut writer, waker, close) = handle.split();
        let cancel = CancelToken::new(waker);
        // 執行緒結束時一併放掉 reader、writer 與關閉憑證，埠即釋放。
        let _held = close;
        Self::run(com.into(), move |buf, out| {
            let _ = &_held;
            if !out.is_empty() {
                let _ = writer.write(out, &cancel);
            }
            match reader.read(buf, Some(Duration::from_millis(20))) {
                Ok(ReadOutcome::Data(n)) => n,
                _ => 0,
            }
        })
    }
    /// 板子收到的全部內容。
    pub fn received(&self) -> String {
        String::from_utf8_lossy(&self.seen.lock().unwrap()).into_owned()
    }
    /// 板子實際執行過幾次這個命令。
    pub fn ran(&self, command: &str) -> usize {
        self.received().split(['\r', '\n']).filter(|line| *line == command).count()
    }
}
impl Drop for Board {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
