//! POSIX `UsbTopology`（P7 Task 6；`transport_stall.resolve_usb_busid`）：sysfs tty `device` 連結的 realpath，
//! 由深至淺找第一個 fullmatch `\d+-\d+(\.\d+)*` 的路徑段（不含 interface 後綴 `1-1:1.0`）。任何錯誤回 `None`。
use std::path::{Path, PathBuf};

use crate::traits::UsbTopology;

/// 以 `sysfs_root`（預設 `/sys`）解析 USB busid；測試可注入 tempdir。
#[derive(Clone)]
pub struct SysfsUsbTopology {
    root: PathBuf,
}

impl SysfsUsbTopology {
    pub fn with_root(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }
}

impl Default for SysfsUsbTopology {
    fn default() -> Self {
        Self::with_root(Path::new("/sys"))
    }
}

/// `re.fullmatch(r"\d+-\d+(\.\d+)*", seg)`。
fn is_busid(seg: &str) -> bool {
    let Some((head, rest)) = seg.split_once('-') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(head) && rest.split('.').all(digits)
}

/// `posixpath.join(a, b)`（b 為絕對路徑時取 b）。
fn pjoin(a: &[u8], b: &[u8]) -> Vec<u8> {
    if b.first() == Some(&b'/') {
        return b.to_vec();
    }
    let mut out = a.to_vec();
    if !out.is_empty() && out.last() != Some(&b'/') {
        out.push(b'/');
    }
    out.extend_from_slice(b);
    out
}

/// `posixpath.split(p)`。
fn psplit(p: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let i = p.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
    let (mut head, tail) = (p[..i].to_vec(), p[i..].to_vec());
    if !head.is_empty() && head.iter().any(|&c| c != b'/') {
        while head.last() == Some(&b'/') {
            head.pop();
        }
    }
    (head, tail)
}

/// CPython 3.12 `posixpath._joinrealpath(path, rest, strict=False, seen)`。
fn join_realpath(
    mut path: Vec<u8>,
    rest: &[u8],
    seen: &mut std::collections::HashMap<Vec<u8>, Option<Vec<u8>>>,
) -> (Vec<u8>, bool) {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let mut rest: &[u8] = rest;
    if rest.first() == Some(&b'/') {
        rest = &rest[1..];
        path = b"/".to_vec();
    }
    while !rest.is_empty() {
        let (name, tail) = match rest.iter().position(|&c| c == b'/') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, &b""[..]),
        };
        rest = tail;
        if name.is_empty() || name == b"." {
            continue;
        }
        if name == b".." {
            if path.is_empty() {
                path = b"..".to_vec();
            } else {
                let (head, last) = psplit(&path);
                path = head;
                if last == b".." {
                    path = pjoin(&pjoin(&path, b".."), b"..");
                }
            }
            continue;
        }
        let newpath = pjoin(&path, name);
        let is_link = std::fs::symlink_metadata(OsStr::from_bytes(&newpath))
            .is_ok_and(|m| m.file_type().is_symlink());
        if !is_link {
            path = newpath;
            continue;
        }
        if let Some(cached) = seen.get(&newpath) {
            match cached {
                Some(p) => {
                    path = p.clone();
                    continue;
                }
                // symlink 迴圈：已解析部分＋其餘原樣。
                None => return (pjoin(&newpath, rest), false),
            }
        }
        seen.insert(newpath.clone(), None);
        let Ok(target) = std::fs::read_link(OsStr::from_bytes(&newpath)) else {
            return (pjoin(&newpath, rest), false);
        };
        let (resolved, ok) = join_realpath(path, target.as_os_str().as_bytes(), seen);
        if !ok {
            return (pjoin(&resolved, rest), false);
        }
        seen.insert(newpath, Some(resolved.clone()));
        path = resolved;
    }
    (path, true)
}

/// `os.path.realpath(strict=False)`：逐段解析 symlink（懸空連結亦依其內容展開），不存在的段原樣接上。
/// 呼叫端只傳絕對路徑（sysfs root 下），`abspath` 的 cwd 基底不適用。
fn realpath_lenient(path: &Path) -> PathBuf {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let (resolved, _) = join_realpath(
        Vec::new(),
        path.as_os_str().as_bytes(),
        &mut std::collections::HashMap::new(),
    );
    PathBuf::from(std::ffi::OsString::from_vec(resolved))
}

impl SysfsUsbTopology {
    pub(crate) fn usb_identity(&self, real_path: &str) -> Option<String> {
        use std::os::unix::fs::MetadataExt;
        let name = real_path.strip_prefix("/dev/").filter(|s| !s.is_empty() && !s.contains('/'))?;
        let root = self.root.canonicalize().ok()?;
        let tty = root.join("class/tty").join(name).join("device").canonicalize().ok()?;
        if !tty.starts_with(root.join("devices")) { return None; }
        let device = tty.ancestors().find(|p| p.file_name().and_then(|s| s.to_str()).is_some_and(is_busid))?;
        let busid = device.file_name()?.to_str()?;
        if root.join("bus/usb/devices").join(busid).canonicalize().ok()?.as_path() != device { return None; }
        let metadata = device.metadata().ok()?;
        let tty_meta = tty.metadata().ok()?;
        let number = std::fs::read_to_string(device.join("devnum")).ok()?;
        let serial = std::fs::read_to_string(device.join("serial")).unwrap_or_default();
        Some(format!("{busid}:{}:{}:{}:{}:{}", metadata.dev(), metadata.ino(), tty_meta.ino(), number.trim(), serial.trim()))
    }
    pub fn prepare_reset(&self, real_path: &str) -> Result<Box<dyn crate::usb_reset::UsbReset>, crate::usb_reset::UsbResetError> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use crate::usb_reset::UsbResetError;
        // 重置與提示不同：不能沿用 lenient realpath，也不能接受懸空連結或由名稱猜 busid。
        let unavailable = || UsbResetError::unavailable("找不到可驗證的 USB busid（非 USB 或 sysfs 不可讀）");
        let name = real_path.strip_prefix("/dev/").filter(|s| !s.is_empty() && !s.contains('/') && *s != "." && *s != "..").ok_or_else(unavailable)?;
        let root = self.root.canonicalize().map_err(|_| unavailable())?;
        let tty = root.join("class/tty").join(name).join("device").canonicalize().map_err(|_| unavailable())?;
        if !tty.starts_with(root.join("devices")) { return Err(unavailable()); }
        let device = tty.ancestors().find(|p| p.file_name().and_then(|s| s.to_str()).is_some_and(is_busid)).ok_or_else(unavailable)?;
        let busid = device.file_name().unwrap().to_str().unwrap().to_string();
        let link = root.join("bus/usb/devices").join(&busid);
        if link.canonicalize().ok().as_deref() != Some(device) { return Err(unavailable()); }
        // USB 裝置即使只有一個 session，也可能有另一個尚未綁定的序列埠。
        let mut ports = Vec::new();
        for entry in std::fs::read_dir(root.join("class/tty")).map_err(|_| unavailable())? {
            let entry = entry.map_err(|_| unavailable())?;
            if entry.path().join("device").canonicalize().is_ok_and(|p| p.starts_with(device)) {
                ports.push(format!("/dev/{}", entry.file_name().to_string_lossy()));
            }
        }
        crate::ordered::stable_sort(&mut ports);
        ports.dedup();
        if !ports.iter().any(|p| p == real_path) { return Err(unavailable()); }
        let auth = device.join("authorized");
        let metadata = std::fs::symlink_metadata(&auth).map_err(|_| unavailable())?;
        if !metadata.is_file() || metadata.file_type().is_symlink() { return Err(unavailable()); }
        let denied = || crate::usb_reset::UsbResetError { code: "USB_RESET_PERMISSION_DENIED", message: "沒有 authorized 寫入權限；未變更裝置".into(), exit_code: 1 };
        if metadata.permissions().mode() & 0o222 == 0 { return Err(denied()); }
        let file = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&auth).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied { denied() } else { UsbResetError::failed(e.to_string()) }
        })?;
        let identity = self.usb_identity(real_path).ok_or_else(unavailable)?;
        Ok(Box::new(AuthorizedReset { file, auth, link, device: device.to_path_buf(), busid, ports,
            topology: self.clone(), real_path: real_path.to_string(), identity }))
    }

}

impl UsbTopology for SysfsUsbTopology {
    fn usb_busid(&self, real_path: &str) -> Option<String> {
        if real_path.is_empty() {
            return None;
        }
        // `os.path.basename`：最後一個 `/` 之後。
        let name = real_path.rsplit('/').next().unwrap_or("");
        if name.is_empty() {
            return None;
        }
        let link = self.root.join("class/tty").join(name).join("device");
        let resolved = realpath_lenient(&link);
        let text = resolved.to_string_lossy().into_owned();
        text.rsplit('/')
            .find(|seg| is_busid(seg))
            .map(str::to_string)
    }
}

/// 保留開檔時的 inode，且每次切換前重核拓樸；不建立任何 sysfs 檔案。
struct AuthorizedReset {
    topology: SysfsUsbTopology,
    real_path: String,
    identity: String,
    file: std::fs::File,
    auth: PathBuf,
    link: PathBuf,
    device: PathBuf,
    busid: String,
    ports: Vec<String>,
}
impl crate::usb_reset::UsbReset for AuthorizedReset {
    fn busid(&self) -> &str { &self.busid }
    fn ports(&self) -> &[String] { &self.ports }
    fn reset(&mut self) -> Result<(), crate::usb_reset::UsbResetError> {
        use std::os::unix::fs::MetadataExt;
        let fail = |e: std::io::Error| crate::usb_reset::UsbResetError::failed(e.to_string());
        if self.topology.usb_identity(&self.real_path).as_ref() != Some(&self.identity)
            || self.link.canonicalize().ok().as_ref() != Some(&self.device) {
            return Err(crate::usb_reset::UsbResetError::unavailable("USB 拓樸已改變，取消重置"));
        }
        let current = std::fs::symlink_metadata(&self.auth).map_err(fail)?;
        let opened = self.file.metadata().map_err(fail)?;
        if current.file_type().is_symlink() || current.dev() != opened.dev() || current.ino() != opened.ino() {
            return Err(crate::usb_reset::UsbResetError::unavailable("authorized 已被替換，取消重置"));
        }
        toggle_authorized(&mut self.file).map_err(fail)
    }
}

fn toggle_authorized(file: &mut (impl std::io::Write + std::io::Seek)) -> std::io::Result<()> {
    use std::io::SeekFrom;
    file.seek(SeekFrom::Start(0))?;
    let off = file.write_all(b"0");
    // 即使停用寫入失敗，也盡力恢復原裝置；任一失敗均回非零，不宣稱已恢復。
    let on = file.seek(SeekFrom::Start(0)).and_then(|_| file.write_all(b"1"));
    off.and(on)
}

#[cfg(test)]
mod reset_tests {
    use std::io::{self, Seek, SeekFrom, Write};
    #[derive(Default)]
    struct Writes { bytes: Vec<Vec<u8>>, seeks: Vec<SeekFrom>, fail_off: bool }
    impl Write for Writes {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.push(bytes.to_vec());
            if self.fail_off && bytes == b"0" { Err(io::Error::other("停用失敗")) } else { Ok(bytes.len()) }
        }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }
    impl Seek for Writes {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> { self.seeks.push(position); Ok(0) }
    }
    /// T4、T8：只在記憶體記錄每次寫入，精確斷言 0 → 1，不接觸任何 sysfs。
    #[test]
    fn t4_authorized_writes_zero_then_one() {
        let mut writes = Writes::default();
        super::toggle_authorized(&mut writes).unwrap();
        assert_eq!(writes.bytes, [b"0", b"1"]);
        assert_eq!(writes.seeks, [SeekFrom::Start(0), SeekFrom::Start(0)]);
    }
    /// T4：停用寫入失敗仍嘗試恢復，但整個操作必須失敗。
    #[test]
    fn t4_failed_off_still_attempts_on_and_returns_failure() {
        let mut writes = Writes { fail_off: true, ..Default::default() };
        assert!(super::toggle_authorized(&mut writes).is_err());
        assert_eq!(writes.bytes, [b"0", b"1"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::fs::symlink;

    #[test]
    fn usb_posix_path_helpers_symlink_cycles_and_empty_names() {
        assert_eq!(pjoin(b"/a", b"/abs"), b"/abs");
        assert_eq!(psplit(b"/a/b///c"), (b"/a/b".to_vec(), b"c".to_vec()));

        let dir = tempfile::tempdir().unwrap();
        let topo = SysfsUsbTopology::with_root(dir.path());
        assert_eq!(topo.usb_busid(""), None);
        assert_eq!(topo.usb_busid("/dev/"), None);

        // join_realpath 覆蓋空基底的 ".."、多層 "../.."、已快取 symlink 與循環 symlink。
        let (rel_up, ok_up) = join_realpath(Vec::new(), b"../../x", &mut HashMap::new());
        assert!(ok_up);
        assert_eq!(rel_up, b"../..".to_vec().into_iter().chain(b"/x".iter().copied()).collect::<Vec<u8>>());

        let target_dir = dir.path().join("devices/1-2.3/1-2.3:1.0");
        std::fs::create_dir_all(&target_dir).unwrap();
        let cached_link = dir.path().join("link_to_target");
        symlink(&target_dir, &cached_link).unwrap();
        // 兩個連續引用同一 symlink 路徑觸發 seen 快取（先預填 seen 驗證快取命中路徑）。
        let mut seen = HashMap::new();
        let link_bytes = cached_link.as_os_str().as_encoded_bytes().to_vec();
        let (first_res, ok1) = join_realpath(Vec::new(), &link_bytes, &mut seen);
        assert!(ok1);
        assert!(seen.get(&link_bytes).is_some());
        let (second_res, ok2) = join_realpath(Vec::new(), &link_bytes, &mut seen);
        assert!(ok2);
        assert_eq!(first_res, second_res);

        // 循環 symlink：a -> b，b -> a。
        let loop_a = dir.path().join("loop_a");
        let loop_b = dir.path().join("loop_b");
        symlink(&loop_b, &loop_a).unwrap();
        symlink(&loop_a, &loop_b).unwrap();
        let (_, ok_loop) = join_realpath(
            Vec::new(),
            loop_a.as_os_str().as_encoded_bytes(),
            &mut HashMap::new(),
        );
        assert!(!ok_loop);

        // 透過多層 .. 連到真實 sysfs 結構，確認正確擷取 busid。
        let tty_dir = dir.path().join("class/tty/ttyUSB9");
        std::fs::create_dir_all(&tty_dir).unwrap();
        symlink("../../../devices/1-2.3/1-2.3:1.0", tty_dir.join("device")).unwrap();
        assert_eq!(topo.usb_busid("/dev/ttyUSB9"), Some("1-2.3".into()));
    }
}
