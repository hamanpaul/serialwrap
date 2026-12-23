//! 診斷行出口（issue 171）：sw-pal 自身的 WARNING 行預設照舊寫 stderr；daemon 安裝記錄器後改接到
//! sw-core 的 `daemon_log`（stderr 內容不變，另寫一份到記錄檔）。只能設定一次，設定後不可撤換。

use std::sync::OnceLock;

static LINE_SINK: OnceLock<fn(&str)> = OnceLock::new();

/// 設定 WARNING 行出口；已設定過時回 `false`（保留第一次的設定）。
pub fn set_line_sink(sink: fn(&str)) -> bool {
    LINE_SINK.set(sink).is_ok()
}

/// 寫出一行 WARNING（不含換行）。
pub fn warn_line(line: &str) {
    match LINE_SINK.get() {
        Some(sink) => sink(line),
        None => eprintln!("{line}"),
    }
}
