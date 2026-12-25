//! issue 444（BC-49，規則 W1～W5）：WAL／mirror 檔只有擁有者可讀的 PAL 層測試（POSIX；Windows 見 `fs_ops/windows.rs`）。

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use sw_pal::{native, WalFile};

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o7777
}

fn write_line(file: &mut Box<dyn WalFile>, bytes: &[u8]) {
    file.write_all_flush(bytes).unwrap();
}

/// 測試必要能力缺少（例如檔案系統不支援 POSIX ACL）：預設讓測試失敗，避免「情境根本沒執行」卻顯示 PASS；
/// 只有明知環境不支援、並設定 `SW_TEST_ALLOW_MISSING_CAPS=1` 時才略過，且輸出機器可辨的 `INSUFFICIENT-EVIDENCE` 標記。
fn missing_capability(what: &str, error: std::io::Error) {
    if std::env::var("SW_TEST_ALLOW_MISSING_CAPS").as_deref() == Ok("1") {
        eprintln!("INSUFFICIENT-EVIDENCE: 缺少測試必要能力，情境未執行：{what}：{error}");
        return;
    }
    panic!("缺少測試必要能力（情境無法執行，不得視為通過）：{what}：{error}；明知環境不支援時可設 SW_TEST_ALLOW_MISSING_CAPS=1 略過");
}

/// 切換 umask 的測試互斥（umask 為行程全域狀態）。
static UMASK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// W1：umask 000 時新建的檔案仍是 0600。
#[test]
fn w1_new_file_is_0600_even_with_umask_000() {
    let _guard = UMASK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let wal = dir.path().join("raw.wal.ndjson");
    let mirror = dir.path().join("raw.mirror.log");
    // 安全性：umask 只影響本行程後續建檔；用完立即還原，且持有互斥避免與其他測試交錯。
    let old = unsafe { libc::umask(0) };
    let fs = native().wal_fs;
    let a = fs.open_append(&wal);
    let b = fs.open_append(&mirror);
    unsafe { libc::umask(old) };
    let mut a = a.unwrap();
    let mut b = b.unwrap();
    write_line(&mut a, b"{}\n");
    write_line(&mut b, b"x");
    assert_eq!(mode(&wal), 0o600);
    assert_eq!(mode(&mirror), 0o600);
}

/// W1：目錄有預設 ACL（授予群組讀取）時，新建檔仍只有擁有者可讀，沒有殘留的延伸讀取權限。
#[cfg(target_os = "linux")]
#[test]
fn w1_new_file_ignores_directory_default_acl() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("wal");
    fs::create_dir(&sub).unwrap();
    // POSIX ACL xattr v2：owner rwx、group r-x、具名 gid 0 r-x、mask r-x、other ---。
    let mut acl = [0u8; 44];
    acl[0..4].copy_from_slice(&2u32.to_le_bytes());
    let entries: [(u16, u16, u32); 5] = [
        (0x01, 7, u32::MAX),
        (0x04, 5, u32::MAX),
        (0x08, 5, 0),
        (0x10, 5, u32::MAX),
        (0x20, 0, u32::MAX),
    ];
    for (i, (tag, perm, id)) in entries.into_iter().enumerate() {
        let off = 4 + i * 8;
        acl[off..off + 2].copy_from_slice(&tag.to_le_bytes());
        acl[off + 2..off + 4].copy_from_slice(&perm.to_le_bytes());
        acl[off + 4..off + 8].copy_from_slice(&id.to_le_bytes());
    }
    let c = CString::new(sub.as_os_str().as_bytes()).unwrap();
    // 安全性：路徑與名稱為 NUL 結尾，acl 於呼叫期間有效。
    let rc = unsafe {
        libc::setxattr(
            c.as_ptr(),
            b"system.posix_acl_default\0".as_ptr().cast(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        )
    };
    if rc != 0 {
        // 必要能力缺少不得讓測試以 PASS 收場：預設失敗；明知環境不支援才以環境變數明確允許略過（輸出機器可辨標記）。
        missing_capability("POSIX 預設 ACL（setxattr system.posix_acl_default）", std::io::Error::last_os_error());
        return;
    }
    let wal = sub.join("raw.wal.ndjson");
    let mut f = native().wal_fs.open_append(&wal).unwrap();
    write_line(&mut f, b"x\n");
    assert_eq!(mode(&wal), 0o600);
    let cw = CString::new(wal.as_os_str().as_bytes()).unwrap();
    // 安全性：同上；null buffer 只查詢長度。
    let size = unsafe {
        libc::getxattr(
            cw.as_ptr(),
            b"system.posix_acl_access\0".as_ptr().cast(),
            std::ptr::null_mut(),
            0,
        )
    };
    assert!(size < 0, "不得殘留繼承自目錄預設 ACL 的延伸讀取權限");
}

/// W1：輪替（改名）後下一次開檔建立的新檔也是 0600；歸檔檔維持 0600。
#[test]
fn w1_file_created_after_rotation_is_0600() {
    let dir = tempfile::tempdir().unwrap();
    let wal = dir.path().join("raw.wal.ndjson");
    let fs_ = native().wal_fs;
    let mut f = fs_.open_append(&wal).unwrap();
    write_line(&mut f, b"first\n");
    f.close().unwrap();
    let archived = fs_
        .rename_noreplace_or_suffix(&wal, &dir.path().join("raw.wal.ndjson.20261015-030617"))
        .unwrap();
    let mut f = fs_.open_append(&wal).unwrap();
    write_line(&mut f, b"second\n");
    assert_eq!(mode(&wal), 0o600);
    assert_eq!(mode(&archived), 0o600);
}

/// W1：外部刪檔後重建的新檔也是 0600。
#[test]
fn w1_file_recreated_after_external_delete_is_0600() {
    let _guard = UMASK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let wal = dir.path().join("raw.wal.ndjson");
    let fs_ = native().wal_fs;
    let f = fs_.open_append(&wal).unwrap();
    f.close().unwrap();
    fs::remove_file(&wal).unwrap();
    let old = unsafe { libc::umask(0) };
    let again = fs_.open_append(&wal);
    unsafe { libc::umask(old) };
    let mut again = again.unwrap();
    write_line(&mut again, b"x\n");
    assert_eq!(mode(&wal), 0o600);
}

/// W2：既有 0644 檔案開檔時收緊為 0600，內容與 inode 不變，且可繼續附加。
#[test]
fn w2_existing_0644_file_is_tightened_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let wal = dir.path().join("raw.wal.ndjson");
    fs::write(&wal, b"old\n").unwrap();
    fs::set_permissions(&wal, fs::Permissions::from_mode(0o644)).unwrap();
    let ino = fs::metadata(&wal).unwrap().ino();
    let mut f = native().wal_fs.open_append(&wal).unwrap();
    assert_eq!(mode(&wal), 0o600);
    assert_eq!(fs::metadata(&wal).unwrap().ino(), ino);
    assert_eq!(fs::read(&wal).unwrap(), b"old\n");
    write_line(&mut f, b"new\n");
    assert_eq!(fs::read(&wal).unwrap(), b"old\nnew\n");
}

/// W2：已是 0600 的既有檔不變。
#[test]
fn w2_existing_0600_file_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let wal = dir.path().join("raw.mirror.log");
    fs::write(&wal, b"old").unwrap();
    fs::set_permissions(&wal, fs::Permissions::from_mode(0o600)).unwrap();
    let ino = fs::metadata(&wal).unwrap().ino();
    let mut f = native().wal_fs.open_append(&wal).unwrap();
    write_line(&mut f, b"+");
    assert_eq!(mode(&wal), 0o600);
    assert_eq!(fs::metadata(&wal).unwrap().ino(), ino);
    assert_eq!(fs::read(&wal).unwrap(), b"old+");
}

fn expect_rejected(path: &Path, why: &str) {
    let err = match native().wal_fs.open_append(path) {
        Ok(_) => panic!("{why}：必須拒絕"),
        Err(e) => e,
    };
    assert!(
        err.py_message.contains(&path.display().to_string()),
        "{why}：錯誤須寫明路徑，實際 {err:?}"
    );
    assert!(
        err.py_message.contains(why),
        "{why}：錯誤須寫明原因，實際 {err:?}"
    );
}

/// W4：檔案本身是符號連結（指向既有檔或懸空）→ 拒絕，且不動被指向的檔案。
#[test]
fn w4_symlink_file_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.txt");
    fs::write(&target, b"keep").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    let link = dir.path().join("raw.wal.ndjson");
    symlink(&target, &link).unwrap();
    expect_rejected(&link, "符號連結");
    assert_eq!(fs::read(&target).unwrap(), b"keep");
    assert_eq!(mode(&target), 0o644, "被指向的檔案不得被收緊或寫入");

    let dangling = dir.path().join("raw.mirror.log");
    symlink(dir.path().join("missing"), &dangling).unwrap();
    expect_rejected(&dangling, "符號連結");
    assert!(!dir.path().join("missing").exists(), "不得透過懸空連結建檔");
}

/// W4：目錄 → 拒絕。
#[test]
fn w4_directory_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("raw.wal.ndjson");
    fs::create_dir(&sub).unwrap();
    expect_rejected(&sub, "目錄");
}

fn mkfifo(path: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).unwrap();
    // 安全性：路徑 NUL 結尾。
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

/// W4：FIFO（有或沒有讀取端）→ 拒絕且不阻塞。
#[test]
fn w4_fifo_is_rejected_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("raw.wal.ndjson");
    mkfifo(&fifo);
    let (tx, rx) = mpsc::channel();
    let path = fifo.clone();
    std::thread::spawn(move || {
        let r = native().wal_fs.open_append(&path).map(|_| ());
        tx.send(r).ok();
    });
    let result = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("開啟 FIFO 不得阻塞");
    let err = result.expect_err("FIFO 必須拒絕");
    assert!(err.py_message.contains(&fifo.display().to_string()), "{err:?}");

    // 有讀取端時 open 會成功，之後以型別檢查拒絕。
    let reader = fs::OpenOptions::new()
        .read(true)
        .custom_flags_nonblock()
        .open(&fifo)
        .unwrap();
    let err = match native().wal_fs.open_append(&fifo) {
        Ok(_) => panic!("有讀取端的 FIFO 也必須拒絕"),
        Err(e) => e,
    };
    assert!(err.py_message.contains("FIFO"), "{err:?}");
    drop(reader);
}

trait NonblockExt {
    fn custom_flags_nonblock(&mut self) -> &mut Self;
}
impl NonblockExt for fs::OpenOptions {
    fn custom_flags_nonblock(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.custom_flags(libc::O_NONBLOCK)
    }
}

/// W4：FIFO 路徑的唯讀開檔（daemon 啟動掃描）也不得阻塞，並回報錯誤。
#[test]
fn w4_open_read_on_fifo_does_not_block() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("raw.wal.ndjson");
    mkfifo(&fifo);
    let (tx, rx) = mpsc::channel();
    let path = fifo.clone();
    std::thread::spawn(move || {
        let r = native().wal_fs.open_read(&path).map(|_| ());
        tx.send(r).ok();
    });
    let result = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("讀取 FIFO 不得阻塞");
    assert!(result.is_err());
}

/// W4：WAL 目錄本身是符號連結 → 照常可用。
#[test]
fn w4_symlinked_directory_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    symlink(&real, &link).unwrap();
    let wal = link.join("raw.wal.ndjson");
    let mut f = native().wal_fs.open_append(&wal).unwrap();
    write_line(&mut f, b"x\n");
    assert_eq!(fs::read(real.join("raw.wal.ndjson")).unwrap(), b"x\n");
    assert_eq!(mode(&real.join("raw.wal.ndjson")), 0o600);
}

/// W4（讀取端）：檔案本身是符號連結 → 唯讀開檔也拒絕，不採用連結指向的另一份 WAL（啟動掃描與 `wal export` 的入口）。
#[test]
fn w4_open_read_rejects_symlink_file() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("other.wal");
    fs::write(&target, b"{\"seq\":41}\n").unwrap();
    let link = dir.path().join("raw.wal.ndjson");
    symlink(&target, &link).unwrap();
    let err = native()
        .wal_fs
        .open_read(&link)
        .map(|_| ())
        .expect_err("符號連結不得被當成 WAL 讀取");
    assert!(err.py_message.contains("符號連結"), "{err:?}");
    assert!(err.py_message.contains(&link.display().to_string()), "{err:?}");

    // 懸空連結同樣拒絕（不得當成「檔案不存在」）。
    let dangling = dir.path().join("raw.mirror.log");
    symlink(dir.path().join("missing"), &dangling).unwrap();
    assert!(native().wal_fs.open_read(&dangling).is_err());
}

/// W4（讀取端）：目錄 → 錯誤寫明路徑與原因（Python 風格 `[Errno 21] Is a directory: '<path>'`）；父目錄是符號連結照常可讀。
#[test]
fn w4_open_read_directory_error_names_path_and_symlinked_parent_works() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("raw.wal.ndjson");
    fs::create_dir(&sub).unwrap();
    let err = native()
        .wal_fs
        .open_read(&sub)
        .map(|_| ())
        .expect_err("目錄必須拒絕");
    assert!(err.py_message.contains("Is a directory"), "{err:?}");
    assert!(err.py_message.contains(&sub.display().to_string()), "{err:?}");

    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("raw.wal.ndjson"), b"x\n").unwrap();
    let link = dir.path().join("link");
    symlink(&real, &link).unwrap();
    let file = native()
        .wal_fs
        .open_read(&link.join("raw.wal.ndjson"))
        .unwrap()
        .expect("父目錄是符號連結時應可讀");
    assert_eq!(file.len().unwrap(), 2);
}
