//! 診斷行出口（issue 171）：sw-pal 自身的 WARNING 行預設照舊寫 stderr；daemon 安裝記錄器後改接到
//! sw-core 的 `daemon_log`（stderr 內容不變，另寫一份到記錄檔）。只能設定一次，設定後不可撤換。
//!
//! 安裝記錄器之前的行除了寫 stderr，另保留記錄檔版本（上限 [`MAX_EARLY_LINES`] 行），由 daemon 安裝後以
//! [`take_early_lines`] 取出補寫：on-demand 啟動的 daemon 沒有可見的 stderr，否則這些警告會遺失（L3）。

use std::sync::{Mutex, OnceLock};

/// 安裝出口之前最多保留的行數（超過者只寫 stderr）。
const MAX_EARLY_LINES: usize = 16;

/// 出口：`(stderr 行, 記錄檔行)`。
static LINE_SINK: OnceLock<fn(&str, &str)> = OnceLock::new();
/// 安裝出口之前的記錄檔行。
static EARLY: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 設定 WARNING 行出口；已設定過時回 `false`（保留第一次的設定）。
pub fn set_line_sink(sink: fn(&str, &str)) -> bool {
    LINE_SINK.set(sink).is_ok()
}

/// 取出安裝出口之前保留的記錄檔行（依發生順序；取出後清空）。
pub fn take_early_lines() -> Vec<String> {
    std::mem::take(&mut *EARLY.lock().unwrap_or_else(|e| e.into_inner()))
}

/// 寫出一行 WARNING（不含換行）；stderr 與記錄檔內容相同。
pub fn warn_line(line: &str) {
    warn_line_with_file_text(line, line);
}

/// 同 [`warn_line`]，但記錄檔只寫 `file_line`（例如 panic 本文可能轉述任意資料，記錄檔只留位置，L6）。
/// 未設定出口時 stderr 寫 `line`，`file_line` 留待 [`take_early_lines`]。
pub fn warn_line_with_file_text(line: &str, file_line: &str) {
    match LINE_SINK.get() {
        Some(sink) => sink(line, file_line),
        None => {
            eprintln!("{line}");
            let mut early = EARLY.lock().unwrap_or_else(|e| e.into_inner());
            if early.len() < MAX_EARLY_LINES {
                early.push(file_line.to_string());
            }
        }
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

    /// 出口與暫存皆為行程全域，且出口只能設定一次：安裝前後兩段放在同一個測試依序驗證。
    #[test]
    fn l6_file_text_variant_keeps_stderr_and_passes_redacted_file_line() {
        // L3：安裝出口之前的行保留記錄檔版本（不含原文），取出後清空；數量有上限。
        warn_line_with_file_text("WARNING early value-5a1", "WARNING early");
        let early = take_early_lines();
        assert!(early.contains(&"WARNING early".to_string()), "{early:?}");
        assert!(!early.iter().any(|l| l.contains("value-5a1")), "{early:?}");
        for _ in 0..MAX_EARLY_LINES * 2 {
            warn_line("WARNING flood");
        }
        assert_eq!(take_early_lines().len(), MAX_EARLY_LINES);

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
