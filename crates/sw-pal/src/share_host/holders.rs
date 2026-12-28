//! 占用者查詢的判定（Windows）：解讀系統的 handle 清單、限時逐筆詢問、比對裝置物件。
//! 判定與限時不碰作業系統，兩個平台都執行測試。
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

/// 讀或寫資料的權限；只能查詢屬性的 handle 不會占用序列埠。
const DATA: u64 = 0x3;
/// 清單每一筆的欄位數，各 8 位元組：物件位址、pid、handle、（權限 32 位元、建立堆疊 16 位元、類型 16 位元）、屬性。
const FIELDS: usize = 5;

/// 從系統的 handle 清單取出值得詢問的（pid、handle）；`None` 表示清單無法解讀。
///
/// 開頭兩欄是筆數與保留值。「檔案」類型的編號隨 Windows 版本改變，以自己確定是檔案的 handle（`own`）反查。
/// 不能用常見的權限值 0x0012019F 排除 pipe：序列埠以讀寫方式開啟時也是這個值。
pub fn candidates(list: &[u64], own: (u32, u64), ours: &[u32]) -> Option<Vec<(u32, u64)>> {
    let (head, rows) = list.split_at_checked(2)?;
    let len = usize::try_from(head[0]).ok()?.checked_mul(FIELDS)?;
    let rows = || rows.get(..len).map(|rows| rows.chunks_exact(FIELDS));
    let kind = |row: &[u64]| row[3] >> 48;
    let file = rows()?.find(|row| (row[1], row[2]) == (u64::from(own.0), own.1)).map(kind)?;
    Some(rows()?.filter(|row| kind(row) == file && row[3] & DATA != 0)
        .filter_map(|row| Some((u32::try_from(row[1]).ok()?, row[2])))
        .filter(|(pid, _)| *pid != own.0 && !ours.contains(pid)).collect())
}
/// 逐筆詢問的界限。
pub struct Limits {
    /// 這段時間沒有任何一筆完成，就視為卡住，加開執行緒繼續往下問。
    pub stuck: Duration,
    /// 全部發出之後，再等這段時間給還沒回答的。
    pub last: Duration,
    pub total: Duration,
    pub threads: usize,
}
/// 對 `0..count` 逐一呼叫 `ask`，收集有答案的；卡住的那幾筆不影響其餘各筆。
///
/// 卡住的執行緒無法收回，只能隨行程結束，所以呼叫端必須是用完即丟的行程。
pub fn sweep<T: Send + 'static>(count: usize, limits: &Limits, ask: impl Fn(usize) -> Option<T> + Send + Sync + 'static) -> Vec<T> {
    let begun = Instant::now();
    let (send, receive) = mpsc::channel();
    let (next, ask) = (Arc::new(AtomicUsize::new(0)), Arc::new(ask));
    let (mut threads, mut done, mut found) = (0, 0, Vec::new());
    let mut widen = true;
    while done < count {
        if std::mem::take(&mut widen) {
            // 每次加倍：很多筆同時卡住時，也能很快問到後面的。
            for _ in threads..(threads * 2).clamp(1, limits.threads) {
                threads += 1;
                let (send, next, ask) = (send.clone(), next.clone(), ask.clone());
                std::thread::spawn(move || loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= count || send.send(ask(i)).is_err() {
                        return;
                    }
                });
            }
        }
        let left = limits.total.saturating_sub(begun.elapsed());
        if left.is_zero() {
            break;
        }
        let issued = next.load(Ordering::SeqCst) >= count;
        match receive.recv_timeout(left.min(if issued { limits.last } else { limits.stuck })) {
            Ok(answer) => {
                done += 1;
                found.extend(answer);
            }
            Err(_) if issued => break,
            Err(_) => widen = true,
        }
    }
    found
}
/// 行程以哪個帳戶登入；取自它自己的權杖。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    /// 使用者 SID 的文字形式。
    pub user: String,
    /// 是否以 Windows 服務的方式登入；服務也可能設定成使用者自己的帳戶。
    pub service: bool,
}
/// 作業系統對一個 handle 的說法，全部取自同一個已開啟的行程；問不到就是 `None`。
pub trait Evidence {
    fn object(&self) -> Option<String>;
    fn account(&self) -> Option<Account>;
    fn program(&self) -> Option<String>;
}
/// 持有 `device` 的程式名稱；`me` 是執行分享的帳戶。
///
/// 開得了對方不代表可以指名：權限由對方的 ACL 決定，別的使用者或系統服務也可能允許查看。
/// 帳戶與登入方式都相同才算，讀不到就當作不同。系統服務一律不指名，即使分享端自己也是同一個帳戶的服務。
pub fn proven(device: &str, me: &Account, of: &impl Evidence) -> Option<String> {
    of.object().filter(|object| same_device(device, object))?;
    of.account().filter(|account| account == me && !account.service)?;
    of.program()
}
/// `object` 是否就是 `device` 這個裝置物件；兩者都是物件管理員給的完整名稱。
pub fn same_device(device: &str, object: &str) -> bool {
    device.starts_with(r"\Device\") && device.eq_ignore_ascii_case(object)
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
    struct Told(Option<&'static str>, Option<Account>, Option<&'static str>);
    impl Evidence for Told {
        fn object(&self) -> Option<String> {
            self.0.map(str::to_string)
        }
        fn account(&self) -> Option<Account> {
            self.1.clone()
        }
        fn program(&self) -> Option<String> {
            self.2.map(str::to_string)
        }
    }
    fn account(user: &str, service: bool) -> Account {
        Account { user: user.into(), service }
    }
    /// 情況表〈占用者名稱〉：開得了對方、裝置也相符，仍要是執行分享的帳戶才指名。
    #[test]
    fn only_a_program_of_the_sharing_account_is_named() {
        const PORT: Option<&str> = Some(r"\Device\VCP1");
        const TERM: Option<&str> = Some("ttermpro.exe");
        let me = account("S-1-5-21-7-1001", false);
        let named = |object, account, program| proven(r"\Device\VCP1", &me, &Told(object, account, program));
        assert_eq!(named(PORT, Some(me.clone()), TERM).as_deref(), TERM, "對照：同一個帳戶的程式要指名");
        for (why, object, account, program) in [
            ("別的使用者", PORT, Some(account("S-1-5-21-7-1002", false)), TERM),
            ("SID 只差結尾", PORT, Some(account("S-1-5-21-7-10010", false)), TERM),
            ("系統帳戶的服務", PORT, Some(account("S-1-5-18", false)), TERM),
            ("以同一個帳戶執行的服務", PORT, Some(account("S-1-5-21-7-1001", true)), TERM),
            ("讀不到對方的帳戶", PORT, None, TERM),
            ("別的裝置", Some(r"\Device\VCP2"), Some(me.clone()), TERM),
            ("問不到物件名稱", None, Some(me.clone()), TERM),
            ("問不到程式名稱", PORT, Some(me.clone()), None),
        ] {
            assert_eq!(named(object, account, program), None, "{why}：維持持有者未知");
        }
        // 分享端自己也可能由服務啟動，而且兩者是同一個帳戶；占用者仍是系統服務，不指名。
        for user in ["S-1-5-18", "S-1-5-21-7-1001"] {
            let service = account(user, true);
            let holder = Told(PORT, Some(service.clone()), TERM);
            assert_eq!(proven(r"\Device\VCP1", &service, &holder), None, "{user}：雙方都是服務也不指名");
        }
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
