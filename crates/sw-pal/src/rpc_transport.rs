//! RPC transport 實作放在 `posix`／`windows` 子模組，依目標平台擇一編譯。
//! P5-T17：server 端 listener 放在 `listener_posix`（AF_UNIX＋TCP loopback）／`listener_windows`（TCP loopback）。
#[cfg(unix)]
mod listener_posix;
#[cfg(windows)]
mod listener_windows;
#[cfg(unix)]
pub mod posix;
#[cfg(windows)]
pub mod windows;

#[cfg(feature = "test-fakes")]
pub mod test_hooks;
mod wake;
pub use wake::RpcWake;

use crate::traits::{PalError, PalErrorKind, PalResult};
use std::time::Duration;

/// RPC server 僅允許的 bind host（`sw_core/constants.py::LOOPBACK_TCP_HOSTS`；sw-pal 不依賴 sw-proto，故於此重述）。
pub const LOOPBACK_TCP_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

/// 伺服端 send 的短輪詢逾時：只讓寫迴圈定期醒來檢查停止旗標，不是放棄條件（審查 F06、S3）。平時寫入無期限
/// （Python `writer.drain()` 無逾時）；stop 後的總期限（停止時刻 + 2 s）由 sw-daemon framing 自行計算。
/// - POSIX：設 `SO_SNDTIMEO = 100 ms`，逾時為 EAGAIN（不改 socket 狀態，`SEND_TIMEOUT_RETRYABLE=true`）。
/// - Windows：accepted socket 維持 non-blocking、不設 `SO_SNDTIMEO`（避免 Winsock 逾時後 socket 狀態未定義，
///   審查 F102），改以 `WSAPoll(POLLWRNORM, 100 ms)` 短輪詢並於到期時回傳 `ErrorKind::WouldBlock`；
///   `SEND_TIMEOUT_RETRYABLE` 仍維持 `false`，防呆任何直接回傳 `TimedOut` 的 Winsock 路徑不重送。
pub(crate) const SERVER_WRITE_TIMEOUT: Duration = Duration::from_millis(100);

/// 非阻塞伺服端寫入的最小接點，讓「送一次 → 等待 → 交回上層」流程可注入替身驗證（V053-f6e4bdf-1）。
#[cfg(any(windows, test))]
pub(crate) trait NonBlockingWrite {
    /// 嘗試非阻塞送出一次；緩衝已滿回 `WouldBlock`。
    fn try_send(&mut self, buf: &[u8]) -> std::io::Result<usize>;
    /// 等待可寫最多 `timeout`：`Ok(true)` 為已可寫、`Ok(false)` 為等待逾時；對端斷線或 socket 錯誤回 `Err`。
    fn wait_writable(&mut self, timeout: Duration) -> std::io::Result<bool>;
}

/// Windows 伺服端寫入流程（S1／S3／R2）：先送一次；緩衝已滿時等待可寫（最多 [`SERVER_WRITE_TIMEOUT`]），
/// 之後**不論已可寫或等待逾時**一律回 `WouldBlock` 交回 framing，由 framing 先重查停止總期限再決定是否再送；
/// 若在此直接再送，輪詢醒來時已越過期限仍會多送一次（V053-04c1eff-1）。
/// 因此期限內已在寫出者最壞約「停止時刻 + 2 s + 至多一次 100 ms 輪詢」（約 2.1 s），
/// 期限已過後才進入寫出的回應亦最多只做一次寫入嘗試（最多一次 100 ms 輪詢，R1／R2），無停止要求時 framing 立即重試，不截斷（S4）。
#[cfg(any(windows, test))]
pub(crate) fn write_once_then_hand_back<W: NonBlockingWrite + ?Sized>(
    io: &mut W,
    buf: &[u8],
) -> std::io::Result<usize> {
    use std::io::ErrorKind;
    if buf.is_empty() {
        return Ok(0);
    }
    loop {
        match io.try_send(buf) {
            Ok(n) => return Ok(n),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => return Err(error),
        }
    }
    io.wait_writable(SERVER_WRITE_TIMEOUT)?;
    Err(std::io::Error::from(ErrorKind::WouldBlock))
}

/// send 逾時（`ErrorKind::TimedOut`）後可否在同一 socket 重試：POSIX `SO_SNDTIMEO` 逾時為 EAGAIN、不改 socket 狀態；
/// Winsock 逾時後 socket 狀態未定義、不得再用（審查 F102）。framing 只在本值為 true 時把 `TimedOut` 當短輪詢
/// （Windows 改以 non-blocking＋`WSAPoll` 回 `WouldBlock`，不經 `TimedOut`）。
#[cfg(unix)]
pub const SEND_TIMEOUT_RETRYABLE: bool = true;
#[cfg(windows)]
pub const SEND_TIMEOUT_RETRYABLE: bool = false;

/// 原生 RPC listener 工廠（arch §4.6；P5-T17 交付 POSIX AF_UNIX／Windows loopback TCP）。
pub struct NativeRpcListenerFactory;

impl crate::traits::RpcListenerFactory for NativeRpcListenerFactory {
    fn bind(
        &self,
        ep: &crate::traits::EndpointSpec,
        opts: &crate::traits::ListenOptions,
    ) -> crate::traits::PalResult<Box<dyn crate::traits::RpcListener>> {
        #[cfg(unix)]
        {
            listener_posix::bind(ep, opts)
        }
        #[cfg(windows)]
        {
            listener_windows::bind(ep, opts)
        }
    }
}

/// 測試保留 OS 配發的動態埠，直接交給正式 RPC 後端，避免放掉再綁定的競態。
#[cfg(feature = "test-fakes")]
pub fn from_bound_tcp_for_test(listener: std::net::TcpListener) -> PalResult<Box<dyn crate::traits::RpcListener>> {
    #[cfg(unix)]
    { listener_posix::from_bound_tcp(listener) }
    #[cfg(windows)]
    { listener_windows::from_bound_tcp(listener) }
}

/// 以目前平台的 RPC listener 暫時探測 loopback TCP 位址與埠是否可 bind。
/// 成功時立即關閉 listener；此探測不啟動 RPC accept loop。
pub fn probe_loopback_tcp_bind(
    factory: &dyn crate::traits::RpcListenerFactory,
    host: &str,
    port: u16,
) -> bool {
    use crate::traits::{EndpointSpec, ListenOptions};

    if check_loopback_host(host).is_err() {
        return false;
    }
    let endpoint = EndpointSpec::Tcp {
        host: host.to_string(),
        port,
    };
    let options = ListenOptions {
        mode: 0,
        group: None,
        ensure_dir_mode: None,
    };
    match factory.bind(&endpoint, &options) {
        Ok(listener) => {
            listener.close();
            true
        }
        Err(_) => false,
    }
}

/// 以原生 RPC listener 探測 loopback TCP bind；非 Windows host 只提供模擬成功值。
pub fn native_loopback_tcp_bind_available(host: &str, port: u16) -> bool {
    #[cfg(windows)]
    {
        probe_loopback_tcp_bind(&NativeRpcListenerFactory, host, port)
    }
    #[cfg(not(windows))]
    {
        let _ = (host, port);
        true
    }
}

/// 判斷 TCP 主機是否為 loopback（支援 IPv4 127.0.0.0/8、IPv6 ::1 與 localhost）。
pub fn is_loopback_host(host: &str) -> bool {
    let clean = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    clean.eq_ignore_ascii_case("localhost")
        || clean
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|addr| addr.is_loopback())
        || clean
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|addr| addr.is_loopback())
}

/// 檢查 TCP bind host 是否為 loopback；訊息逐字照 `sw_core/rpc_win.py::_parse_tcp`（Python `ValueError`）。
pub(crate) fn check_loopback_host(host: &str) -> PalResult<()> {
    if is_loopback_host(host) {
        return Ok(());
    }
    Err(PalError::plain(
        PalErrorKind::InvalidInput,
        format!(
            "RPC server 僅允許 loopback 位址（127.0.0.1/localhost/::1），拒絕 {} 避免遠端暴露（RPC 無認證，非 loopback 會讓遠端呼叫所有命令）",
            py_repr_str(host)
        ),
    ))
}

/// Python `repr(str)`：預設單引號；含 `'` 且不含 `"` 時改用雙引號；跳脫反斜線與不可列印 ASCII 控制字元。
fn py_repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// 有界等待的剩餘毫秒數（poll 用；上限 i32::MAX）。
pub(crate) fn timeout_ms(d: Duration) -> i32 {
    d.as_millis().min(i32::MAX as u128) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    /// 可編排的非阻塞寫入替身：記錄 send／wait 次數與等待逾時參數。
    struct ScriptedWriter {
        sends: Vec<std::io::Result<usize>>,
        wait: Option<std::io::Result<bool>>,
        send_calls: usize,
        wait_calls: usize,
        wait_timeouts: Vec<Duration>,
    }

    impl ScriptedWriter {
        fn new(sends: Vec<std::io::Result<usize>>, wait: Option<std::io::Result<bool>>) -> Self {
            Self { sends, wait, send_calls: 0, wait_calls: 0, wait_timeouts: Vec::new() }
        }
    }

    impl NonBlockingWrite for ScriptedWriter {
        fn try_send(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            self.send_calls += 1;
            assert!(!self.sends.is_empty(), "替身 send 腳本耗盡：不得有未預期的再次送出（第 {} 次）", self.send_calls);
            self.sends.remove(0)
        }
        fn wait_writable(&mut self, timeout: Duration) -> std::io::Result<bool> {
            self.wait_calls += 1;
            self.wait_timeouts.push(timeout);
            self.wait.take().expect("未預期的等待")
        }
    }

    #[test]
    fn write_hand_back_returns_would_block_after_writable_without_second_send() {
        // 第一次 WouldBlock、等待回「已可寫」：只送一次，交回 WouldBlock，不得因可寫而再送。
        let mut w = ScriptedWriter::new(vec![Err(Error::from(ErrorKind::WouldBlock))], Some(Ok(true)));
        let result = write_once_then_hand_back(&mut w, b"MARK");
        assert_eq!(result.as_ref().err().map(Error::kind), Some(ErrorKind::WouldBlock), "{result:?}");
        assert_eq!(w.send_calls, 1, "可寫後不得在 PAL 內再送一次");
        assert_eq!(w.wait_calls, 1);
        assert_eq!(w.wait_timeouts, vec![SERVER_WRITE_TIMEOUT]);
    }

    #[test]
    fn write_hand_back_returns_would_block_when_wait_times_out() {
        // 等待逾時另立：同樣只送一次並交回 WouldBlock。
        let mut w = ScriptedWriter::new(vec![Err(Error::from(ErrorKind::WouldBlock))], Some(Ok(false)));
        let result = write_once_then_hand_back(&mut w, b"MARK");
        assert_eq!(result.as_ref().err().map(Error::kind), Some(ErrorKind::WouldBlock), "{result:?}");
        assert_eq!((w.send_calls, w.wait_calls), (1, 1));
        assert_eq!(w.wait_timeouts, vec![SERVER_WRITE_TIMEOUT]);
    }

    #[test]
    fn write_hand_back_fast_path_never_waits() {
        let mut w = ScriptedWriter::new(vec![Ok(4)], None);
        assert_eq!(write_once_then_hand_back(&mut w, b"MARK").unwrap(), 4);
        assert_eq!((w.send_calls, w.wait_calls), (1, 0), "緩衝有空位時零等待（S4 吞吐）");
        let mut empty = ScriptedWriter::new(vec![], None);
        assert_eq!(write_once_then_hand_back(&mut empty, b"").unwrap(), 0);
        assert_eq!(empty.send_calls, 0);
    }

    #[test]
    fn write_hand_back_retries_interrupted_and_propagates_errors() {
        let mut w = ScriptedWriter::new(vec![Err(Error::from(ErrorKind::Interrupted)), Ok(2)], None);
        assert_eq!(write_once_then_hand_back(&mut w, b"MARK").unwrap(), 2);
        assert_eq!((w.send_calls, w.wait_calls), (2, 0));
        // 非 WouldBlock 錯誤原樣回報、不等待。
        let mut broken = ScriptedWriter::new(vec![Err(Error::from(ErrorKind::BrokenPipe))], None);
        assert_eq!(write_once_then_hand_back(&mut broken, b"MARK").unwrap_err().kind(), ErrorKind::BrokenPipe);
        assert_eq!(broken.wait_calls, 0);
        // 等待中對端斷線：回錯誤，不得改回 WouldBlock 形成忙迴圈。
        let mut hup = ScriptedWriter::new(
            vec![Err(Error::from(ErrorKind::WouldBlock))],
            Some(Err(Error::from(ErrorKind::ConnectionReset))),
        );
        assert_eq!(write_once_then_hand_back(&mut hup, b"MARK").unwrap_err().kind(), ErrorKind::ConnectionReset);
        assert_eq!(hup.send_calls, 1);
    }

    #[test]
    fn py_repr_matches_python() {
        assert_eq!(py_repr_str("0.0.0.0"), "'0.0.0.0'");
        assert_eq!(py_repr_str("a'b"), "\"a'b\"");
        assert_eq!(py_repr_str("a'\"b"), "'a\\'\"b'");
        assert_eq!(py_repr_str("a\\b"), "'a\\\\b'");
        assert_eq!(py_repr_str("a\nb\rc\td\x00\x7f"), "'a\\nb\\rc\\td\\x00\\x7f'");
    }

    #[test]
    fn probe_loopback_tcp_bind_handles_valid_non_loopback_and_bind_error() {
        struct FailingFactory;
        impl crate::traits::RpcListenerFactory for FailingFactory {
            fn bind(
                &self,
                _ep: &crate::traits::EndpointSpec,
                _opts: &crate::traits::ListenOptions,
            ) -> PalResult<Box<dyn crate::traits::RpcListener>> {
                Err(PalError::plain(PalErrorKind::AddrInUse, "in use"))
            }
        }

        assert!(!probe_loopback_tcp_bind(&NativeRpcListenerFactory, "192.0.2.1", 0));
        assert!(!probe_loopback_tcp_bind(&FailingFactory, "127.0.0.1", 0));
        assert!(probe_loopback_tcp_bind(&NativeRpcListenerFactory, "127.0.0.1", 0));
        assert!(native_loopback_tcp_bind_available("127.0.0.1", 0));
    }
}
