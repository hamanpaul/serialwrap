//! 計畫 C1：Linux inotify 事件來源（[`super::scan_gate::HeldEventSource`]）。
//!
//! 只監看 IN_OPEN、IN_CLOSE_WRITE、IN_CLOSE_NOWRITE：vtty 的讀寫（IN_ACCESS／IN_MODIFY）不訂閱，避免資料流量變成事件。
//! inotify 以 inode 計：經 `/dev/ttyMCU` 之類的 symlink 開啟同樣收到事件；dup、fork 繼承不產生事件，最後一個參照
//! 關閉（含行程被殺時核心代為關閉）才有 IN_CLOSE。持有者集合多半只在開啟與最後一次關閉時改變，但兩者並非完全對上
//! （審查 V053-ecf0850-3；事件之外的變化由保底掃描補上（有持有者時 60 s、沒有時 600 s），保底發現不同時記 WARNING）：
//! - IN_CLOSE 在核心放掉最後一個 file 參照時才送出，不是 fd 從 fd 表移除時。多執行緒程式在另一條執行緒卡在 `read()`
//!   時 `close(fd)`：fd 立刻從 `/proc` 消失，IN_CLOSE 要等那個 `read` 返回（UART 有資料進來）才送出。minicom、picocom、
//!   screen、tio 是單執行緒，不受影響。
//! - 以 SCM_RIGHTS 傳遞 fd：傳遞途中沒有任何行程的 fd 表持有它，接收端取得時也沒有 IN_OPEN；途中剛好有別的事件觸發
//!   掃描時，會記成沒有人持有，直到下一個事件或保底掃描。

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use super::scan_gate::{HeldEvent, HeldEventSource};

/// 訂閱的事件。
const MASK: u32 = libc::IN_OPEN | libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE;
/// `struct inotify_event` 固定部分（wd、mask、cookie、len）。
const HEADER: usize = 16;

/// inotify 實例（非阻塞、close-on-exec）。
pub struct InotifySource {
    fd: OwnedFd,
}

impl InotifySource {
    pub fn open() -> Result<InotifySource, String> {
        // SAFETY: 無指標參數。
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // SAFETY: fd 由 inotify_init1 新建，唯一持有。
        Ok(InotifySource {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }
}

impl HeldEventSource for InotifySource {
    fn add_watch(&mut self, path: &str) -> Result<i32, String> {
        let c = CString::new(path).map_err(|e| e.to_string())?;
        // SAFETY: c 為 NUL 結尾字串，fd 有效。
        let wd = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c.as_ptr(), MASK) };
        if wd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(wd)
    }

    fn rm_watch(&mut self, wd: i32) {
        // SAFETY: fd 有效；wd 已失效時核心回 EINVAL，忽略即可。
        unsafe {
            libc::inotify_rm_watch(self.fd.as_raw_fd(), wd);
        }
    }

    fn drain(&mut self, out: &mut Vec<HeldEvent>) -> Result<(), String> {
        // 對齊 `struct inotify_event`（int 欄位）；一次可容納多筆事件。
        let mut buf = [0u64; 1024];
        loop {
            // SAFETY: buf 為可寫緩衝區，長度以位元組提供。
            let n = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    std::mem::size_of_val(&buf),
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                return match err.kind() {
                    std::io::ErrorKind::WouldBlock => Ok(()),
                    std::io::ErrorKind::Interrupted => continue,
                    _ => Err(err.to_string()),
                };
            }
            if n == 0 {
                return Ok(());
            }
            // SAFETY: 前 n 個位元組已由 read 寫入；u64 陣列可安全視為位元組。
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
            parse_events(bytes, out);
        }
    }
}

/// 解析 `read` 取得的事件串（純函式，供測試）。
pub(crate) fn parse_events(bytes: &[u8], out: &mut Vec<HeldEvent>) {
    let field = |at: usize| -> u32 {
        u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    };
    let mut at = 0;
    while at + HEADER <= bytes.len() {
        let wd = field(at) as i32;
        let mask = field(at + 4);
        let len = field(at + 12) as usize;
        if mask & libc::IN_Q_OVERFLOW != 0 {
            out.push(HeldEvent::Overflow);
        } else if mask & libc::IN_IGNORED != 0 {
            out.push(HeldEvent::Removed(wd));
        } else if mask & MASK != 0 {
            out.push(HeldEvent::Activity(wd));
        }
        // 其餘（IN_DELETE_SELF、IN_UNMOUNT 等）之後必跟 IN_IGNORED，由該筆處理。
        at += HEADER + len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(wd: i32, mask: u32, name_len: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&wd.to_ne_bytes());
        v.extend_from_slice(&mask.to_ne_bytes());
        v.extend_from_slice(&0u32.to_ne_bytes());
        v.extend_from_slice(&name_len.to_ne_bytes());
        v.extend(std::iter::repeat(0u8).take(name_len as usize));
        v
    }

    #[test]
    fn parse_maps_open_close_ignored_and_overflow() {
        let mut bytes = Vec::new();
        bytes.extend(ev(3, libc::IN_OPEN, 0));
        bytes.extend(ev(3, libc::IN_CLOSE_NOWRITE, 16));
        bytes.extend(ev(4, libc::IN_CLOSE_WRITE, 0));
        bytes.extend(ev(4, libc::IN_DELETE_SELF, 0));
        bytes.extend(ev(4, libc::IN_IGNORED, 0));
        bytes.extend(ev(-1, libc::IN_Q_OVERFLOW, 0));
        let mut out = Vec::new();
        parse_events(&bytes, &mut out);
        assert_eq!(
            out,
            vec![
                HeldEvent::Activity(3),
                HeldEvent::Activity(3),
                HeldEvent::Activity(4),
                HeldEvent::Removed(4),
                HeldEvent::Overflow,
            ]
        );
    }

    #[test]
    fn inotify_source_watches_real_temp_file_and_reports_missing_path() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("watched.txt");
        std::fs::write(&file, b"hi").unwrap();

        let mut src = InotifySource::open().expect("建立 inotify 實例");
        assert!(src.add_watch(&tmp.path().join("missing").to_string_lossy()).is_err());

        let wd = src.add_watch(&file.to_string_lossy()).expect("加入監看");
        let mut evs = Vec::new();
        src.drain(&mut evs).unwrap();
        assert!(evs.is_empty());

        let _ = std::fs::read(&file).unwrap();
        src.drain(&mut evs).unwrap();
        assert!(evs.contains(&HeldEvent::Activity(wd)), "開關檔應收到 Activity({wd})：{evs:?}");
        src.rm_watch(wd);
    }
}
