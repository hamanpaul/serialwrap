//! issue 444（BC-49，規則 W1／W2／W4／W5）：以原生檔案系統驗證 `WalWriter` 建立、輪替、外部刪檔重建的 WAL 與
//! mirror 檔只有擁有者可讀，既有檔收緊，非一般檔案被拒絕（POSIX；Windows 的 DACL 見 sw-pal 的原生測試）。

#![cfg(feature = "test-fakes")]

#[cfg(all(test, unix))]
mod posix_wal_private {
    use std::fs;
    use std::process::Command;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use sw_core::wal::{WalAppendReq, WalConfig, WalWriter};
    use sw_pal::fakes::clock::FakeClock;

    const MONO_1: u64 = 5_798_622_898_976;
    const WALL_1: i64 = 1_792_033_577_663_778;

    fn writer(dir: &Path, rotate: u64) -> (WalWriter, Arc<FakeClock>, Arc<Mutex<Vec<String>>>) {
        let clock = FakeClock::at(MONO_1, WALL_1);
        let w = WalWriter::open(
            WalConfig {
                dir: dir.to_path_buf(),
                rotate_bytes: rotate,
            },
            sw_pal::native().wal_fs,
            clock.clone(),
        );
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = warnings.clone();
        w.set_warn_sink(Arc::new(move |line| sink.lock().unwrap().push(line.to_string())));
        (w, clock, warnings)
    }

    fn req(payload: &[u8]) -> WalAppendReq<'_> {
        WalAppendReq {
            com: "COM0",
            dir: "RX",
            source: "uart",
            payload,
            cmd_id: None,
            loss_flag: false,
            meta: None,
        }
    }

    /// 以 `stat` 取權限位元（8 進位）與 inode，避免在 sw-core 直接引用平台模組（cfg 邊界）。
    fn stat(path: &Path, format: &str) -> String {
        let out = Command::new("stat").arg("-c").arg(format).arg(path).output().expect("執行 stat");
        assert!(out.status.success(), "stat 失敗：{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn mode(path: &Path) -> u32 {
        u32::from_str_radix(&stat(path, "%a"), 8).unwrap()
    }

    fn ino(path: &Path) -> u64 {
        stat(path, "%i").parse().unwrap()
    }

    fn run(program: &str, args: &[&std::ffi::OsStr]) {
        let status = Command::new(program).args(args).status().expect(program);
        assert!(status.success(), "{program} 失敗");
    }

    fn symlink(target: &Path, link: &Path) {
        run("ln", &["-s".as_ref(), target.as_os_str(), link.as_os_str()]);
    }

    fn chmod(path: &Path, mode: &str) {
        run("chmod", &[mode.as_ref(), path.as_os_str()]);
    }

    fn wal(dir: &Path) -> PathBuf {
        dir.join("raw.wal.ndjson")
    }

    fn mirror(dir: &Path) -> PathBuf {
        dir.join("raw.mirror.log")
    }

    /// W1：新建的 WAL、mirror 是 0600；輪替後新檔與歸檔檔、外部刪檔重建的新檔也是 0600。
    #[test]
    fn created_rotated_and_recreated_files_are_0600() {
        let dir = tempfile::tempdir().unwrap();
        let (w, clock, _) = writer(dir.path(), 200);
        assert!(w.append(req(b"x")).ok);
        assert_eq!(mode(&wal(dir.path())), 0o600);
        assert_eq!(mode(&mirror(dir.path())), 0o600);

        // 第二筆觸發輪替（WAL 已超過 200 bytes）。
        assert!(w.append(req(b"y")).ok);
        let archived: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("raw.wal.ndjson."))
            .collect();
        assert_eq!(archived.len(), 1, "應有一個輪替歸檔");
        assert_eq!(mode(&archived[0]), 0o600);
        assert_eq!(mode(&wal(dir.path())), 0o600, "輪替後的新檔");

        // 外部刪檔 → 重建。
        fs::remove_file(wal(dir.path())).unwrap();
        clock.advance(std::time::Duration::from_millis(60));
        assert!(w.append(req(b"z")).ok);
        assert!(wal(dir.path()).exists());
        assert_eq!(mode(&wal(dir.path())), 0o600, "外部刪檔重建的新檔");
    }

    /// W2：既有 0644 的 WAL／mirror 在第一次寫入時收緊，內容與 inode 不變，WAL 繼續記錄。
    #[test]
    fn existing_files_are_tightened_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let wal_path = wal(dir.path());
        let mirror_path = mirror(dir.path());
        fs::write(&mirror_path, b"mirror-old\n").unwrap();
        fs::write(
            &wal_path,
            b"{\"seq\":1,\"dir\":\"RX\",\"com\":\"COM0\",\"source\":\"uart\",\"payload_b64\":\"eA==\",\"len\":1,\"crc32\":\"00000000\"}\n",
        )
        .unwrap();
        for p in [&wal_path, &mirror_path] {
            chmod(p, "644");
        }
        let wal_ino = ino(&wal_path);
        let mirror_ino = ino(&mirror_path);
        let wal_before = fs::read(&wal_path).unwrap();

        let (w, _, warnings) = writer(dir.path(), 64 * 1024 * 1024);
        assert!(w.append(req(b"y")).ok);
        assert_eq!(mode(&wal_path), 0o600);
        assert_eq!(mode(&mirror_path), 0o600);
        assert_eq!(ino(&wal_path), wal_ino);
        assert_eq!(ino(&mirror_path), mirror_ino);
        assert!(fs::read(&wal_path).unwrap().starts_with(&wal_before), "既有內容不變");
        assert!(fs::read(&mirror_path).unwrap().starts_with(b"mirror-old\n"));
        assert!(warnings.lock().unwrap().is_empty(), "收緊成功不應告警");
    }

    fn rejected(dir: &Path, name: &str, why: &str) {
        let (w, _, warnings) = writer(dir, 64 * 1024 * 1024);
        let appended = w.append(req(b"x"));
        assert!(!appended.ok && appended.loss_flag, "{name}：寫入必須走既有的開檔失敗處理");
        let health = w.health();
        assert!(!health.healthy, "{name}");
        assert!(health.write_failures >= 1, "{name}");
        let all = warnings.lock().unwrap().join("\n");
        assert!(all.contains(why), "{name}：{all}");
        assert!(all.contains(&dir.join(name).display().to_string()), "{name}：{all}");
        assert_eq!(health.wal_path, dir.join(name).to_string_lossy(), "{name}：health 帶出路徑");
    }

    /// W4：WAL 檔本身是符號連結 → 拒絕（不寫入被指向的檔案），錯誤寫明路徑與原因。
    #[test]
    fn wal_symlink_is_rejected_without_touching_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere.txt");
        fs::write(&target, b"keep").unwrap();
        symlink(&target, &wal(dir.path()));
        rejected(dir.path(), "raw.wal.ndjson", "符號連結");
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }

    /// W4：mirror 是符號連結 → 拒絕。WAL 本身照常記錄。
    #[test]
    fn mirror_symlink_is_rejected_and_wal_continues() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere.txt");
        fs::write(&target, b"keep").unwrap();
        symlink(&target, &mirror(dir.path()));
        let (w, _, warnings) = writer(dir.path(), 64 * 1024 * 1024);
        let appended = w.append(req(b"x"));
        assert!(appended.seq == 1);
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        let all = warnings.lock().unwrap().join("\n");
        assert!(all.contains("raw.mirror.log") && all.contains("符號連結"), "{all}");
        assert!(
            fs::read_to_string(wal(dir.path())).unwrap().contains("\"seq\":1"),
            "WAL 仍須記錄"
        );
    }

    /// W4：WAL 檔本身是目錄 → 拒絕。
    #[test]
    fn wal_directory_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(wal(dir.path())).unwrap();
        // 目錄在啟動掃描就以 EISDIR 失敗；錯誤為 Python 風格 `[Errno 21] Is a directory: '<path>'`，寫明路徑與原因。
        rejected(dir.path(), "raw.wal.ndjson", "Is a directory");
    }

    /// W4：WAL 檔本身是 FIFO → 拒絕，daemon 啟動掃描與寫入都不阻塞。
    #[test]
    fn wal_fifo_is_rejected_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = wal(dir.path());
        run("mkfifo", &[fifo.as_os_str()]);
        let (tx, rx) = std::sync::mpsc::channel();
        let path = dir.path().to_path_buf();
        std::thread::spawn(move || {
            rejected(&path, "raw.wal.ndjson", "FIFO");
            tx.send(()).ok();
        });
        rx.recv_timeout(std::time::Duration::from_secs(20))
            .expect("WAL 為 FIFO 時 writer 啟動與寫入不得阻塞");
    }

    /// W4：WAL 目錄是符號連結 → 照常可用，檔案 0600。
    #[test]
    fn symlinked_wal_directory_still_works() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = root.path().join("link");
        symlink(&real, &link);
        let (w, _, warnings) = writer(&link, 64 * 1024 * 1024);
        assert!(w.append(req(b"x")).ok);
        assert!(warnings.lock().unwrap().is_empty());
        assert_eq!(mode(&wal(&real)), 0o600);
        assert_eq!(mode(&mirror(&real)), 0o600);
    }
    /// W4：WAL 檔本身是符號連結（指向另一份有效 WAL）→ 啟動掃描不採用其 seq，寫入端與讀取端都拒絕。
    #[test]
    fn wal_symlink_to_valid_wal_is_not_adopted() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other.wal");
        let other_body: &[u8] = b"{\"seq\":41,\"dir\":\"RX\",\"com\":\"COM0\",\"source\":\"uart\",\"payload_b64\":\"eA==\",\"len\":1,\"crc32\":\"00000000\"}\n";
        fs::write(&other, other_body).unwrap();
        symlink(&other, &wal(dir.path()));
        let (w, _, warnings) = writer(dir.path(), 64 * 1024 * 1024);
        assert_eq!(w.current_seq(), 0, "不得採用連結指向的另一份 WAL 的 seq");
        assert!(!w.append(req(b"x")).ok, "寫入必須拒絕");
        assert!(w.tail_raw_with_meta(None, None, 10).is_err(), "讀取（wal export 入口）必須拒絕");
        let all = warnings.lock().unwrap().join("\n");
        assert!(all.contains("符號連結"), "{all}");
        assert_eq!(fs::read(&other).unwrap(), other_body, "被指向的檔案不得被寫入");
    }

    /// W2：升級後尚未追加就 `wal reset`：非空且 0644 的現行 WAL／mirror 在歸檔前先收緊，歸檔檔為 0600；
    /// 不建立缺席的檔案，歸檔命名與內容不變。
    #[test]
    fn reset_before_first_append_tightens_archives() {
        let dir = tempfile::tempdir().unwrap();
        let wal_path = wal(dir.path());
        let mirror_path = mirror(dir.path());
        let wal_body: &[u8] = b"{\"seq\":1,\"dir\":\"RX\",\"com\":\"COM0\",\"source\":\"uart\",\"payload_b64\":\"eA==\",\"len\":1,\"crc32\":\"00000000\"}\n";
        fs::write(&wal_path, wal_body).unwrap();
        fs::write(&mirror_path, b"mirror-old\n").unwrap();
        for p in [&wal_path, &mirror_path] {
            chmod(p, "644");
        }
        let (w, _, warnings) = writer(dir.path(), 64 * 1024 * 1024);
        let reset = w.reset().expect("reset 成功");
        let mut archives: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy().into_owned();
                n.starts_with("raw.wal.ndjson.") || n.starts_with("raw.mirror.log.")
            })
            .collect();
        archives.sort();
        assert_eq!(archives.len(), 2, "WAL 與 mirror 都應歸檔：{archives:?}");
        for archived in &archives {
            assert_eq!(mode(archived), 0o600, "{archived:?} 不得保留可被其他帳號讀取的權限");
        }
        assert!(
            archives.iter().any(|p| p.to_string_lossy().ends_with(&reset.rotated_suffix)),
            "歸檔命名不變"
        );
        let wal_archive = archives
            .iter()
            .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("raw.wal.ndjson."))
            .unwrap();
        assert_eq!(fs::read(wal_archive).unwrap(), wal_body, "歸檔內容不變");
        assert!(!wal_path.exists() && !mirror_path.exists(), "reset 不建立缺席的現行檔");
        assert!(warnings.lock().unwrap().is_empty(), "收緊成功不應告警");
    }
}
