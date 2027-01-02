//! `spool`、`spool_fs` 與 POSIX `PosixSpoolDir` 的落盤、批次寫入、失敗退回記憶體、
//! 損毀偵測、刪除重試與安全邊界補測。
#![cfg(feature = "test-fakes")]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sw_pal::spool::{
    is_spool_file_name, ChunkStore, OutputBlob, Spool, SpoolOptions, SpoolReadError,
    HEAP_TRIM_AFTER_BYTES, MAX_QUEUED_OUTPUTS,
};
use sw_pal::spool_fs::fault::{FaultPlan, FaultSpoolFs};
use sw_pal::spool_fs::{self, SpoolDir, SpoolFs, SpoolOpenError, SpoolWrite};
use sw_pal::traits::{PalError, PalErrorKind, PalResult};

fn warn_sink() -> (Arc<Mutex<Vec<String>>>, Arc<dyn Fn(String) + Send + Sync>) {
    let list: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let out = Arc::clone(&list);
    (
        list,
        Arc::new(move |msg| {
            out.lock().unwrap().push(msg);
        }),
    )
}

#[test]
fn spool_name_validation_open_errors_and_debug_display() {
    assert!(is_spool_file_name("swsp-1a2b-c1.spool"));
    assert!(is_spool_file_name("swsp-deadbeef-o9f.spool"));
    assert!(!is_spool_file_name("lock"));
    assert!(!is_spool_file_name("swsp-nohyphen.spool"));
    assert!(!is_spool_file_name("swsp-1a2b-x1.spool"));
    assert!(!is_spool_file_name("swsp-1A2B-c1.spool"));
    assert!(!is_spool_file_name("swsp--c1.spool"));
    assert!(!is_spool_file_name("swsp-1a-c.spool"));

    // SpoolOpenError Display 三變體。
    assert!(SpoolOpenError::Locked.to_string().contains("另一個 daemon"));
    assert_eq!(SpoolOpenError::Rejected("bad dir".into()).to_string(), "bad dir");
    assert_eq!(
        SpoolOpenError::Io(PalError::plain(PalErrorKind::Io, "io err")).to_string(),
        "io err"
    );

    // 無法使用目錄（不存在的深層父目錄）與已被鎖定目錄的 WARNING。
    let tmp = tempfile::tempdir().unwrap();
    let native = spool_fs::native();
    let (warns, warn) = warn_sink();
    let missing_parent = tmp.path().join("does-not-exist/spool");
    assert!(Spool::open(&*native, &missing_parent, warn.clone()).is_none());
    assert!(warns.lock().unwrap().iter().any(|w| w.contains("無法使用落地檔目錄")));

    let dir = tmp.path().join("spool-lock");
    let first = Spool::open(&*native, &dir, warn.clone()).expect("第一次開目錄應成功");
    assert!(format!("{first:?}").contains("Spool"));
    assert!(Spool::open(&*native, &dir, warn.clone()).is_none());
    assert!(warns.lock().unwrap().iter().any(|w| w.contains("已由另一個 daemon 使用")));

    // shutdown 冪等。
    first.shutdown();
    first.shutdown();
    assert!(first.is_closed());
}

/// 重試刪檔期間寫入執行緒仍在做事，`wait_idle` 不得回報閒置；否則呼叫端會在警告寫出前就檢查。
/// 在警告回呼裡卡住寫入執行緒，讓它確定停在重試途中。
#[test]
fn wait_idle_covers_a_delete_retry_in_progress() {
    let tmp = tempfile::tempdir().unwrap();
    let plan = FaultPlan::new();
    let fs = FaultSpoolFs::new(spool_fs::native(), plan.clone());
    let (entered_tx, entered) = std::sync::mpsc::channel::<String>();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let warn: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |msg| {
        let _ = entered_tx.send(msg);
        // 測試先失敗時 `release` 會被釋放，這裡收到 Err 就繼續，不會卡住執行緒。
        let _ = release_rx.lock().unwrap().recv();
    });
    let opts = SpoolOptions { segment_bytes: 64, output_min_bytes: 8, writer_idle: Duration::from_secs(60) };
    let spool = Spool::open_with(&*fs, &tmp.path().join("spool-retry"), warn, opts).unwrap();
    let store = ChunkStore::new("cmd-retry", Some(spool.clone()));
    store.push("retry-delete-payload", 20);
    assert!(spool.wait_idle(Duration::from_secs(30)));

    plan.remove_failures.store(2, std::sync::atomic::Ordering::SeqCst);
    drop(store);
    let msg = entered.recv_timeout(Duration::from_secs(30)).expect("重試仍失敗時應記錄 WARNING");
    assert!(msg.contains("刪不掉"), "{msg}");
    assert!(!spool.wait_idle(Duration::ZERO), "重試刪檔尚未結束，不得回報閒置");
    release.send(()).unwrap();
    assert!(spool.wait_idle(Duration::from_secs(30)));
    drop(release);
    spool.shutdown();
}

#[test]
fn spool_capture_flush_pop_coalesce_corruption_fallback_and_retry_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("spool-cap");
    let plan = FaultPlan::new();
    let fs = FaultSpoolFs::new(spool_fs::native(), plan.clone());
    let (warns, warn) = warn_sink();
    let opts = SpoolOptions {
        segment_bytes: 64,
        output_min_bytes: 8,
        writer_idle: Duration::from_secs(60),
    };
    let spool = Spool::open_with(&*fs, &dir, warn.clone(), opts).unwrap();

    // ChunkStore::set_spool（空與非空）、is_empty、Debug。
    let mut store = ChunkStore::new("cmd-1", None);
    assert!(store.is_empty());
    assert!(store.set_spool(spool.clone()));
    store.push("alpha-0123456789-", 17);
    assert!(!store.set_spool(spool.clone()), "已有內容後 set_spool 應拒絕");
    assert!(!store.is_empty());
    assert!(format!("{store:?}").contains("ChunkStore"));

    // 寫超過一個 segment（64 bytes）以觸發換段、合併讀與 pop_front 刪檔。
    for i in 0..8 {
        store.push(&format!("chunk-{i:02}-payload-0123456789\n"), 27);
    }
    assert!(spool.wait_idle(Duration::from_secs(30)));
    let res = store.residency();
    assert_eq!(res.mem, 0);
    assert_eq!(res.disk, 9);
    assert!(res.files.len() >= 2, "應切出多個段檔：{:?}", res.files);

    let all = store.read(0, 9).unwrap();
    assert_eq!(all.len(), 9);
    assert_eq!(all[0], "alpha-0123456789-");
    assert_eq!(all[8], "chunk-07-payload-0123456789\n");

    // 毀損某個段檔的 UTF-8 → ChunkStore::read 回 SpoolReadError::corrupt 且 Display 含說明。
    let first_file = res.files[0].clone();
    std::fs::write(dir.join(&first_file), vec![0xffu8; 256]).unwrap();
    let err: SpoolReadError = store.read(0, 1).unwrap_err();
    assert!(err.to_string().contains("不是合法的 UTF-8"));

    // 讓刪除持續失敗，使 delete 第一次放進 retry_deletes、第二次重試仍失敗並記 WARNING。
    plan.remove_failures.store(100, std::sync::atomic::Ordering::SeqCst);
    // 把所有 chunk pop_front，釋放早期段的 Arc<SpoolFile> 並檢查回傳字元數。
    let popped0 = store.pop_front().unwrap();
    assert_eq!(popped0, 17);
    for _ in 0..8 {
        assert_eq!(store.pop_front(), Some(27));
    }
    assert_eq!(store.pop_front(), None);
    drop(store);
    assert!(spool.wait_idle(Duration::from_secs(30)));
    plan.remove_failures.store(0, std::sync::atomic::Ordering::SeqCst);
    assert!(
        warns.lock().unwrap().iter().any(|w| w.contains("刪不掉")),
        "兩次刪檔皆失敗應記錄 WARNING：{:?}",
        *warns.lock().unwrap()
    );

    // 使用 writer_idle=0 的獨立 spool 驗證閒置收回與收工前 heap trim（事件等待，無固定 sleep／實時閒置依賴）。
    let idle_dir = tmp.path().join("spool-idle");
    let idle_spool = Spool::open_with(
        &*fs,
        &idle_dir,
        warn.clone(),
        SpoolOptions {
            segment_bytes: 64,
            output_min_bytes: 8,
            writer_idle: Duration::ZERO,
        },
    )
    .unwrap();
    let idle_store = ChunkStore::new("cmd-idle", Some(idle_spool.clone()));
    idle_store.push("idle-trim-payload", 17);
    assert!(
        idle_spool.wait_writer_stopped(Duration::from_secs(30)),
        "閒置逾時後寫入執行緒應收回"
    );
    assert!(!idle_spool.writer_running(), "閒置逾時後寫入執行緒應收回");
    assert_eq!(idle_spool.heap_trims(), 1);
    assert_eq!(idle_store.residency().disk, 1);
    assert_eq!(idle_store.read(0, 1).unwrap(), vec!["idle-trim-payload"]);
    idle_spool.shutdown();

    // 寫入失敗（ENOSPC）：capture 退回記憶體且每份只記一次 WARNING。
    *plan.create_error.lock().unwrap() = Some(FaultPlan::enospc());
    let fail_store = ChunkStore::new("cmd-fail", Some(spool.clone()));
    fail_store.push("mem-only-1", 10);
    assert!(spool.wait_idle(Duration::from_secs(30)));
    fail_store.push("mem-only-2", 10);
    assert!(spool.wait_idle(Duration::from_secs(30)));
    let r = fail_store.residency();
    assert!(r.fallback && r.mem == 2 && r.disk == 0);
    assert_eq!(fail_store.read(0, 2).unwrap(), vec!["mem-only-1", "mem-only-2"]);
    let cap_warns = warns
        .lock()
        .unwrap()
        .iter()
        .filter(|w| w.contains("cmd-fail"))
        .count();
    assert_eq!(cap_warns, 1, "同一份 capture 失敗只應記一次 WARNING");

    // OutputBlob 失敗與復原、UTF-8 損毀偵測、Debug/len/is_empty。
    let fail_blob = OutputBlob::new(&spool, "output-stays-in-mem");
    assert_eq!(fail_blob.len(), "output-stays-in-mem".len());
    assert!(!fail_blob.is_empty());
    assert!(format!("{fail_blob:?}").contains("OutputBlob"));
    assert!(spool.wait_idle(Duration::from_secs(30)));
    assert!(fail_blob.file_name().is_none());
    assert_eq!(fail_blob.read().unwrap(), "output-stays-in-mem");
    assert!(warns.lock().unwrap().iter().any(|w| w.contains("命令輸出寫不進落地檔")));

    *plan.create_error.lock().unwrap() = None;
    let ok_blob = OutputBlob::new(&spool, "output-hits-disk");
    assert!(spool.wait_idle(Duration::from_secs(30)));
    let fname = ok_blob.file_name().expect("恢復後輸出應落地");
    assert_eq!(ok_blob.read().unwrap(), "output-hits-disk");
    std::fs::write(dir.join(&fname), vec![0xfeu8; 64]).unwrap();
    assert!(ok_blob.read().unwrap_err().to_string().contains("不是合法的 UTF-8"));

    spool.shutdown();
}

#[test]
fn spool_batch_requeue_heap_trim_and_output_queue_pruning_and_sweep_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("spool-big");
    let plan = FaultPlan::new();
    let fs = FaultSpoolFs::new(spool_fs::native(), plan.clone());
    let (warns, warn) = warn_sink();
    let spool = Spool::open(&*fs, &dir, warn).unwrap();

    // 1) 超過 FLUSH_BATCH_BYTES（1 MiB）與 HEAP_TRIM_AFTER_BYTES：觸發分段重排與佇列清空後的 heap trim。
    let big_store = ChunkStore::new("cmd-big", Some(spool.clone()));
    let chunk = "x".repeat(256 * 1024);
    for _ in 0..5 {
        big_store.push(&chunk, chunk.len());
    }
    assert!(spool.wait_idle(Duration::from_secs(30)));
    assert_eq!(big_store.residency().disk, 5);
    assert!(
        spool.heap_trims() >= 1 && (5 * chunk.len() as u64) >= HEAP_TRIM_AFTER_BYTES,
        "搬出超過 1 MiB 應觸發 heap trim"
    );
    drop(big_store);
    assert!(spool.wait_idle(Duration::from_secs(30)));

    // 2) 佇列中已淘汰 OutputBlob 超過 MAX_QUEUED_OUTPUTS 時自動剪枝。
    let entered_before = plan.appends_entered.load(std::sync::atomic::Ordering::SeqCst);
    let creates_before = plan.creates.load(std::sync::atomic::Ordering::SeqCst);
    plan.close_gate();
    let blocker = OutputBlob::new(&spool, "blocker-payload");
    // 以 Condvar 事件等待寫入執行緒進入 blocker 的 append 並卡在閘門（不輪詢 sleep）。
    assert!(
        plan.wait_appends_entered(entered_before + 1, Duration::from_secs(30)),
        "寫入執行緒應進入 blocker 的 append 並卡在閘門"
    );
    let live_before = OutputBlob::new(&spool, "live-before-prune");
    for _ in 0..(MAX_QUEUED_OUTPUTS - 1) {
        let ephemeral = OutputBlob::new(&spool, "ephemeral");
        drop(ephemeral);
    }
    // 觸發剪枝前：1 筆存活與 MAX_QUEUED_OUTPUTS - 1 筆已淘汰皆仍在佇列中。
    assert_eq!(
        spool.queue_output_counts(),
        (MAX_QUEUED_OUTPUTS, 1, MAX_QUEUED_OUTPUTS - 1),
        "觸發剪枝前已淘汰輸出應累積於佇列"
    );
    // 再排一筆存活輸出突破上限，應立即清掉全部已淘汰項目並保留兩筆存活輸出。
    let live_after = OutputBlob::new(&spool, "live-after-prune");
    assert_eq!(
        spool.queue_output_counts(),
        (2, 2, 0),
        "超過 MAX_QUEUED_OUTPUTS 後已淘汰項目應被剪除、存活項目應保留"
    );
    plan.open_gate();
    assert!(spool.wait_idle(Duration::from_secs(30)));
    assert_eq!(blocker.read().unwrap(), "blocker-payload");
    assert_eq!(live_before.read().unwrap(), "live-before-prune");
    assert_eq!(live_after.read().unwrap(), "live-after-prune");
    assert!(blocker.file_name().is_some());
    assert!(live_before.file_name().is_some());
    assert!(live_after.file_name().is_some());
    assert_eq!(
        plan.creates.load(std::sync::atomic::Ordering::SeqCst) - creates_before,
        3,
        "剪枝後僅應落地 blocker 與兩筆存活輸出"
    );

    // 3) 測試 sweep 無法列出目錄與刪除失敗的告警路徑。
    struct SweepFailFs {
        inner: Arc<dyn SpoolFs>,
        fail_list: bool,
    }
    struct SweepFailDir {
        inner: Box<dyn SpoolDir>,
        fail_list: bool,
    }
    impl SpoolDir for SweepFailDir {
        fn path(&self) -> &Path { self.inner.path() }
        fn create(&self, n: &str) -> PalResult<Box<dyn SpoolWrite>> { self.inner.create(n) }
        fn read_at(&self, n: &str, o: u64, l: usize) -> PalResult<Vec<u8>> { self.inner.read_at(n, o, l) }
        fn remove(&self, _n: &str) -> PalResult<()> {
            Err(PalError::plain(PalErrorKind::PermissionDenied, "sweep remove denied"))
        }
        fn list_owned_files(&self) -> PalResult<Vec<String>> {
            if self.fail_list {
                return Err(PalError::plain(PalErrorKind::Io, "sweep list denied"));
            }
            self.inner.list_owned_files()
        }
        fn release(&self) { self.inner.release() }
    }
    impl SpoolFs for SweepFailFs {
        fn open_dir(&self, d: &Path) -> Result<Box<dyn SpoolDir>, SpoolOpenError> {
            Ok(Box::new(SweepFailDir {
                inner: self.inner.open_dir(d)?,
                fail_list: self.fail_list,
            }))
        }
    }

    spool.shutdown();

    let dir_list_fail = tmp.path().join("sweep-list-fail");
    let (w1, wf1) = warn_sink();
    let s1 = Spool::open(
        &SweepFailFs { inner: spool_fs::native(), fail_list: true },
        &dir_list_fail,
        wf1,
    )
    .unwrap();
    assert!(w1.lock().unwrap().iter().any(|m| m.contains("無法列出落地檔目錄")));
    s1.shutdown();

    let dir_rm_fail = tmp.path().join("sweep-rm-fail");
    std::fs::create_dir_all(&dir_rm_fail).unwrap();
    std::fs::write(dir_rm_fail.join("swsp-abcd-c1.spool"), b"leftover").unwrap();
    std::fs::write(dir_rm_fail.join("keep-other.txt"), b"ignore").unwrap();
    let (w2, wf2) = warn_sink();
    let s2 = Spool::open(
        &SweepFailFs { inner: spool_fs::native(), fail_list: false },
        &dir_rm_fail,
        wf2,
    )
    .unwrap();
    assert!(w2.lock().unwrap().iter().any(|m| m.contains("個落地檔刪不掉")));
    s2.shutdown();
    assert!(warns.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn posix_spool_dir_enforces_symlink_type_mode_and_lock_security_checks() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

    let tmp = tempfile::tempdir().unwrap();
    let fs = spool_fs::native();

    // 1) 目錄路徑含 NUL → DirBuilder 拒絕（Io）。
    let nul_path = Path::new(OsStr::from_bytes(b"/tmp/bad\0spool"));
    assert!(matches!(fs.open_dir(nul_path), Err(SpoolOpenError::Io(_))));

    // 2) 目錄是符號連結 → Rejected（ELOOP）。
    let real_target = tmp.path().join("real-target");
    std::fs::create_dir(&real_target).unwrap();
    let link_dir = tmp.path().join("link-spool");
    symlink(&real_target, &link_dir).unwrap();
    assert!(matches!(fs.open_dir(&link_dir), Err(SpoolOpenError::Rejected(_))));

    // 3) 目錄位置是一般檔案 → Rejected（ENOTDIR）。
    let reg_file = tmp.path().join("file-not-dir");
    std::fs::write(&reg_file, b"x").unwrap();
    assert!(matches!(fs.open_dir(&reg_file), Err(SpoolOpenError::Rejected(_))));

    // 4) lock 是符號連結 → Rejected（ELOOP）。
    let d_sym_lock = tmp.path().join("sym-lock");
    std::fs::create_dir(&d_sym_lock).unwrap();
    let target_file = tmp.path().join("outside");
    std::fs::write(&target_file, b"x").unwrap();
    symlink(&target_file, d_sym_lock.join("lock")).unwrap();
    assert!(matches!(fs.open_dir(&d_sym_lock), Err(SpoolOpenError::Rejected(_))));

    // 5) lock 是子目錄 → Rejected（EISDIR → Io 或非一般檔 Rejected）。
    let d_dir_lock = tmp.path().join("dir-lock");
    std::fs::create_dir_all(d_dir_lock.join("lock")).unwrap();
    assert!(fs.open_dir(&d_dir_lock).is_err());

    // 6) 既有 0755 目錄被收緊為 0700；操作邊界驗證。
    let d = tmp.path().join("valid-spool");
    std::fs::create_dir(&d).unwrap();
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
    let sdir = fs.open_dir(&d).unwrap();
    assert_eq!(sdir.path(), d.as_path());
    assert_eq!(std::fs::metadata(&d).unwrap().mode() & 0o7777, 0o700);

    // 寫檔、短讀錯誤、子目錄拒讀與拒刪、不存在的 remove 冪等成功、list_owned_files 忽略非 UTF-8／子目錄／符號連結。
    let mut w = sdir.create("swsp-1-c1.spool").unwrap();
    w.append(b"abc").unwrap();
    drop(w);
    assert_eq!(sdir.read_at("swsp-1-c1.spool", 0, 3).unwrap(), b"abc");
    let short_err = sdir.read_at("swsp-1-c1.spool", 0, 10).unwrap_err();
    assert_eq!(short_err.kind, PalErrorKind::Eof);

    // 重複 create 同一名稱 → Err（O_EXCL）。
    assert!(sdir.create("swsp-1-c1.spool").is_err());

    // 不存在的檔案 remove 回 Ok(())。
    sdir.remove("nonexistent.spool").unwrap();

    // 子目錄與符號連結：open_existing／remove 皆拒絕，list_owned_files 皆略過。
    std::fs::create_dir(d.join("subdir")).unwrap();
    symlink(d.join("swsp-1-c1.spool"), d.join("sym.spool")).unwrap();
    let non_utf8 = d.join(OsStr::from_bytes(b"bad-\xff.spool"));
    std::fs::write(&non_utf8, b"raw").unwrap();

    assert_eq!(sdir.read_at("subdir", 0, 1).unwrap_err().kind, PalErrorKind::PermissionDenied);
    assert_eq!(sdir.remove("subdir").unwrap_err().kind, PalErrorKind::PermissionDenied);
    assert_eq!(sdir.remove("sym.spool").unwrap_err().kind, PalErrorKind::PermissionDenied);

    let listed = sdir.list_owned_files().unwrap();
    assert_eq!(listed, vec!["swsp-1-c1.spool"]);

    // 交出鎖後 create／remove／list_owned_files 全部拒絕。
    sdir.release();
    assert_eq!(sdir.create("after.spool").err().unwrap().kind, PalErrorKind::PermissionDenied);
    assert_eq!(sdir.remove("swsp-1-c1.spool").unwrap_err().kind, PalErrorKind::PermissionDenied);
    assert_eq!(sdir.list_owned_files().unwrap_err().kind, PalErrorKind::PermissionDenied);
}

/// D6／G3、G4：讀回大量內容之後歸還空頁：writer 還在就由它整理，不在就由呼叫端整理；都不另建執行緒，停止後不做事。
#[test]
fn releasing_read_back_memory_never_starts_a_writer() {
    let tmp = tempfile::tempdir().unwrap();
    let spool = Spool::open(&*sw_pal::spool_fs::native(), &tmp.path().join("spool"), Arc::new(|_| {})).unwrap();
    spool.release_heap();
    assert_eq!((spool.heap_trims(), spool.writer_spawn_count()), (1, 0), "沒有 writer：呼叫端直接整理");

    let store = ChunkStore::new("read-back", Some(spool.clone()));
    store.push("保留的內容", 5);
    assert!(spool.wait_idle(Duration::from_secs(30)));
    assert!(spool.writer_running(), "閒置收回時間（10 秒）未到");
    assert_eq!(spool.heap_trims(), 1, "少量內容不會自行整理");
    spool.release_heap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while spool.heap_trims() < 2 {
        assert!(std::time::Instant::now() < deadline, "等不到 writer 整理");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(spool.writer_spawn_count(), 1, "沿用同一個 writer");
    assert_eq!(store.read(0, 1).unwrap(), vec!["保留的內容"]);

    spool.shutdown();
    spool.release_heap();
    assert_eq!((spool.heap_trims(), spool.writer_spawn_count()), (2, 1), "停止後不整理");
}
