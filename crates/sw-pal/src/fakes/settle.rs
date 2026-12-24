//! 測試台的延遲注入點（rulings v053「測試的決定性（二）」步驟 1：可重複的「變慢」手段）。
//!
//! 整個模組位於 `fakes` 之下，只在 feature `test-fakes` 編入；正式產物沒有任何延遲點
//! （環境變數以 `SERIALWRAP_TEST_` 開頭，若誤入正式執行檔會被 `check_test_hook_markers.py` 拒絕）。

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

/// 延遲注入點（步驟 1：可重複的「變慢」手段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DelayPoint {
    /// actor 取出 mailbox 項目之後、dispatch 之前。
    Actor,
    /// reader 讀到 bytes 之後、發布之前。
    Reader,
    /// TxWriter 取出 job 之後、寫入之前；以及寫完之後、送 report 之前。
    Tx,
    /// event matcher 取出一行之後、比對之前。
    Matcher,
    /// console hub 取出一筆 RX／命令之後、處理之前。
    Hub,
}

/// 延遲設定的環境變數：`actor=200,reader=200`（毫秒）。
pub const DELAY_ENV: &str = "SERIALWRAP_TEST_SETTLE_DELAY_MS";

/// 解析 [`DELAY_ENV`] 的值；格式錯誤時回 `Err`（呼叫端 panic，讓測試立刻失敗而不是默默不延遲）。
pub fn parse_delays(spec: &str) -> Result<BTreeMap<DelayPoint, Duration>, String> {
    let mut out = BTreeMap::new();
    for item in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (name, ms) = item
            .split_once('=')
            .ok_or_else(|| format!("{DELAY_ENV} 格式應為 名稱=毫秒：{item:?}"))?;
        let point = match name.trim() {
            "actor" => DelayPoint::Actor,
            "reader" => DelayPoint::Reader,
            "tx" => DelayPoint::Tx,
            "matcher" => DelayPoint::Matcher,
            "hub" => DelayPoint::Hub,
            other => return Err(format!("{DELAY_ENV} 未知的延遲點：{other:?}")),
        };
        let ms: u64 = ms
            .trim()
            .parse()
            .map_err(|_| format!("{DELAY_ENV} 毫秒數無效：{item:?}"))?;
        out.insert(point, Duration::from_millis(ms));
    }
    Ok(out)
}

fn delays() -> &'static BTreeMap<DelayPoint, Duration> {
    static DELAYS: OnceLock<BTreeMap<DelayPoint, Duration>> = OnceLock::new();
    DELAYS.get_or_init(|| match std::env::var(DELAY_ENV) {
        Ok(spec) => parse_delays(&spec).unwrap_or_else(|error| panic!("{error}")),
        Err(_) => BTreeMap::new(),
    })
}

/// 依 [`DELAY_ENV`] 在 `point` 實時睡眠（未設定時是空操作）。呼叫端必須處於「忙」（已取出工作、尚未處理）。
pub fn delay(point: DelayPoint) {
    if let Some(d) = delays().get(&point) {
        std::thread::sleep(*d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_delays_reads_each_point_and_rejects_unknown() {
        let parsed = parse_delays("actor=200, reader=5,tx=0").unwrap();
        assert_eq!(parsed.get(&DelayPoint::Actor), Some(&Duration::from_millis(200)));
        assert_eq!(parsed.get(&DelayPoint::Reader), Some(&Duration::from_millis(5)));
        assert_eq!(parsed.get(&DelayPoint::Tx), Some(&Duration::ZERO));
        assert_eq!(parsed.get(&DelayPoint::Matcher), None);
        assert!(parse_delays("").unwrap().is_empty());
        assert!(parse_delays("actor").is_err());
        assert!(parse_delays("op=1").is_err());
        assert!(parse_delays("hub=x").is_err());
    }
}
