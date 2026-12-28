//! 開不了行程時的判定（Windows）：從系統的行程清單取得建立時間，不需要該行程的任何權限。
//! 判定與解析不碰作業系統，兩個平台都執行測試。
use super::{Ending, ProcessMark};

/// `NtQuerySystemInformation(SystemProcessInformation)` 每一筆的欄位位置（64 位元）；`windows.rs` 於編譯期核對。
pub const CREATED: usize = 32;
pub const PID: usize = 80;

/// 清單中這個 pid 的建立時間：`Some(None)` 表示目前沒有這個行程，`None` 表示清單無法解讀。
pub fn created(list: &[u64], pid: u32) -> Option<Option<u64>> {
    let mut at = 0;
    loop {
        // 第一個欄位的低 32 位元是到下一筆的位元組數，0 為最後一筆；每一筆都對齊 8 位元組。
        let next = (*list.get(at)? & 0xFFFF_FFFF) as usize;
        let (created, owner) = (*list.get(at + CREATED / 8)?, *list.get(at + PID / 8)?);
        if owner == u64::from(pid) {
            return Some(Some(created));
        }
        match next {
            0 => return Some(None),
            _ if next % 8 != 0 => return None,
            _ => at += next / 8,
        }
    }
}
/// 只依建立時間判定，不終止任何行程：不是同一個才算已結束，其餘一律當成仍在執行。
pub fn verdict(mark: &ProcessMark, listed: Option<Option<u64>>) -> Ending {
    match listed {
        Some(now) if now != Some(mark.created) => Ending::Gone,
        _ => Ending::Unproven,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 每筆（pid、建立時間）占 `size` 個位元組。
    fn list(rows: &[(u64, u64)], size: usize) -> Vec<u64> {
        let mut out = vec![0; rows.len() * size / 8];
        for (i, (pid, created)) in rows.iter().enumerate() {
            let at = i * size / 8;
            // 高 32 位元是執行緒數，不得混入到下一筆的距離。
            out[at] = (7 << 32) | if i + 1 == rows.len() { 0 } else { size as u64 };
            out[at + CREATED / 8] = *created;
            out[at + PID / 8] = *pid;
        }
        out
    }
    #[test]
    fn creation_time_comes_from_the_entry_of_that_pid() {
        let all = list(&[(0, 0), (4, 11), (812, 22), (9000, 33)], 336);
        for (pid, expected) in [(4, Some(11)), (812, Some(22)), (9000, Some(33)), (816, None)] {
            assert_eq!(created(&all, pid), Some(expected), "{pid}");
        }
    }
    #[test]
    fn unreadable_list_is_never_taken_as_absence() {
        assert_eq!(created(&[], 4), None);
        let mut all = list(&[(4, 11), (812, 22)], 336);
        assert_eq!(created(&all[..42 + 5], 812), None, "第二筆不完整");
        all[0] = 13;
        assert_eq!(created(&all, 812), None, "沒有對齊");
        all[0] = 0xFFFF_FFF8;
        assert_eq!(created(&all, 812), None, "指到清單之外");
    }
    #[test]
    fn only_a_different_or_absent_process_counts_as_ended() {
        let mark = ProcessMark { pid: 812, created: 22, image: String::new() };
        for (listed, expected) in [
            (None, Ending::Unproven),
            (Some(Some(22)), Ending::Unproven),
            (Some(None), Ending::Gone),
            (Some(Some(21)), Ending::Gone),
            (Some(Some(23)), Ending::Gone),
        ] {
            assert_eq!(verdict(&mark, listed), expected, "{listed:?}");
        }
    }
}
