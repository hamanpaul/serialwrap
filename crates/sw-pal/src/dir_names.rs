//! `/proc` 掃描用的目錄列舉：只給項目名稱，不向配置器要目錄緩衝。
//!
//! `opendir` 每次配置 32 KiB，超過 daemon 的 16 KiB mmap 分界（`daemon_allocator`），所以逐一列出 `/proc/<pid>/fd` 時，
//! 每個行程都要 mmap、缺頁再 munmap 一次。多個 session 同時開埠時，各自的掃描會互相等待行程的位址空間鎖。Linux 改以
//! stack 緩衝直接呼叫 `getdents64`；其他平台沿用 `fs::read_dir`。
//!
//! 語意與 `fs::read_dir` 相同：略過 `.` 與 `..`；列舉中途失敗時回錯誤並結束；目錄在列舉途中被移除（`ENOENT`，例如
//! 行程剛結束）視為列舉完畢。

use std::ffi::OsStr;
use std::io;
use std::path::Path;

/// 已開啟、尚未列舉的目錄。
pub(crate) struct DirNames(#[cfg(target_os = "linux")] std::fs::File, #[cfg(not(target_os = "linux"))] std::fs::ReadDir);

impl DirNames {
    pub(crate) fn open(path: &Path) -> io::Result<DirNames> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK)
                .open(path)
                .map(DirNames)
        }
        #[cfg(not(target_os = "linux"))]
        {
            std::fs::read_dir(path).map(DirNames)
        }
    }

    /// 依序把每個名稱交給 `visit`；回 `Err` 時，先前的名稱都已交出。
    #[cfg(target_os = "linux")]
    pub(crate) fn for_each(self, visit: &mut dyn FnMut(&OsStr)) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::OsStrExt;
        // `linux_dirent64`：d_ino(8)、d_off(8)、d_reclen(2)、d_type(1)、以 NUL 結尾的 d_name。
        const RECLEN: usize = 16;
        const NAME: usize = 19;
        #[repr(align(8))]
        struct Buffer([u8; 4096]);
        let mut buffer = Buffer([0; 4096]);
        loop {
            // SAFETY: fd 由 self 持有；核心最多寫入 buffer 的長度。
            let read = unsafe {
                libc::syscall(libc::SYS_getdents64, self.0.as_raw_fd(), buffer.0.as_mut_ptr(), buffer.0.len())
            };
            let mut rest = match usize::try_from(read) {
                Ok(0) => return Ok(()),
                Ok(read) => &buffer.0[..read],
                Err(_) => {
                    let error = io::Error::last_os_error();
                    return if error.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(error) };
                }
            };
            while rest.len() > NAME {
                let (record, next) = rest.split_at(usize::from(u16::from_ne_bytes([rest[RECLEN], rest[RECLEN + 1]])));
                rest = next;
                let name = record[NAME..].split(|byte| *byte == 0).next().unwrap_or_default();
                if name != b"." && name != b".." {
                    visit(OsStr::from_bytes(name));
                }
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn for_each(self, visit: &mut dyn FnMut(&OsStr)) -> io::Result<()> {
        for entry in self.0 {
            visit(&entry?.file_name());
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    fn names(path: &Path) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        DirNames::open(path)?.for_each(&mut |name| names.push(name.to_os_string()))?;
        names.sort();
        Ok(names)
    }

    #[test]
    fn dir_names_match_read_dir_across_buffer_refills() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(names(dir.path()).unwrap(), Vec::<OsString>::new());
        // 總長遠超過一次緩衝；含最長名稱、開頭是點的名稱與非 UTF-8 名稱。
        for i in 0..400 {
            std::fs::write(dir.path().join(format!("{i}-{}", "x".repeat(i % 200))), "").unwrap();
        }
        std::fs::write(dir.path().join("y".repeat(255)), "").unwrap();
        std::fs::write(dir.path().join("..."), "").unwrap();
        std::fs::write(dir.path().join(OsString::from_vec(vec![b'z', 0xff])), "").unwrap();
        let mut want: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        want.sort();
        assert!(want.len() >= 402);
        assert_eq!(names(dir.path()).unwrap(), want);
    }

    #[test]
    fn dir_names_open_errors_match_read_dir() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        for path in [dir.path().join("missing"), file] {
            let want = std::fs::read_dir(&path).unwrap_err();
            assert_eq!(names(&path).unwrap_err().raw_os_error(), want.raw_os_error());
        }
    }

    /// 開啟之後目錄被移除：同 `readdir`，視為列舉完畢，不是錯誤。
    #[test]
    fn dir_names_removed_directory_ends_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone");
        std::fs::create_dir(&path).unwrap();
        let opened = DirNames::open(&path).unwrap();
        std::fs::remove_dir(&path).unwrap();
        opened.for_each(&mut |name| panic!("不應有名稱：{name:?}")).unwrap();
    }
}
