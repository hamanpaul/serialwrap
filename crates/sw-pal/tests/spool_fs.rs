//! 0.5.3 D2 P1／P5：落地檔目錄的 POSIX 實作（權限、收緊、符號連結拒絕、鎖、只碰本人的一般檔案）。
#![cfg(unix)]

use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;

use sw_pal::spool_fs::{native, SpoolOpenError, LOCK_FILE_NAME};

fn mode(p: &Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().mode() & 0o7777
}

#[test]
fn p1_creates_dir_0700_and_files_0600() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("spool");
    let d = native().open_dir(&dir).expect("open_dir");
    assert_eq!(mode(&dir), 0o700, "目錄 0700");
    assert_eq!(mode(&dir.join(LOCK_FILE_NAME)), 0o600, "鎖檔 0600");
    let mut w = d.create("swsp-1-c1.spool").expect("create");
    w.append(b"hello ").unwrap();
    w.append("中文".as_bytes()).unwrap();
    drop(w);
    let f = dir.join("swsp-1-c1.spool");
    assert_eq!(mode(&f), 0o600, "落地檔 0600");
    assert_eq!(std::fs::read(&f).unwrap(), "hello 中文".as_bytes());
    assert_eq!(d.read_at("swsp-1-c1.spool", 6, 6).unwrap(), "中文".as_bytes());
    assert_eq!(d.list_owned_files().unwrap(), vec!["swsp-1-c1.spool".to_string()]);
}

#[test]
fn p1_existing_wider_or_narrower_dir_is_set_to_0700() {
    for initial in [0o755, 0o777, 0o711, 0o500] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("spool");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(initial)).unwrap();
        let d = native().open_dir(&dir).expect("open_dir");
        assert_eq!(mode(&dir), 0o700, "初始 {initial:o} 收緊為 0700");
        d.create("swsp-1-o1.spool").expect("收緊後可寫");
    }
}

#[test]
fn p1_symlinked_dir_is_rejected_and_target_untouched() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("elsewhere");
    std::fs::create_dir(&target).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dir = root.path().join("spool");
    symlink(&target, &dir).unwrap();
    match native().open_dir(&dir) {
        Err(SpoolOpenError::Rejected(reason)) => assert!(reason.contains("符號連結"), "{reason}"),
        Err(other) => panic!("應拒絕符號連結：{other:?}"),
        Ok(_) => panic!("應拒絕符號連結"),
    }
    assert_eq!(mode(&target), 0o755, "連結目標的權限不動");
    assert!(std::fs::read_dir(&target).unwrap().next().is_none(), "連結目標內不建立任何檔案");
}

#[test]
fn p1_non_directory_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("spool");
    std::fs::write(&dir, b"x").unwrap();
    assert!(matches!(native().open_dir(&dir), Err(SpoolOpenError::Rejected(_))));
    assert_eq!(std::fs::read(&dir).unwrap(), b"x");
}

#[test]
fn p1_symlinked_lock_file_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("spool");
    std::fs::create_dir(&dir).unwrap();
    let victim = root.path().join("victim");
    std::fs::write(&victim, b"keep").unwrap();
    symlink(&victim, dir.join(LOCK_FILE_NAME)).unwrap();
    assert!(matches!(native().open_dir(&dir), Err(SpoolOpenError::Rejected(_))));
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
}

#[test]
fn p5_second_open_is_locked_until_first_dropped() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("spool");
    let first = native().open_dir(&dir).expect("first");
    first.create("swsp-1-c1.spool").unwrap();
    assert!(matches!(native().open_dir(&dir), Err(SpoolOpenError::Locked)), "沒搶到鎖");
    assert!(dir.join("swsp-1-c1.spool").exists(), "沒搶到鎖的一方不碰檔案");
    drop(first);
    native().open_dir(&dir).expect("第一個放鎖後可取得");
}

#[test]
fn p1_create_never_follows_or_overwrites() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("spool");
    let d = native().open_dir(&dir).unwrap();
    let victim = root.path().join("victim");
    std::fs::write(&victim, b"keep").unwrap();
    symlink(&victim, dir.join("swsp-1-c2.spool")).unwrap();
    assert!(d.create("swsp-1-c2.spool").is_err(), "名稱是符號連結：不跟隨");
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    d.create("swsp-1-c3.spool").unwrap();
    assert!(d.create("swsp-1-c3.spool").is_err(), "已存在：不覆寫");
    assert!(d.create("../escape").is_err());
    assert!(d.create("a/b").is_err());
}

#[test]
fn p5_remove_and_list_only_touch_owned_regular_files() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("spool");
    let d = native().open_dir(&dir).unwrap();
    let victim = root.path().join("victim");
    std::fs::write(&victim, b"keep").unwrap();
    symlink(&victim, dir.join("swsp-1-c9.spool")).unwrap();
    std::fs::create_dir(dir.join("swsp-1-ca.spool")).unwrap();
    d.create("swsp-1-cb.spool").unwrap();
    let mut listed = d.list_owned_files().unwrap();
    listed.sort();
    assert_eq!(listed, vec!["swsp-1-cb.spool".to_string()], "只列本人的一般檔案（不含鎖檔、連結、目錄）");
    assert!(d.remove("swsp-1-c9.spool").is_err(), "符號連結不刪");
    assert!(std::fs::symlink_metadata(dir.join("swsp-1-c9.spool")).is_ok());
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    assert!(d.remove("swsp-1-ca.spool").is_err(), "目錄不刪");
    assert!(dir.join("swsp-1-ca.spool").is_dir());
    d.remove("swsp-1-cb.spool").unwrap();
    assert!(!dir.join("swsp-1-cb.spool").exists());
    d.remove("swsp-1-cb.spool").expect("不存在視為成功");
    assert!(d.read_at("swsp-1-c9.spool", 0, 1).is_err(), "讀取不跟隨符號連結");
}

#[test]
fn p1_read_shorter_file_is_an_error() {
    let root = tempfile::tempdir().unwrap();
    let d = native().open_dir(&root.path().join("spool")).unwrap();
    let mut w = d.create("swsp-1-c1.spool").unwrap();
    w.append(b"abc").unwrap();
    let e = d.read_at("swsp-1-c1.spool", 1, 5).expect_err("檔案較短");
    assert!(e.py_message.contains("內容不足"), "{}", e.py_message);
}

#[test]
fn p1_operations_follow_the_opened_dir_not_the_path() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("spool");
    let d = native().open_dir(&dir).unwrap();
    // 開啟後把路徑換成指向別處的符號連結：操作仍落在原本開啟的目錄。
    let moved = root.path().join("moved");
    std::fs::rename(&dir, &moved).unwrap();
    let other = root.path().join("other");
    std::fs::create_dir(&other).unwrap();
    symlink(&other, &dir).unwrap();
    d.create("swsp-1-c1.spool").unwrap();
    assert!(moved.join("swsp-1-c1.spool").exists());
    assert!(std::fs::read_dir(&other).unwrap().next().is_none());
    assert_eq!(std::fs::symlink_metadata(&moved).unwrap().uid(), my_uid());
}

fn my_uid() -> u32 {
    std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0)
}

/// P5（審查 V053-aba4d8d-10）：`Spool::shutdown()` 清完落地檔即釋放目錄鎖。舊 daemon 停止後、行程結束前，新 daemon
/// 開啟同一個目錄時取得鎖，不會整個生命週期都退回記憶體；新 daemon 的檔案不被舊實例碰到。
#[test]
fn p5_shutdown_releases_the_dir_lock_before_process_exit() {
    use std::sync::{Arc, Mutex};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("spool");
    let warns: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = warns.clone();
    let warn: sw_pal::spool::Warn = Arc::new(move |m| sink.lock().unwrap().push(m));
    let fs = native();
    let old = sw_pal::spool::Spool::open(&*fs, &dir, warn.clone()).expect("舊 daemon 開啟");
    old.shutdown();
    // 舊實例仍存活（例如行程結束前還在等記錄檔寫完）。
    let new = sw_pal::spool::Spool::open(&*fs, &dir, warn.clone());
    assert!(new.is_some(), "舊 daemon 停止後新 daemon 取得目錄鎖：{:?}", warns.lock().unwrap());
    // 新 daemon 寫了一個落地檔之後，舊實例收尾（再呼叫一次 shutdown、放掉）不得刪掉它。
    std::fs::write(dir.join("swsp-ffff-c1.spool"), b"new").unwrap();
    old.shutdown();
    drop(old);
    assert_eq!(std::fs::read(dir.join("swsp-ffff-c1.spool")).unwrap(), b"new", "舊實例不碰新 daemon 的檔");
    drop(new);
}


/// P5：`SpoolDir::release()` 之後不再建立、刪除或列出目錄內的檔案（鎖已交出，目錄可能已屬於另一個 daemon）。
#[test]
fn p5_released_dir_refuses_create_remove_and_list() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("spool");
    let d = native().open_dir(&dir).unwrap();
    d.create("swsp-1-c1.spool").unwrap();
    d.release();
    let other = native().open_dir(&dir).expect("釋放後另一方取得鎖");
    assert!(d.create("swsp-1-c2.spool").is_err(), "釋放後不建檔");
    assert!(!dir.join("swsp-1-c2.spool").exists());
    assert!(d.remove("swsp-1-c1.spool").is_err(), "釋放後不刪檔");
    assert!(dir.join("swsp-1-c1.spool").exists());
    assert!(d.list_owned_files().is_err(), "釋放後不列目錄");
    d.release();
    other.remove("swsp-1-c1.spool").expect("持鎖者照常刪除");
}
