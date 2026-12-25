//! `serialwrapd` 入口（P4-T17；P5-T0 起分派；P5-T19 承接 daemon 本體）。
//!
//! `implementation == "python"`（或 manifest 不可讀／無效）交 launcher（P4 既有路徑與錯誤碼）；
//! `"rust"` 或 manifest 不存在（開發 build）交 Rust daemon 本體 `daemon_main::run`（P5-T19）：
//! 1. 建立任何 thread 之前先 `signals.install()`（POSIX 封鎖 SIGINT／SIGTERM 交專屬 sigwait thread；Task 4）。
//!    launcher 路徑不安裝：訊號遮罩會經 exec 繼承給 Python daemon。
//! 2. panic hook 只把訊息與位置寫到 stderr（不 exit），讓 framing／actor／reader 的 `catch_unwind` 能各自隔離。
//! 3. `daemon_main::run` 內以 `catch_unwind` 包住主流程：未攔截的 panic → exit 1（arch §6.1）。
#![windows_subsystem = "windows"]

fn main() {
    // v053 R3：把 regex 引擎標記留在執行檔裡，建包時核對（scripts/rust/check_regex_engine.py）。
    std::hint::black_box(sw_proto::regex_engine::daemon_marker());
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // 計畫 C1：daemon 的組裝點掛上 console 持有者掃描的事件開關（CLI 走 `native_client`，不連結開關）。
    let p = sw_pal::native_daemon();
    if !sw_daemon::launcher::dispatch_to_rust_daemon(&p) {
        std::process::exit(sw_daemon::launcher::run(argv, &p));
    }
    if let Err(e) = p.signals.install() {
        eprintln!("{}", e.py_message);
        std::process::exit(1);
    }
    std::panic::set_hook(Box::new(|info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Box<dyn Any>".to_string()
        };
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        // issue 171：stderr 內容不變；記錄檔不轉述 panic 訊息本文（可能含任意資料，L6），只留執行緒與位置。
        sw_core::daemon_log::line_with_file_text(
            sw_core::daemon_log::Level::Error,
            &format!("serialwrapd: panic in thread '{name}' at {location}: {msg}"),
            &format!("serialwrapd: panic in thread '{name}' at {location}"),
        );
    }));
    let args: Vec<String> = argv
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    std::process::exit(sw_daemon::daemon_main::run(args, p));
}
