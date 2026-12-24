//! 診斷行出口（issue 171）：sw-pal 自身的 WARNING 行預設照舊寫 stderr；daemon 安裝記錄器後改接到
//! sw-core 的 `daemon_log`（stderr 內容不變，另寫一份到記錄檔）。只能設定一次，設定後不可撤換。

use std::sync::OnceLock;

/// 出口：`(stderr 行, 記錄檔行)`。
static LINE_SINK: OnceLock<fn(&str, &str)> = OnceLock::new();

/// 設定 WARNING 行出口；已設定過時回 `false`（保留第一次的設定）。
pub fn set_line_sink(sink: fn(&str, &str)) -> bool {
    LINE_SINK.set(sink).is_ok()
}

/// 寫出一行 WARNING（不含換行）；stderr 與記錄檔內容相同。
pub fn warn_line(line: &str) {
    warn_line_with_file_text(line, line);
}

/// 同 [`warn_line`]，但記錄檔只寫 `file_line`（例如 panic 本文可能轉述任意資料，記錄檔只留位置，L6）。
/// 未設定出口時只寫 stderr 的 `line`。
pub fn warn_line_with_file_text(line: &str, file_line: &str) {
    match LINE_SINK.get() {
        Some(sink) => sink(line, file_line),
        None => eprintln!("{line}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static SEEN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

    fn record(line: &str, file_line: &str) {
        SEEN.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((line.to_string(), file_line.to_string()));
    }

    #[test]
    fn l6_file_text_variant_keeps_stderr_and_passes_redacted_file_line() {
        let _ = set_line_sink(record);
        warn_line_with_file_text("WARNING x 例外：panic-body-7d1", "WARNING x 例外");
        warn_line("WARNING y");
        let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(
            seen.contains(&(
                "WARNING x 例外：panic-body-7d1".to_string(),
                "WARNING x 例外".to_string()
            )),
            "{seen:?}"
        );
        assert!(
            seen.contains(&("WARNING y".to_string(), "WARNING y".to_string())),
            "{seen:?}"
        );
    }
}
