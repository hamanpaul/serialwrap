//! 占用者查詢的判定（Windows）：解讀系統的 handle 清單、限時逐筆詢問、比對裝置物件。
//! 判定與限時不碰作業系統，兩個平台都執行測試。
use std::time::Duration;

/// 從系統的 handle 清單取出值得詢問的（pid、handle）；`None` 表示清單無法解讀。
pub fn candidates(_list: &[u64], _own: (u32, u64), _ours: &[u32]) -> Option<Vec<(u32, u64)>> {
    None
}
/// 逐筆詢問的界限。
pub struct Limits {
    /// 這段時間沒有任何一筆完成，就視為卡住，另開執行緒繼續往下問。
    pub stuck: Duration,
    /// 全部發出之後，再等這段時間給還沒回答的。
    pub last: Duration,
    pub total: Duration,
    pub threads: usize,
}
/// 對 `0..count` 逐一呼叫 `ask`，收集有答案的；卡住的那幾筆不影響其餘各筆。
pub fn sweep<T: Send + 'static>(_count: usize, _limits: &Limits, _ask: impl Fn(usize) -> Option<T> + Send + Sync + 'static) -> Vec<T> {
    Vec::new()
}
/// `object` 是否就是 `device` 這個裝置物件；兩者都是物件管理員給的完整名稱。
pub fn same_device(_device: &str, _object: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashSet,
        sync::{Arc, Condvar, Mutex},
        time::Instant,
    };
    const READ: u32 = 0x0001;
    const WRITE: u32 = 0x0002;
    /// CreateFile 要求 GENERIC_READ｜GENERIC_WRITE 時系統實際給的權限；序列埠與雙向 pipe 都是這個值。
    const BOTH: u32 = 0x0012_019F;
    const ATTRIBUTES: u32 = 0x0012_0080;
    const FILE: u16 = 37;
    const EVENT: u16 = 16;
    const ME: u32 = 900;
    /// 每筆：pid、handle、權限、物件類型。
    fn list(rows: &[(u64, u64, u32, u16)]) -> Vec<u64> {
        let mut out = vec![rows.len() as u64, 0];
        for (pid, handle, access, kind) in rows {
            // 中間 16 位元是建立堆疊的索引，不得混入類型或權限。
            out.extend([0xFFFF_C001_0000_0000, *pid, *handle, u64::from(*access) | 0xBEEF << 32 | u64::from(*kind) << 48, 0x42]);
        }
        out
    }
    /// 情況表〈占用者名稱〉：哪些 handle 才會被詢問。
    #[test]
    fn only_file_handles_with_data_access_from_other_processes_are_asked() {
        let rows = [
            (4242, 0x1A4, BOTH, FILE), (4242, 0x1A8, READ, FILE), (4243, 0x20, WRITE, FILE), // 只讀或只寫的占用者同樣擋住 COM
            (4242, 0x1AC, BOTH, EVENT), (4242, 0x1B0, ATTRIBUTES, FILE), (4242, 0x1B4, 0, FILE),
            (u64::from(ME), 0x54, BOTH, FILE), (77, 0x54, BOTH, FILE), (78, 0x54, BOTH, FILE),
            (1 << 40, 0x54, BOTH, FILE),
        ];
        assert_eq!(candidates(&list(&rows), (ME, 0x54), &[77, 78]), Some(vec![(4242, 0x1A4), (4242, 0x1A8), (4243, 0x20)]));
    }
    #[test]
    fn a_list_that_cannot_be_trusted_names_nobody() {
        let whole = list(&[(4242, 0x1A4, BOTH, FILE), (u64::from(ME), 0x54, READ, FILE)]);
        assert_eq!(candidates(&whole, (ME, 0x54), &[]).map(|c| c.len()), Some(1), "對照：完整的清單可以解讀");
        assert_eq!(candidates(&whole, (ME, 0x58), &[]), None, "找不到自己的檔案 handle，就不知道哪個類型是檔案");
        assert_eq!(candidates(&whole[..whole.len() - 1], (ME, 0x54), &[]), None, "最後一筆不完整");
        for count in [3, u64::MAX, u64::MAX / 40] {
            let mut wrong = whole.clone();
            wrong[0] = count;
            assert_eq!(candidates(&wrong, (ME, 0x54), &[]), None, "筆數 {count} 超出清單");
        }
        assert_eq!(candidates(&[], (ME, 0x54), &[]), None);
    }

    /// 模擬永遠不返回的詢問；測試結束時才放行，不留下執行緒。
    #[derive(Clone, Default)]
    struct Gate(Arc<(Mutex<bool>, Condvar)>);
    impl Gate {
        fn wait(&self) {
            let open = self.0 .0.lock().unwrap();
            drop(self.0 .1.wait_while(open, |open| !*open).unwrap());
        }
    }
    impl Drop for Opener {
        fn drop(&mut self) {
            *self.0 .0 .0.lock().unwrap() = true;
            self.0 .0 .1.notify_all();
        }
    }
    struct Opener(Gate);
    fn limits() -> Limits {
        Limits { stuck: Duration::from_millis(20), last: Duration::from_millis(100), total: Duration::from_secs(20), threads: 16 }
    }
    #[test]
    fn handles_that_never_answer_do_not_hide_the_others() {
        let gate = Gate::default();
        let _open = Opener(gate.clone());
        let begun = Instant::now();
        // 每十筆有一筆卡住，包括第一筆與最後一筆；占用者排在它們後面仍要找得到。
        let found = sweep(101, &limits(), move |i| {
            if i % 10 == 0 {
                gate.wait();
            }
            (i % 10 == 9).then_some(i)
        });
        assert_eq!(found.into_iter().collect::<HashSet<_>>(), (0..10).map(|n| n * 10 + 9).collect());
        assert!(begun.elapsed() < Duration::from_secs(10), "有卡住的也不必等到總期限");
    }
    #[test]
    fn a_slow_answer_still_counts() {
        let found = sweep(3, &limits(), |i| {
            if i == 0 {
                std::thread::sleep(Duration::from_millis(60));
            }
            Some(i)
        });
        assert_eq!(found.into_iter().collect::<HashSet<_>>(), HashSet::from([0, 1, 2]));
    }
    #[test]
    fn threads_and_time_stay_bounded_when_nothing_answers() {
        let gate = Gate::default();
        let _open = Opener(gate.clone());
        let asked = Arc::new(Mutex::new(0));
        let count = asked.clone();
        let limits = Limits { total: Duration::from_millis(600), threads: 4, ..limits() };
        let begun = Instant::now();
        let found = sweep(1000, &limits, move |i| {
            *count.lock().unwrap() += 1;
            gate.wait();
            Some(i)
        });
        assert!(found.is_empty());
        assert_eq!(*asked.lock().unwrap(), 4, "每條執行緒卡住一筆，達到上限就不再增加");
        assert!((limits.total..Duration::from_secs(10)).contains(&begun.elapsed()), "{:?}", begun.elapsed());
    }
    #[test]
    fn an_empty_list_returns_at_once() {
        let begun = Instant::now();
        assert!(sweep(0, &limits(), Some).is_empty());
        assert!(begun.elapsed() < Duration::from_secs(5));
    }
    #[test]
    fn only_the_very_same_device_object_counts_as_the_port() {
        for same in [r"\Device\VCP1", r"\device\vcp1"] {
            assert!(same_device(r"\Device\VCP1", same), "{same}");
        }
        for other in [
            r"\Device\VCP10", r"\Device\VCP", r"\Device\VCP1\", r"\Device\VCP1\x", r"\Device\NamedPipe\VCP1", r"VCP1", "",
            r"\Device\HarddiskVolume3\COM5",
        ] {
            assert!(!same_device(r"\Device\VCP1", other), "{other}");
        }
        // 沒有解析出裝置物件時，任何名稱都不算相符。
        for unresolved in ["", "COM5", r"\??\COM5"] {
            assert!(!same_device(unresolved, unresolved), "{unresolved}");
        }
    }
}
