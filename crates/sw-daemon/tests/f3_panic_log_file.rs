//! V053-bbf36f6-3（F3，FR-io-03 端到端）：op 執行緒 panic 時，產品的 panic hook 與 op 結算警告兩條路徑都經
//! 真的 `FileSink` 落檔；以標記字串核對整個記錄檔不含 panic 本文，本文只出現在 stderr。
//!
//! panic hook、記錄檔 sink、stderr 寫入端與 rig 的 warn 路由都是行程共用的全域狀態，故獨立成一個測試執行檔、
//! 只放這一支測試。結算警告走產品 `daemon_main` 的 warn 路由（`daemon_log::line(Level::Warning, …)`），
//! panic hook 用產品入口安裝的同一個函式（`daemon_main::install_panic_hook`）。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::{wait_until, ServiceRig, REAL_A};
use sw_core::daemon_log::{self, FileSink, StderrSink};
use sw_proto::pyjson::{PyDict, PyValue};

const MARKER: &str = "F3-E2E-SECRET-MARKER-7c41";

fn text(d: &PyDict, k: &str) -> String {
    d.get(k).and_then(PyValue::as_str).unwrap_or("").to_string()
}

fn done(r: &ServiceRig, id: &str) -> bool {
    match r
        .call("command.get", &format!(r#"{{"cmd_id":"{id}"}}"#))
        .get("command")
    {
        Some(PyValue::Dict(d)) => !matches!(d.get("done_at"), None | Some(PyValue::Null)),
        other => panic!("command.get {id}：{other:?}"),
    }
}

fn state(r: &ServiceRig, sel: &str) -> String {
    r.session(sel).map(|s| text(&s, "state")).unwrap_or_default()
}

/// 還原預設 panic hook 並移除全域 sink（斷言前明確 drop，斷言失敗走預設 hook、訊息照常顯示）。
///
/// 等待階段就失敗（unwinding 中）時不動 hook：`take_hook` 在 panicking 執行緒呼叫會再 panic 而中止行程；
/// 改把擷取到的 stderr（含 panic 訊息）印出供排查。本執行檔只有這一支測試，不影響其他測試。
struct RestoreGlobals {
    stderr: Arc<Mutex<Vec<u8>>>,
}

impl Drop for RestoreGlobals {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = daemon_log::flush(Duration::from_secs(5));
            let captured = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
            eprintln!("--- 擷取的 stderr ---\n{}", String::from_utf8_lossy(&captured));
        } else {
            let _ = std::panic::take_hook();
        }
        daemon_log::clear_file_sink();
        daemon_log::clear_stderr_sink();
    }
}

#[test]
fn f3_op_panic_payload_never_reaches_log_file_via_hook_or_settlement() {
    let dir = tempfile::tempdir().unwrap();
    let path = daemon_log::log_path(dir.path());
    let native = sw_pal::native();
    let stderr = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_w = stderr.clone();
    let restore = RestoreGlobals { stderr: stderr.clone() };
    daemon_log::install_file_sink(Arc::new(FileSink::new(
        path.clone(),
        native.fs.clone(),
        native.clock.clone(),
    )));
    daemon_log::install_stderr_sink(Arc::new(StderrSink::with_writer(
        Arc::new(move |bytes: &[u8]| {
            stderr_w
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(bytes)
        }),
        1 << 20,
    )));
    sw_daemon::daemon_main::install_panic_hook();
    support::route_warn_via_daemon_log();

    let r = ServiceRig::ready_shell();
    r.settle();
    let sid = r.mgr.resolve("COM0").expect("COM0");
    let (rx, _, _, _) = r.mgr.actor_snapshot_for_test(&sid).expect("COM0 actor");
    rx.set_before_op_finished_watermark_hook_for_test(Some(Arc::new(|_| {
        panic!("op 執行緒 panic：{MARKER}");
    })));
    r.device(REAL_A)
        .on_tx_reply(b"echo hi\n", b"echo hi\r\nhi\r\nroot@t:/# ");
    let resp = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo hi","timeout_s":60}"#,
    );
    let id = text(&resp, "cmd_id");
    assert!(!id.is_empty(), "{resp:?}");
    wait_until("panic 的命令結案", || done(&r, &id));
    wait_until("COM0 轉 ATTACHED", || state(&r, "COM0") == "ATTACHED");
    assert!(daemon_log::flush(Duration::from_secs(30)), "記錄檔與 stderr 須沖刷完成");

    let file = std::fs::read_to_string(&path).expect("記錄檔須已建立");
    let err = String::from_utf8_lossy(&stderr.lock().unwrap_or_else(|e| e.into_inner())).into_owned();
    drop(restore);
    // 整個記錄檔都不得含 panic 本文。
    assert!(!file.contains(MARKER), "記錄檔不得含 panic 本文：{file}");
    // 兩條路徑都有落檔：panic hook 只留執行緒與位置，結算警告只留 COM、op 類別與結果。
    assert!(
        file.contains("serialwrapd: panic in thread '"),
        "panic hook 的記錄須落檔：{file}"
    );
    assert!(
        file.contains("WARNING session COM0 op 執行緒 panic（command）；session 轉 ATTACHED"),
        "結算警告須落檔：{file}"
    );
    // panic 本文照舊只印到 stderr。
    assert!(err.contains(MARKER), "panic 本文須照舊印到 stderr：{err}");
}
