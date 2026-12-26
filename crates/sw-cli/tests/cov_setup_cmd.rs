//! 0.5.3 覆蓋補測（sw-cli 二）：`setup_cmd` 的資產物化故障、profile 遷移原子回復、
//! WSL systemd、Windows 埠選用、com0com 選用元件、reconcile 與 `run_setup` 分支。
//!
//! 所有檔案系統、服務控制、RPC 與登錄操作皆在隔離暫存目錄與測試替身中完成，不碰主機服務與真實家目錄。

mod support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use support::*;
use sw_cli::setup_cmd::{
    detect_legacy_install, ensure_wsl_systemd, materialize_assets, reconcile, reconcile_stops_old,
    run_optional_step, select_windows_setup_endpoint, setup_daemon_presence_after_ping, user_dirs,
    verify_daemon_code_after_restart, DaemonIdentity, OldStop,
    OptionalStep, ReconcileRequest, SetupDaemonPresence,
    WindowsSetupEndpointError,
};
use sw_pal::fs_ops::{FileLockGuard, FsOps, LinkKind};
use sw_pal::service_ctl::ServiceResult;
use sw_pal::traits::{FsRead, PalError, PalErrorKind, PalResult, SupervisionMode};
use sw_proto::pyjson::PyValue;

/// 可針對特定方法注入精準故障的測試 `FsOps` 包裝（僅測試用，不改 `sw-pal`）。
struct SetupFaultFs {
    inner: Arc<dyn FsOps>,
    fail_list_dir_suffix: Option<String>,
    empty_list_dir_exact: Option<String>,
    fail_set_mode_suffix: Option<String>,
    fail_remove_tree_suffix: Option<String>,
    symlink_dir_result: Option<Result<LinkKind, PalErrorKind>>,
    fail_read_on_nth: Mutex<Option<(String, usize, usize)>>,
    corrupt_on_atomic_replace: Mutex<Option<(String, bool)>>,
    read_link_override: Option<(String, Option<PathBuf>)>,
}

impl SetupFaultFs {
    fn new(inner: Arc<dyn FsOps>) -> Self {
        Self {
            inner,
            fail_list_dir_suffix: None,
            empty_list_dir_exact: None,
            fail_set_mode_suffix: None,
            fail_remove_tree_suffix: None,
            symlink_dir_result: None,
            fail_read_on_nth: Mutex::new(None),
            corrupt_on_atomic_replace: Mutex::new(None),
            read_link_override: None,
        }
    }

    fn norm(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }
}

impl FsRead for SetupFaultFs {
    fn read(&self, path: &Path) -> PalResult<Vec<u8>> {
        let p = Self::norm(path);
        {
            let mut guard = self.fail_read_on_nth.lock().unwrap();
            if let Some((suffix, target_n, seen)) = guard.as_mut() {
                if p.ends_with(suffix.as_str()) {
                    *seen += 1;
                    if *seen == *target_n {
                        return Err(PalError::plain(PalErrorKind::Io, "injected nth read fault"));
                    }
                }
            }
        }
        self.inner.read(path)
    }
    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
    fn is_dir(&self, path: &Path) -> bool {
        self.inner.is_dir(path)
    }
    fn is_file(&self, path: &Path) -> bool {
        self.inner.is_file(path)
    }
    fn list_dir(&self, path: &Path) -> PalResult<Vec<String>> {
        let p = Self::norm(path);
        if self.empty_list_dir_exact.as_deref() == Some(p.as_str()) {
            return Ok(Vec::new());
        }
        if let Some(suffix) = &self.fail_list_dir_suffix {
            if p.ends_with(suffix.as_str()) {
                return Err(PalError::plain(PalErrorKind::Io, "injected list_dir fault"));
            }
        }
        self.inner.list_dir(path)
    }
}

impl FsOps for SetupFaultFs {
    fn atomic_write(&self, path: &Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        self.inner.atomic_write(path, data, mode)
    }
    fn atomic_replace_preserving_metadata(&self, path: &Path, data: &[u8]) -> PalResult<()> {
        let p = Self::norm(path);
        let mut guard = self.corrupt_on_atomic_replace.lock().unwrap();
        if let Some((suffix, fail_restore_too)) = guard.clone() {
            if p.ends_with(suffix.as_str()) {
                // 模擬部分寫入失敗：先寫入殘缺內容，再回錯誤；若 fail_restore_too 為假，清除設定讓回復成功。
                self.inner.write_file(path, b"corrupted-partial-write")?;
                if !fail_restore_too {
                    *guard = None;
                }
                return Err(PalError::plain(PalErrorKind::Io, "injected atomic_replace fault"));
            }
        }
        drop(guard);
        self.inner.atomic_replace_preserving_metadata(path, data)
    }
    fn write_file(&self, path: &Path, data: &[u8]) -> PalResult<()> {
        self.inner.write_file(path, data)
    }
    fn mkdirs(&self, path: &Path) -> PalResult<()> {
        self.inner.mkdirs(path)
    }
    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.replace(from, to)
    }
    fn remove_file(&self, path: &Path) -> PalResult<()> {
        self.inner.remove_file(path)
    }
    fn remove_dir(&self, path: &Path) -> PalResult<()> {
        self.inner.remove_dir(path)
    }
    fn copy_preserving(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.copy_preserving(from, to)
    }
    fn copy_preserving_owner_group(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.copy_preserving_owner_group(from, to)
    }
    fn sync_file(&self, path: &Path) -> PalResult<()> {
        self.inner.sync_file(path)
    }
    fn copy_tree(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.copy_tree(from, to)
    }
    fn remove_tree(&self, path: &Path) -> PalResult<()> {
        if let Some(suffix) = &self.fail_remove_tree_suffix {
            if Self::norm(path).ends_with(suffix.as_str()) {
                return Err(PalError::plain(PalErrorKind::Io, "injected remove_tree fault"));
            }
        }
        self.inner.remove_tree(path)
    }
    fn read_link(&self, path: &Path) -> PalResult<Option<PathBuf>> {
        if let Some((suffix, target)) = &self.read_link_override {
            if Self::norm(path).ends_with(suffix.as_str()) {
                return Ok(target.clone());
            }
        }
        self.inner.read_link(path)
    }
    fn set_mode(&self, path: &Path, mode: u32) -> PalResult<()> {
        if let Some(suffix) = &self.fail_set_mode_suffix {
            if Self::norm(path).ends_with(suffix.as_str()) {
                return Err(PalError::plain(PalErrorKind::Io, "injected set_mode fault"));
            }
        }
        self.inner.set_mode(path, mode)
    }
    fn sync_dir(&self, path: &Path) -> PalResult<()> {
        self.inner.sync_dir(path)
    }
    fn symlink_file(&self, link: &Path, target: &Path) -> PalResult<()> {
        self.inner.symlink_file(link, target)
    }
    fn symlink_or_copy_dir(&self, link: &Path, target: &Path) -> PalResult<LinkKind> {
        if let Some(res) = self.symlink_dir_result {
            // 成功時仍建立可讀目錄；摘要種類由替身固定，不依賴宿主的連結權限。
            let kind = res.map_err(|kind| PalError::plain(kind, "injected symlink_or_copy_dir fault"))?;
            let actual = self.inner.symlink_or_copy_dir(link, target)?;
            let expected = if self.inner.read_link(link)?.is_some() {
                LinkKind::Symlink
            } else {
                LinkKind::Copied
            };
            assert_eq!(actual, expected, "PAL 回報須符合實際建立的目錄種類");
            return Ok(kind);
        }
        self.inner.symlink_or_copy_dir(link, target)
    }
    fn file_lock_exclusive(&self, path: &Path, blocking: bool) -> PalResult<FileLockGuard> {
        self.inner.file_lock_exclusive(path, blocking)
    }
}

/// 缺少 `timeout_recovery_keys` 的舊式 prpl profile（可觸發自動遷移）。
const OLD_PRPL_PROFILE: &str = "\
profiles:
  - name: prpl-old
    platform: prpl
    prompt: 'root@prplOS:.*# $'
";

// ---- 輔助純函式與工具路徑 -------------------------------------------------------------

#[test]
fn setup_daemon_presence_and_windows_endpoint_selection_edge_cases() {
    assert_eq!(
        setup_daemon_presence_after_ping(true, || panic!("ping 成功時不得探測鎖")),
        SetupDaemonPresence::RunningByHealthPing
    );
    assert_eq!(
        select_windows_setup_endpoint("tcp://192.0.2.10:48700", true, |_, _| true),
        Err(WindowsSetupEndpointError::InvalidLoopbackEndpoint)
    );
    let ipv6 = select_windows_setup_endpoint("tcp://[::1]:48700", true, |host, port| {
        assert_eq!(host, "::1");
        port == 48_701
    })
    .expect("IPv6 loopback 應能自動遞補");
    assert_eq!(ipv6.endpoint, "tcp://[::1]:48701");
    assert!(ipv6.auto_selected);

    assert_eq!(
        select_windows_setup_endpoint("tcp://127.0.0.1:48700", true, |_, _| false),
        Err(WindowsSetupEndpointError::NoAvailableDefaultPort)
    );
    // 非 Windows 實作不會開啟主機 socket。
    #[cfg(all(test, unix))]
    assert!(sw_cli::setup_cmd::windows_loopback_bind_probe("127.0.0.1", 48_700));
}

#[test]
fn detect_legacy_install_reports_old_state_path_when_present_in_fs() {
    let t = TestEnv::posix()
        .with_fs_read_override("/tmp/serialwrap/state.json", b"{}");
    let paul_tools = t.home().join(".paul_tools");
    t.write_file(&paul_tools.join("serialwrap"), b"old");
    let home = t.home();
    let legacy = t
        .with_cli_ctx(|ctx| detect_legacy_install(ctx, &home))
        .expect("應偵測到舊安裝");
    assert_eq!(
        legacy.get("state_json"),
        Some(&PyValue::Str("/tmp/serialwrap/state.json".into()))
    );
    assert_eq!(legacy.get("serialwrap"), Some(&PyValue::Bool(true)));
}

#[test]
fn ensure_wsl_systemd_reports_already_enabled_without_staging_or_sudo() {
    let t = TestEnv::posix().with_wsl(true).with_systemd(true);
    let home = t.home();
    let info = t.with_cli_ctx(|ctx| {
        ensure_wsl_systemd(ctx, &home, &SupervisionMode::SystemdUser, true)
    });
    assert!(info.wsl);
    assert!(info.already);
    assert!(!info.enabled_now);
    assert!(!info.needs_restart);
    assert!(info.pending.is_empty());
    assert!(t.calls().is_empty(), "已啟用 systemd 時不得執行 sudo");
}

// ---- materialize_assets 與 atomic_replace_profile / migrate_managed_profiles ---------

#[test]
fn materialize_assets_reports_mkdir_write_symlink_remove_and_chmod_failures() {
    // 1) 建立 profiles 目錄失敗
    let t1 = TestEnv::posix().with_fs_fault_mkdirs_suffix("/profiles");
    let err1 = t1
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t1.home());
            materialize_assets(ctx, &dirs, false)
        })
        .err()
        .expect("profiles mkdir 失敗應回 Err");
    assert!(format!("{err1:?}").contains("建立 profiles 目錄"), "{err1:?}");

    // 2) force=true 讀取既有內建資產 default.yaml 失敗
    let t2 = TestEnv::posix().with_fs_fault_read_suffix("default.yaml");
    t2.write_file(
        &t2.config_dir().join("profiles/default.yaml"),
        OLD_PRPL_PROFILE.as_bytes(),
    );
    let err2 = t2
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t2.home());
            materialize_assets(ctx, &dirs, true)
        })
        .err()
        .expect("讀既有 profile 失敗應回 Err");
    assert!(format!("{err2:?}").contains("讀取既有 profile"), "{err2:?}");

    // 3) force=true 既有內建資產 default.yaml 語法錯誤（migrate_bytes 回 Err）
    let t3 = TestEnv::posix();
    t3.write_file(
        &t3.config_dir().join("profiles/default.yaml"),
        b"profiles: [broken\n",
    );
    let err3 = t3
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t3.home());
            materialize_assets(ctx, &dirs, true)
        })
        .err()
        .expect("損壞 YAML 應回 Err");
    assert!(format!("{err3:?}").contains("檢查既有 profile"), "{err3:?}");

    // 4) write_asset 的 mkdirs 與 write_file 失敗（寫入 skill 資產失敗）
    let t4 = TestEnv::posix().with_fs_fault_mkdirs_suffix("/skill");
    let err4 = t4
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t4.home());
            materialize_assets(ctx, &dirs, false)
        })
        .err()
        .expect("skill mkdir 失敗應回 Err");
    assert!(format!("{err4:?}").contains("建立 skill 目錄"), "{err4:?}");

    let t5 = TestEnv::posix().with_fs_fault_write_suffix("SKILL.md");
    let err5 = t5
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t5.home());
            materialize_assets(ctx, &dirs, false)
        })
        .err()
        .expect("寫入 SKILL.md 失敗應回 Err");
    assert!(format!("{err5:?}").contains("寫入檔案"), "{err5:?}");

    // 5) agents_skill_link 父目錄 mkdir 失敗
    let t6 = TestEnv::posix().with_fs_fault_mkdirs_suffix(".agents/skills");
    let err6 = t6
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t6.home());
            materialize_assets(ctx, &dirs, false)
        })
        .err()
        .expect("skill link 父目錄 mkdir 失敗應回 Err");
    assert!(format!("{err6:?}").contains("建立 skill link 目錄"), "{err6:?}");

    // 6) symlink_or_copy_dir 失敗與 Copied 分支
    let t7 = TestEnv::posix().with_fs_wrapper(|inner| {
        let mut f = SetupFaultFs::new(inner);
        f.symlink_dir_result = Some(Err(PalErrorKind::Io));
        Arc::new(f)
    });
    let err7 = t7
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t7.home());
            materialize_assets(ctx, &dirs, false)
        })
        .err()
        .expect("symlink_or_copy_dir 失敗應回 Err");
    assert!(format!("{err7:?}").contains("建立 skill link"), "{err7:?}");

    let t8 = TestEnv::posix().with_fs_wrapper(|inner| {
        let mut f = SetupFaultFs::new(inner);
        f.symlink_dir_result = Some(Ok(LinkKind::Copied));
        Arc::new(f)
    });
    // 預先建立一般檔案佔住 agents_skill_link，覆蓋 remove_file 分支
    t8.write_file(&t8.home().join(".agents/skills/serialwrap"), b"stale-file");
    let report8 = t8
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t8.home());
            materialize_assets(ctx, &dirs, false)
        })
        .expect("Copied 分支應成功");
    assert_eq!(report8.skill_link_kind, LinkKind::Copied);

    // 7) 預先建立目錄佔住 agents_skill_link（覆蓋 is_dir -> remove_tree）與既有 symlink 失敗
    // 固定 PAL 的成功回報，分別核對 Symlink 與上方 Copied 的摘要。
    let t9 = TestEnv::posix().with_fs_wrapper(|inner| {
        let mut f = SetupFaultFs::new(inner);
        f.symlink_dir_result = Some(Ok(LinkKind::Symlink));
        Arc::new(f)
    });
    std::fs::create_dir_all(t9.home().join(".agents/skills/serialwrap/sub")).unwrap();
    let report9 = t9
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t9.home());
            materialize_assets(ctx, &dirs, false)
        })
        .expect("既有目錄應被替換");
    assert_eq!(report9.skill_link_kind, LinkKind::Symlink);
    assert!(!t9.home().join(".agents/skills/serialwrap/sub").exists());
    assert!(t9.home().join(".agents/skills/serialwrap/SKILL.md").is_file());

    // 8) 舊 serialwrap-mcp symlink 移除失敗
    let t10 = TestEnv::posix().with_fs_wrapper(|inner| {
        let mut f = SetupFaultFs::new(inner);
        f.read_link_override = Some((
            ".agents/skills/serialwrap-mcp".into(),
            Some(PathBuf::from("/opt/custom-skills/serialwrap-mcp")),
        ));
        f.fail_remove_tree_suffix = Some(".agents/skills/serialwrap-mcp".into());
        Arc::new(f)
    });
    let err10 = t10
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t10.home());
            materialize_assets(ctx, &dirs, false)
        })
        .err()
        .expect("移除舊 skill link 失敗應回 Err");
    assert!(format!("{err10:?}").contains("移除舊 skill link"), "{err10:?}");

    // 9) wrapper 目錄 mkdir 失敗與 set_mode 失敗
    let t11 = TestEnv::posix().with_fs_fault_mkdirs_suffix(".local/bin");
    let err11 = t11
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t11.home());
            materialize_assets(ctx, &dirs, false)
        })
        .err()
        .expect("wrapper mkdir 失敗應回 Err");
    assert!(format!("{err11:?}").contains("建立 wrapper 目錄"), "{err11:?}");

    let t12 = TestEnv::posix().with_fs_wrapper(|inner| {
        let mut f = SetupFaultFs::new(inner);
        f.fail_set_mode_suffix = Some("serialwrap-minicom".into());
        Arc::new(f)
    });
    let err12 = t12
        .with_cli_ctx(|ctx| {
            let dirs = user_dirs(&ctx.env, &t12.home());
            materialize_assets(ctx, &dirs, false)
        })
        .err()
        .expect("wrapper set_mode 失敗應回 Err");
    assert!(format!("{err12:?}").contains("設定 wrapper 權限"), "{err12:?}");
}

#[test]
fn materialize_assets_atomic_replace_profile_conflict_reread_and_restore_paths() {
    // 1) 遷移期間原檔被改動 → 拒絕覆寫並保留新內容
    let t1 = TestEnv::posix();
    let custom = t1.config_dir().join("profiles/custom.yaml");
    t1.write_file(&custom, OLD_PRPL_PROFILE.as_bytes());
    let custom_clone = custom.clone();
    let t1 = t1.with_fs_after_read_suffix("custom.yaml", move || {
        std::fs::write(&custom_clone, b"profiles: []\n# concurrent edit\n").unwrap();
    });
    let (res1, _, err1) = t1.with_cli_ctx_io(|ctx| {
        let dirs = user_dirs(&ctx.env, &t1.home());
        materialize_assets(ctx, &dirs, false)
    });
    assert!(res1.is_err());
    assert!(err1.contains("在遷移期間已變更，拒絕覆寫"), "{err1}");
    assert_eq!(
        std::fs::read(&custom).unwrap(),
        b"profiles: []\n# concurrent edit\n"
    );

    // 2) 重讀失敗（第 2 次 read custom.yaml 失敗）
    let t2 = TestEnv::posix().with_fs_wrapper(|inner| {
        let f = SetupFaultFs::new(inner);
        *f.fail_read_on_nth.lock().unwrap() = Some(("custom.yaml".into(), 2, 0));
        Arc::new(f)
    });
    t2.write_file(&t2.config_dir().join("profiles/custom.yaml"), OLD_PRPL_PROFILE.as_bytes());
    let (res2, _, err2) = t2.with_cli_ctx_io(|ctx| {
        let dirs = user_dirs(&ctx.env, &t2.home());
        materialize_assets(ctx, &dirs, false)
    });
    assert!(res2.is_err());
    assert!(err2.contains("重讀 profile"), "{err2}");

    // 3) 原子取代失敗但未改壞原檔（原樣回報錯誤）
    let t3 = TestEnv::posix().with_fs_fault_write_suffix("custom.yaml");
    t3.write_file(&t3.config_dir().join("profiles/custom.yaml"), OLD_PRPL_PROFILE.as_bytes());
    let (res3, _, err3) = t3.with_cli_ctx_io(|ctx| {
        let dirs = user_dirs(&ctx.env, &t3.home());
        materialize_assets(ctx, &dirs, false)
    });
    assert!(res3.is_err());
    assert!(err3.contains("原子寫入 profile"), "{err3}");
    assert!(!err3.contains("原檔已回復"), "{err3}");

    // 4) 原子取代寫壞原檔後成功回復原檔
    let t4 = TestEnv::posix().with_fs_wrapper(|inner| {
        let f = SetupFaultFs::new(inner);
        *f.corrupt_on_atomic_replace.lock().unwrap() = Some(("custom.yaml".into(), false));
        Arc::new(f)
    });
    let p4 = t4.config_dir().join("profiles/custom.yaml");
    t4.write_file(&p4, OLD_PRPL_PROFILE.as_bytes());
    let (res4, _, err4) = t4.with_cli_ctx_io(|ctx| {
        let dirs = user_dirs(&ctx.env, &t4.home());
        materialize_assets(ctx, &dirs, false)
    });
    assert!(res4.is_err());
    assert!(err4.contains("原檔已回復"), "{err4}");
    assert_eq!(std::fs::read(&p4).unwrap(), OLD_PRPL_PROFILE.as_bytes());

    // 5) 原子取代寫壞原檔且回復也失敗
    let t5 = TestEnv::posix().with_fs_wrapper(|inner| {
        let f = SetupFaultFs::new(inner);
        *f.corrupt_on_atomic_replace.lock().unwrap() = Some(("custom.yaml".into(), true));
        Arc::new(f)
    });
    let p5 = t5.config_dir().join("profiles/custom.yaml");
    t5.write_file(&p5, OLD_PRPL_PROFILE.as_bytes());
    let (res5, _, err5) = t5.with_cli_ctx_io(|ctx| {
        let dirs = user_dirs(&ctx.env, &t5.home());
        materialize_assets(ctx, &dirs, false)
    });
    assert!(res5.is_err());
    assert!(err5.contains("原檔回復失敗"), "{err5}");
}

#[test]
fn migrate_managed_profiles_reports_list_dir_and_read_failures() {
    // list_dir 失敗
    let t1 = TestEnv::posix().with_fs_wrapper(|inner| {
        let mut f = SetupFaultFs::new(inner);
        f.fail_list_dir_suffix = Some("/profiles".into());
        Arc::new(f)
    });
    let (res1, _, err1) = t1.with_cli_ctx_io(|ctx| {
        let dirs = user_dirs(&ctx.env, &t1.home());
        materialize_assets(ctx, &dirs, false)
    });
    assert!(res1.is_err());
    assert!(err1.contains("列舉 managed profiles"), "{err1}");
    assert!(err1.contains("已成功處理：無"), "{err1}");

    // 單一 profile 讀取失敗
    let t2 = TestEnv::posix().with_fs_fault_read_suffix("custom_unreadable.yaml");
    t2.write_file(
        &t2.config_dir().join("profiles/custom_unreadable.yaml"),
        OLD_PRPL_PROFILE.as_bytes(),
    );
    let (res2, _, err2) = t2.with_cli_ctx_io(|ctx| {
        let dirs = user_dirs(&ctx.env, &t2.home());
        materialize_assets(ctx, &dirs, false)
    });
    assert!(res2.is_err());
    assert!(err2.contains("讀取") && err2.contains("custom_unreadable.yaml"), "{err2}");
}

#[test]
fn internal_system_profile_migration_env_rejects_windows_and_runs_posix_via_fs_fake() {
    // Windows 平台呼叫內部遷移環境變數必須拒絕（rc=1）
    let tw = TestEnv::windows().with_var("SW_INTERNAL_P290_MIGRATE_SYSTEM_PROFILES", "1");
    let (rc_w, out_w, err_w) = tw.run(&["setup"]);
    assert_eq!(rc_w, 1);
    assert!(out_w.is_empty());
    assert!(err_w.contains("只支援 POSIX"), "{err_w}");

    // POSIX 平台透過測試 FsOps 攔截 /etc/serialwrap/profiles（不碰主機 /etc）：空目錄回 0
    let tp_ok = TestEnv::posix()
        .with_var("SW_INTERNAL_P290_MIGRATE_SYSTEM_PROFILES", "1")
        .with_fs_wrapper(|inner| {
            let mut f = SetupFaultFs::new(inner);
            f.empty_list_dir_exact = Some("/etc/serialwrap/profiles".into());
            Arc::new(f)
        });
    let (rc_ok, _, err_ok) = tp_ok.run(&["setup"]);
    assert_eq!(rc_ok, 0, "stderr={err_ok}");
    assert!(err_ok.is_empty());

    // POSIX 平台 /etc/serialwrap/profiles list_dir 失敗回 1
    let tp_err = TestEnv::posix()
        .with_var("SW_INTERNAL_P290_MIGRATE_SYSTEM_PROFILES", "1")
        .with_fs_wrapper(|inner| {
            let mut f = SetupFaultFs::new(inner);
            f.fail_list_dir_suffix = Some("/etc/serialwrap/profiles".into());
            Arc::new(f)
        });
    let (rc_err, _, err_err) = tp_err.run(&["setup"]);
    assert_eq!(rc_err, 1);
    assert!(err_err.contains("列舉 managed profiles"), "{err_err}");
}

// ---- stage_system_profiles 與 system_install_plan 錯誤分支 ----------------------------

#[test]
fn setup_system_reports_stage_system_profiles_read_and_non_profile_overwrite() {
    // 1) system-profiles 內既有 default.yaml 讀取失敗 → pending_privileged 轉 Config error → INTERNAL_ERROR (rc=1)
    let t1 = TestEnv::posix()
        .with_systemd(true)
        .with_real_service()
        .with_fs_fault_read_suffix("system-profiles/default.yaml");
    t1.write_file(
        &t1.home().join(".local/share/serialwrap/system-profiles/default.yaml"),
        OLD_PRPL_PROFILE.as_bytes(),
    );
    let (rc1, out1, _) = t1.run(&["setup", "--system"]);
    assert_eq!(rc1, 1);
    let j1 = json(&out1);
    assert_eq!(s(&j1, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j1, "message").contains("讀取既有 system profile"), "{j1:?}");

    // 2) system-profiles 內既有 default.yaml 不是有效 YAML（contains_timeout_key 失敗）
    let t2 = TestEnv::posix().with_systemd(true).with_real_service();
    t2.write_file(
        &t2.home().join(".local/share/serialwrap/system-profiles/default.yaml"),
        b"profiles: [broken\n",
    );
    let (rc2, out2, _) = t2.run(&["setup", "--system"]);
    assert_eq!(rc2, 1);
    let j2 = json(&out2);
    assert_eq!(s(&j2, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j2, "message").contains("檢查既有 system profile"), "{j2:?}");

    // 3) system-profiles 內既有 default.yaml 並非 profile 文件且不含 timeout key → 以內建資產覆寫
    let t3 = TestEnv::posix().with_systemd(true).with_real_service();
    let staged = t3.home().join(".local/share/serialwrap/system-profiles/default.yaml");
    t3.write_file(&staged, b"unrelated: true\n");
    let (rc3, out3, _) = t3.run(&["setup", "--system"]);
    assert_eq!(rc3, 0, "{out3}");
    let content = std::fs::read_to_string(&staged).unwrap();
    assert!(
        content.contains("timeout_recovery_keys"),
        "非 profile 的既有檔應被內建資產覆寫：{content}"
    );
}

#[test]
fn setup_system_with_sudo_handles_command_err_during_file_commands() {
    let t = TestEnv::posix()
        .with_systemd(true)
        .with_supervisor_state("on-demand", false, false)
        .with_command_err(
            &[
                "sudo",
                "mkdir",
                "-p",
                "/etc/serialwrap/profiles",
            ],
            PalErrorKind::Io,
            "sudo unavailable",
        );
    let (rc, out, _) = t.run(&["setup", "--system", "--with-sudo"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    assert!(b(&j, "ok"));
    assert_eq!(s(&j["setup"], "mode"), "systemd-system");
}

// ---- reconcile / stop_old / start_new / pending_privileged 分支 -----------------------

#[test]
fn reconcile_stops_old_returns_false_for_unknown_mode() {
    let t = TestEnv::posix();
    let req = ReconcileRequest {
        old_mode: SupervisionMode::Other("custom".into()),
        target_mode: SupervisionMode::OnDemand,
        home: t.home(),
        daemon_running: true,
        daemon_id: DaemonIdentity::default(),
        old_endpoint: t.default_socket(),
        any_flashing: false,
        with_sudo: false,
        force: false,
        hold_target: false,
        socket_path: Some(t.default_socket()),
        config_path: t.config_path(),
        old_stop: OldStop::Reconcile,
        restart_daemon: false,
        preserve_config_format: false,
    };
    let stops = t.with_cli_ctx(|ctx| reconcile_stops_old(ctx, &req));
    assert!(!stops);
}

#[test]
fn reconcile_stop_old_already_stopped_disables_old_systemd_unit() {
    let t = TestEnv::posix()
        .with_systemd(true)
        .with_supervisor_state("systemd-user", true, false);
    let req = ReconcileRequest {
        old_mode: SupervisionMode::SystemdUser,
        target_mode: SupervisionMode::OnDemand,
        home: t.home(),
        daemon_running: false,
        daemon_id: DaemonIdentity {
            known: true,
            ..DaemonIdentity::default()
        },
        old_endpoint: t.default_socket(),
        any_flashing: false,
        with_sudo: false,
        force: false,
        hold_target: false,
        socket_path: Some(t.default_socket()),
        config_path: t.config_path(),
        old_stop: OldStop::AlreadyStopped,
        restart_daemon: false,
        preserve_config_format: false,
    };
    let result = t
        .with_cli_ctx(|ctx| reconcile(ctx, &req))
        .expect("AlreadyStopped 切換應成功");
    assert_eq!(result.get("mode"), Some(&PyValue::Str("on-demand".into())));
    assert_eq!(result.get("transitioned"), Some(&PyValue::Bool(true)));
    let actions: Vec<String> = t.service().actions().into_iter().map(|a| a.1).collect();
    assert!(
        actions.iter().any(|a| a.contains("disable") || a == "set_enabled:false"),
        "應停用舊 systemd unit，不應再送 stop：{actions:?}"
    );
    assert!(
        !actions.iter().any(|a| a == "stop"),
        "AlreadyStopped 不得再送 stop：{actions:?}"
    );
}

#[test]
fn reconcile_pending_privileged_handles_windows_service_downgrade_and_non_restart_pending() {
    // 1) windows-service -> windows-task：列出 sc.exe stop + sc.exe config disabled 與 OD-12 警告
    let tw = TestEnv::windows().with_supervisor_state("windows-service", true, false);
    let (rc, out, _) = tw.run(&["setup", "--windows-task"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    assert!(b(&j, "ok"));
    assert!(!b(&j["setup"], "applied"));
    let pending = j["setup"]["pending_sudo"].as_array().unwrap();
    assert!(
        pending.iter().any(|cmd| cmd.as_array().unwrap().iter().any(|a| a == "stop")),
        "應包含 sc.exe stop：{pending:?}"
    );
    assert!(
        pending.iter().any(|cmd| cmd.as_array().unwrap().iter().any(|a| a == "disabled")),
        "應包含 sc.exe config start= disabled：{pending:?}"
    );

    // 2) pending_privileged 在 restart_daemon=true 但 restart_pending=false（跨模式無 sudo 切到 systemd-system）
    let tp = TestEnv::posix().with_systemd(true).with_real_service();
    let req = ReconcileRequest {
        old_mode: SupervisionMode::OnDemand,
        target_mode: SupervisionMode::SystemdSystem,
        home: tp.home(),
        daemon_running: false,
        daemon_id: DaemonIdentity::default(),
        old_endpoint: tp.default_socket(),
        any_flashing: false,
        with_sudo: false,
        force: false,
        hold_target: false,
        socket_path: Some("/run/serialwrap/serialwrapd.sock".into()),
        config_path: tp.config_path(),
        old_stop: OldStop::Reconcile,
        restart_daemon: true,
        preserve_config_format: false,
    };
    let pending_res = tp
        .with_cli_ctx(|ctx| reconcile(ctx, &req))
        .expect("應回傳 pending_sudo");
    assert_eq!(pending_res.get("applied"), Some(&PyValue::Bool(false)));
    assert_eq!(pending_res.get("daemon_restart"), Some(&PyValue::Null));
}

#[test]
fn reconcile_reports_windows_task_install_start_and_stop_failures() {
    // 1) windows-task 註冊失敗（install 回非 0 rc）
    let t1 = TestEnv::windows().with_supervisor_state("on-demand", false, false);
    t1.service().fail_records("install", 5);
    let (rc1, out1, _) = t1.run(&["setup", "--windows-task"]);
    assert_eq!(rc1, 1);
    let j1 = json(&out1);
    assert_eq!(s(&j1, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j1, "message").contains("windows-task 工作註冊失敗，rc=5"), "{j1:?}");

    // 2) windows-task 跨模式啟動失敗（action Start 回 rc=1）
    let t2 = TestEnv::windows().with_supervisor_state("on-demand", false, false);
    t2.service().respond(ServiceResult {
        ok: false,
        mode: "windows-task".into(),
        action: "start".into(),
        rc: Some(1),
        stdout: None,
        stderr: Some("access denied".into()),
        error_code: None,
        hint: None,
        phase: None,
    });
    let (rc2, out2, _) = t2.run(&["setup", "--windows-task"]);
    assert_eq!(rc2, 1);
    let j2 = json(&out2);
    assert_eq!(s(&j2, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j2, "message").contains("啟動 windows-task 失敗（rc=1）"), "{j2:?}");

    // 3) windows-task 切回 on-demand 時 graceful_stop 回非 Timeout 失敗（set_enabled:false 失敗）
    let t3 = TestEnv::windows()
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4321);
    t3.service().fail_records("set_enabled:false", 5);
    let (rc3, out3, _) = t3.run(&["setup", "--on-demand"]);
    assert_eq!(rc3, 1);
    let j3 = json(&out3);
    assert_eq!(s(&j3, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j3, "message").contains("停止舊 windows-task 失敗"), "{j3:?}");

    // 4) reconcile 直接呼叫：any_flashing=true 且 force=false 拒絕執行
    let t4 = TestEnv::posix();
    let req4 = ReconcileRequest {
        old_mode: SupervisionMode::OnDemand,
        target_mode: SupervisionMode::OnDemand,
        home: t4.home(),
        daemon_running: false,
        daemon_id: DaemonIdentity::default(),
        old_endpoint: t4.default_socket(),
        any_flashing: true,
        with_sudo: false,
        force: false,
        hold_target: false,
        socket_path: Some(t4.default_socket()),
        config_path: t4.config_path(),
        old_stop: OldStop::Reconcile,
        restart_daemon: false,
        preserve_config_format: false,
    };
    let err4 = t4
        .with_cli_ctx(|ctx| reconcile(ctx, &req4))
        .expect_err("flash 中且無 force 必須拒絕 reconcile");
    assert!(format!("{err4:?}").contains("FlashingBusy"), "{err4:?}");

    // 5) WindowsTask 切回 on-demand 時舊 daemon 逾時不結束 → WaitOldExitTimeout (rc=1)
    let t5 = TestEnv::windows()
        .with_supervisor_state("windows-task", true, true)
        .with_daemon_alive_forever(TestEnv::win_endpoint(), 4321);
    t5.rpc().respond(
        TestEnv::win_endpoint(),
        "daemon.stop",
        r#"{"ok":true,"stopping":true}"#,
    );
    let (rc5, out5, _) = t5.run(&["setup", "--on-demand"]);
    assert_eq!(rc5, 1);
    let j5 = json(&out5);
    assert_eq!(s(&j5, "error_code"), "TIMEOUT");
    assert_eq!(s(&j5, "phase"), "reconcile_wait_old_exit");
}

#[test]
fn reconcile_reports_user_unit_write_failure_and_non_systemd_restart_null_and_config_save_failure() {
    // 1) systemd-user 寫入 unit 檔失敗
    let t1 = TestEnv::posix()
        .with_systemd(true)
        .with_supervisor_state("on-demand", false, false)
        .with_fs_fault_write_suffix("systemd/user/serialwrap.service");
    let (rc1, out1, _) = t1.run(&["setup", "--user"]);
    assert_eq!(rc1, 1);
    let j1 = json(&out1);
    assert_eq!(s(&j1, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j1, "message").contains("寫入 user unit 失敗"), "{j1:?}");

    // 2) 直接呼叫 reconcile：WindowsTask 同模式但 restart_daemon=true → daemon_restart 為 null
    let t2 = TestEnv::windows().with_supervisor_state("windows-task", true, false);
    let req2 = ReconcileRequest {
        old_mode: SupervisionMode::WindowsTask,
        target_mode: SupervisionMode::WindowsTask,
        home: t2.home(),
        daemon_running: false,
        daemon_id: DaemonIdentity::default(),
        old_endpoint: TestEnv::win_endpoint().into(),
        any_flashing: false,
        with_sudo: false,
        force: false,
        hold_target: false,
        socket_path: Some(TestEnv::win_endpoint().into()),
        config_path: t2.config_path(),
        old_stop: OldStop::Reconcile,
        restart_daemon: true,
        preserve_config_format: false,
    };
    let res2 = t2.with_cli_ctx(|ctx| reconcile(ctx, &req2)).expect("應成功");
    assert_eq!(res2.get("daemon_restart"), Some(&PyValue::Null));

    // 3) reconcile 寫回 config.yaml 失敗
    let t3 = TestEnv::posix()
        .with_supervisor_state("on-demand", false, false)
        .with_fs_fault_write_suffix("config.yaml");
    let (rc3, out3, _) = t3.run(&["setup", "--on-demand"]);
    assert_eq!(rc3, 1);
    let j3 = json(&out3);
    assert_eq!(s(&j3, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j3, "message").contains("config.yaml") || s(&j3, "message").contains("fake write"), "{j3:?}");
}

// ---- verify_daemon_code_after_restart -------------------------------------------------

#[test]
fn verify_daemon_code_after_restart_handles_config_err_and_mismatch() {
    let t = TestEnv::posix().with_config("supervision_mode: [broken\n");
    let ns = sw_cli::argparse::Namespace::default();
    let verdict = t.with_cli_ctx(|ctx| verify_daemon_code_after_restart(ctx, &ns, Some("fp-new")));
    assert_eq!(verdict, "unreachable");

    let t2 = TestEnv::posix().with_rpc_ok_default(
        "health.ping",
        r#"{"ok":true,"pong":true,"code_fingerprint":"fp-old"}"#,
    );
    let verdict2 =
        t2.with_cli_ctx(|ctx| verify_daemon_code_after_restart(ctx, &ns, Some("fp-new")));
    assert_eq!(verdict2, "mismatch");
}

// ---- com0com / run_optional_step / run_setup 選用元件與錯誤分支 -----------------------

#[test]
fn run_optional_step_covers_missing_manifest_bad_manifest_wrong_pair_and_spawn_err() {
    let t = TestEnv::windows().with_process();
    let empty_bundle = t.home().join("empty-bundle");
    std::fs::create_dir_all(&empty_bundle).unwrap();

    // 1) 缺 release-manifest.json → component_absent
    let r1 = t.with_cli_ctx(|ctx| run_optional_step(ctx, &empty_bundle, OptionalStep::RemoveCom0com));
    assert_eq!(r1.get("reason"), Some(&PyValue::Str("component_absent".into())));
    assert_eq!(r1.get("removed"), Some(&PyValue::Bool(false)));

    // 2) 壞 JSON manifest → helper_failed
    let bad_bundle = t.home().join("bad-bundle");
    std::fs::create_dir_all(&bad_bundle).unwrap();
    t.write_file(&bad_bundle.join("release-manifest.json"), b"{bad json");
    let r2 = t.with_cli_ctx(|ctx| run_optional_step(ctx, &bad_bundle, OptionalStep::RemoveCom0com));
    assert_eq!(r2.get("reason"), Some(&PyValue::Str("helper_failed".into())));

    // 3) 完整 manifest 但不含 com0com → component_absent
    let no_com = t.home().join("no-com0com");
    write_complete_bundle(&no_com, CURRENT_VERSION, "x86_64-pc-windows-gnu", true, &[], &[]);
    let r3 = t.with_cli_ctx(|ctx| run_optional_step(ctx, &no_com, OptionalStep::RemoveCom0com));
    assert_eq!(r3.get("reason"), Some(&PyValue::Str("component_absent".into())));

    // 4) 含 com0com 的合法 bundle：傳非預設 pair → helper_failed；spawn_elevated 非 0 → helper_failed + helper_rc
    let helper_bytes = b"fixture-helper".to_vec();
    let mut comp_files = vec![
        ("optional/com0com/setupc.exe", b"fixture-setupc".to_vec()),
        ("optional/com0com/com0com.inf", b"fixture-inf".to_vec()),
        ("optional/com0com/LICENSE-GPLv2.txt", b"fixture-license".to_vec()),
        ("optional/com0com/SOURCE.md", b"fixture-source".to_vec()),
        ("optional/com0com/PROVENANCE.json", b"{}".to_vec()),
    ];
    comp_files.sort_by(|a, b| a.0.cmp(b.0));
    let mut digest_buf = Vec::new();
    for (rel, body) in &comp_files {
        digest_buf.extend_from_slice(rel.as_bytes());
        digest_buf.push(0);
        digest_buf.extend_from_slice(body);
    }
    let comp_digest = sw_proto::digest::sha256_hex(&digest_buf);
    let helper_sha = sw_proto::digest::sha256_hex(&helper_bytes);
    let com_json = format!(
        r#"{{"optional":true,"default_selected":false,"requires_elevation":true,"experimental":true,"version":"3.0.0.0","path":"optional/com0com/","sha256":"{comp_digest}","license":"GPL-2.0","license_file":"optional/com0com/LICENSE-GPLv2.txt","source_offer_file":"optional/com0com/SOURCE.md","provenance_file":"optional/com0com/PROVENANCE.json","helper":{{"path":"bin/sw-com0com-helper.exe","sha256":"{helper_sha}"}},"default_pair":["COM20","COM21"]}}"#
    );
    let mut extra_files = vec![("bin/sw-com0com-helper.exe", helper_bytes)];
    extra_files.extend(comp_files);
    let ok_bundle = t.home().join("ok-com0com");
    write_complete_bundle(
        &ok_bundle,
        CURRENT_VERSION,
        "x86_64-pc-windows-gnu",
        true,
        &extra_files,
        &[("com0com", com_json)],
    );
    let r4 = t.with_cli_ctx(|ctx| {
        run_optional_step(
            ctx,
            &ok_bundle,
            OptionalStep::InstallCom0com {
                pair: ("COM30".into(), "COM31".into()),
            },
        )
    });
    assert_eq!(r4.get("reason"), Some(&PyValue::Str("helper_failed".into())));
    assert_eq!(r4.get("installed"), Some(&PyValue::Bool(false)));

    t.process()
        .elevation_result(sw_pal::ElevatedOutcome::Exited(7));
    let (r5, _, err5) = t.with_cli_ctx_io(|ctx| {
        run_optional_step(
            ctx,
            &ok_bundle,
            OptionalStep::InstallCom0com {
                pair: ("COM20".into(), "COM21".into()),
            },
        )
    });
    assert_eq!(r5.get("reason"), Some(&PyValue::Str("helper_failed".into())));
    assert_eq!(
        r5.get("helper_rc"),
        Some(&PyValue::Int(sw_proto::pyjson::PyInt::Small(7)))
    );
    assert!(err5.contains("實驗性"), "{err5}");
}

#[test]
fn run_setup_remove_com0com_without_installed_bundle_reports_component_absent() {
    let t = TestEnv::windows().with_install_root();
    let (rc, out, _) = t.run(&["setup", "--remove-com0com"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    assert!(b(&j, "ok"));
    assert_eq!(s(&j["optional_components"]["com0com"], "reason"), "component_absent");
    assert!(!b(&j["optional_components"]["com0com"], "removed"));
}

// ---- run_setup 整體入口的異常、恢復與特殊路徑 -----------------------------------------

#[test]
fn run_setup_rejects_corrupted_autostart_hold_and_invalid_manifest_env() {
    // 1) 損壞的 autostart-hold.json → supervision_set_recover 失敗
    let t1 = TestEnv::windows().with_install_root();
    t1.write_file(&t1.state_dir().join("autostart-hold.json"), b"{bad-hold");
    let (rc1, out1, err1) = t1.run(&["setup"]);
    assert_eq!(rc1, 2);
    let j1 = json(&out1);
    assert_eq!(s(&j1, "phase"), "supervision_set_recover");
    assert!(err1.contains("setup failed"), "{err1}");

    // 2) 無效的 SERIALWRAP_RELEASE_MANIFEST（指向損壞 JSON）→ INVALID_ARGS
    let bad_manifest = t1.home().join("broken-manifest.json");
    t1.write_file(&bad_manifest, b"{broken");
    let t2 = TestEnv::posix()
        .with_install_root()
        .with_var(
            "SERIALWRAP_RELEASE_MANIFEST",
            &bad_manifest.to_string_lossy(),
        );
    let (rc2, out2, _) = t2.run(&["setup"]);
    assert_eq!(rc2, 2);
    let j2 = json(&out2);
    assert_eq!(s(&j2, "error_code"), "INVALID_ARGS");
}

#[test]
fn run_setup_from_bundle_rejects_invalid_target_mode_for_platform() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--windows-task"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(s(&j, "error_code"), "INVALID_ARGS");
    assert!(s(&j, "message").contains("不適用於本平台"), "{j:?}");
}

#[test]
fn run_setup_handles_remote_endpoint_materialize_error_and_windows_port_errors() {
    // 1) 非本機 --endpoint → 拒絕（REMOTE_NOT_SUPPORTED，print_endpoint_resolution_error 回 1）
    let t1 = TestEnv::posix().with_supervisor_state("on-demand", false, false);
    let (rc1, out1, _) = t1.run(&["--endpoint", "tcp://192.0.2.5:48700", "setup"]);
    assert_eq!(rc1, 1);
    let j1 = json(&out1);
    assert_eq!(s(&j1, "error_code"), "REMOTE_NOT_SUPPORTED");

    // 2) materialize_assets 在 run_setup 中失敗 → INTERNAL_ERROR (rc=1)
    let t2 = TestEnv::posix()
        .with_supervisor_state("on-demand", false, false)
        .with_fs_fault_mkdirs_suffix("/profiles");
    let (rc2, out2, _) = t2.run(&["setup", "--on-demand"]);
    assert_eq!(rc2, 1);
    let j2 = json(&out2);
    assert_eq!(s(&j2, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j2, "message").contains("資產物化失敗"), "{j2:?}");

    // 3) Windows setup：指定埠無法 bind（ExplicitPortUnavailable）
    let t3 = TestEnv::windows()
        .with_supervisor_state("on-demand", false, false)
        .with_rpc_listen(Arc::new(MockRpcListenerFactory::with_filter(|_| false)));
    let (rc3, out3, _) = t3.run(&["--socket", "tcp://127.0.0.1:49000", "setup", "--on-demand"]);
    assert_eq!(rc3, 2);
    let j3 = json(&out3);
    assert_eq!(s(&j3, "error_code"), "INVALID_ARGS");
    assert!(s(&j3, "message").contains("指定的 TCP 埠無法 bind"), "{j3:?}");

    // 4) Windows setup：預設埠 48700..=49151 全不可用（NoAvailableDefaultPort）
    let t4 = TestEnv::windows()
        .with_supervisor_state("on-demand", false, false)
        .with_rpc_listen(Arc::new(MockRpcListenerFactory::with_filter(|_| false)));
    let (rc4, out4, _) = t4.run(&["setup", "--on-demand"]);
    assert_eq!(rc4, 2);
    let j4 = json(&out4);
    assert_eq!(s(&j4, "error_code"), "INVALID_ARGS");
    assert!(s(&j4, "message").contains("48700–49151"), "{j4:?}");

    // 5) Windows setup：預設埠 48700 不可用、自動選 48701 並寫回設定
    let t5 = TestEnv::windows()
        .with_supervisor_state("on-demand", false, false)
        .with_rpc_listen(Arc::new(MockRpcListenerFactory::with_filter(|port| port == 48_701)));
    let (rc5, out5, err5) = t5.run(&["setup", "--on-demand"]);
    assert_eq!(rc5, 0, "{out5}");
    assert!(b(&json(&out5), "ok"));
    assert!(err5.contains("selected port 48701"), "{err5}");
    let cfg5 = std::fs::read_to_string(t5.config_path()).unwrap();
    assert!(cfg5.contains("tcp://127.0.0.1:48701"), "{cfg5}");
}

#[derive(Clone, Copy)]
enum ScriptedLockOutcome {
    Free,
    AlreadyRunning,
    SocketUnavailable,
    IoError,
}

struct DummyLockGuard;
impl sw_pal::lock::InstanceLockGuard for DummyLockGuard {
    fn release(self: Box<Self>) {}
}

struct ScriptedInstanceLock(ScriptedLockOutcome);
impl sw_pal::lock::InstanceLockFactory for ScriptedInstanceLock {
    fn acquire(
        &self,
        _lock_path: &Path,
        _ep: &sw_pal::EndpointSpec,
    ) -> Result<Box<dyn sw_pal::lock::InstanceLockGuard>, sw_pal::lock::InstanceLockError> {
        match self.0 {
            ScriptedLockOutcome::Free => Ok(Box::new(DummyLockGuard)),
            ScriptedLockOutcome::AlreadyRunning => {
                Err(sw_pal::lock::InstanceLockError::AlreadyRunning)
            }
            ScriptedLockOutcome::SocketUnavailable => {
                Err(sw_pal::lock::InstanceLockError::SocketUnavailable)
            }
            ScriptedLockOutcome::IoError => Err(sw_pal::lock::InstanceLockError::Io(
                PalError::plain(PalErrorKind::PermissionDenied, "lock denied"),
            )),
        }
    }
}

#[test]
fn run_setup_windows_ping_timeout_reports_lock_probe_states() {
    // 1) ping timeout + lock 未被持有 → daemon_running=false 並印出偵測訊息
    let t1 = TestEnv::windows()
        .with_supervisor_state("on-demand", false, false)
        .with_rpc_refused_kind(TestEnv::win_endpoint(), PalErrorKind::TimedOut)
        .with_instance_lock(Arc::new(ScriptedInstanceLock(ScriptedLockOutcome::Free)));
    let (rc1, out1, err1) = t1.run(&["setup", "--on-demand"]);
    assert_eq!(rc1, 0, "{out1}");
    assert!(b(&json(&out1), "ok"));
    assert!(
        err1.contains("singleton lock was acquired and released"),
        "{err1}"
    );

    // 2) ping timeout + lock 無法判定（SocketUnavailable / IoError）→ Timeout exit 2
    for outcome in [ScriptedLockOutcome::SocketUnavailable, ScriptedLockOutcome::IoError] {
        let t2 = TestEnv::windows()
            .with_supervisor_state("on-demand", false, false)
            .with_rpc_refused_kind(TestEnv::win_endpoint(), PalErrorKind::TimedOut)
            .with_instance_lock(Arc::new(ScriptedInstanceLock(outcome)));
        let (rc2, out2, err2) = t2.run(&["setup", "--on-demand"]);
        assert_eq!(rc2, 2, "out={out2} err={err2}");
        let j2 = json(&out2);
        assert_eq!(s(&j2, "error_code"), "TIMEOUT");
        assert!(s(&j2, "message").contains("拒絕啟動第二個 daemon"), "{j2:?}");
    }

    // 3) ping timeout + lock 被其他行程持有 → daemon_running=true（印 singleton lock is held）
    let t3 = TestEnv::windows()
        .with_supervisor_state("on-demand", false, false)
        .with_rpc_refused_kind(TestEnv::win_endpoint(), PalErrorKind::TimedOut)
        .with_instance_lock(Arc::new(ScriptedInstanceLock(
            ScriptedLockOutcome::AlreadyRunning,
        )));
    let (rc3, out3, err3) = t3.run(&["setup", "--on-demand"]);
    assert_eq!(rc3, 0, "out={out3} err={err3}");
    assert!(b(&json(&out3), "ok"));
    assert!(err3.contains("singleton lock is held"), "{err3}");
}

#[test]
fn run_setup_wsl_sudo_install_failure_records_ran_command_and_continues() {
    let t = TestEnv::posix()
        .with_wsl(true)
        .with_systemd(false)
        .with_supervisor_state("on-demand", false, false)
        .with_fs_read_override("/etc/wsl.conf", b"[network]\ngenerateResolvConf = true\n");
    let stage = t.home().join(".local/share/serialwrap/wsl.conf");
    let stage_s = stage.display().to_string();
    let t = t.with_command(
        &["sudo", "install", "-m", "0644", &stage_s, "/etc/wsl.conf"],
        1,
        "",
        "sudo failed",
    );
    let (rc, out, _) = t.run(&["setup", "--system", "--with-sudo"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    assert!(b(&j, "ok"));
    let ran = j["setup"]["ran"].as_array().unwrap();
    let first = ran.first().expect("應記錄 wsl.conf sudo install").as_array().unwrap();
    assert_eq!(first[0], "sudo");
    assert_eq!(first[1], "install");
    assert_eq!(first[5], "/etc/wsl.conf");
}

#[test]
fn run_setup_handles_user_path_failure_and_installed_com0com_and_homedrive_fallback() {
    // 1) ensure_user_path 失敗（broadcast 失敗）→ rc=2、phase=setup_user_path、含重試指令
    let t1 = TestEnv::windows()
        .with_install_root()
        .with_current(CURRENT_VERSION, None)
        .with_installed_entry_exe()
        .with_supervisor_state("on-demand", false, false);
    t1.registry().fail_next_environment_broadcast();
    let (rc1, out1, err1) = t1.run(&["setup", "--on-demand"]);
    assert_eq!(rc1, 2);
    let j1 = json(&out1);
    assert!(!b(&j1, "ok"));
    assert_eq!(s(&j1, "phase"), "setup_user_path");
    assert_eq!(s(&j1, "reason"), "user_path_update_failed");
    assert!(s(&j1, "message").contains("PowerShell"), "{j1:?}");
    assert!(err1.contains("無法更新目前使用者 PATH"), "{err1}");

    // 2) 非 bundle 入口帶 --with-com0com：沒有安裝版本時回報 component_absent
    let t2 = TestEnv::windows()
        .with_install_root()
        .with_installed_entry_exe()
        .with_supervisor_state("on-demand", false, false);
    let (rc2, out2, _) = t2.run(&["setup", "--on-demand", "--with-com0com"]);
    assert_eq!(rc2, 0, "{out2}");
    let j2 = json(&out2);
    assert!(b(&j2, "ok"));
    assert_eq!(
        s(&j2["optional_components"]["com0com"], "reason"),
        "component_absent"
    );

    // 3) 非 bundle 入口未帶 --with-com0com，但登錄已有預設 com0com pair → 回報 optional_components.com0com.installed=true
    let t3 = TestEnv::windows()
        .with_install_root()
        .with_installed_entry_exe()
        .with_supervisor_state("on-demand", false, false);
    t3.registry().set_com0com_pairs(&[("COM20", "COM21")]);
    let (rc3, out3, _) = t3.run(&["setup", "--on-demand"]);
    assert_eq!(rc3, 0, "{out3}");
    let j3 = json(&out3);
    assert!(b(&j3["optional_components"]["com0com"], "installed"));

    // 4) Windows USERPROFILE 為空時走 HOMEDRIVE + HOMEPATH 回退
    let drive_home = t3.home().join("drivehome");
    std::fs::create_dir_all(&drive_home).unwrap();
    let t4 = TestEnv::windows()
        .with_var("USERPROFILE", "")
        .with_var("HOMEDRIVE", "")
        .with_var("HOMEPATH", &drive_home.display().to_string())
        .with_supervisor_state("on-demand", false, false);
    let (rc4, out4, _) = t4.run(&["setup", "--on-demand"]);
    assert_eq!(rc4, 0, "{out4}");
    assert!(b(&json(&out4), "ok"));
    assert!(drive_home.join(".local/share/serialwrap/skill").is_dir());
    assert!(!t4.home().join(".local/share/serialwrap/skill").exists());

    // 5) 非 bundle 入口帶 --with-com0com：已安裝版本存在但 manifest 不含 com0com（且 current.dir 為絕對路徑）
    let t5 = TestEnv::windows()
        .with_install_root()
        .with_current(CURRENT_VERSION, None)
        .with_installed_entry_exe()
        .with_supervisor_state("on-demand", false, false);
    let abs_ver = t5.root().versions.join(CURRENT_VERSION);
    let abs_current = format!(
        r#"{{"bundle_version":"{CURRENT_VERSION}","dir":{},"previous":null}}"#,
        sw_proto::pyjson::dumps(&PyValue::Str(abs_ver.to_string_lossy().into_owned()), &sw_proto::pyjson::CLI_STDOUT)
    );
    t5.write_file(&t5.root().current_file, abs_current.as_bytes());
    let (rc5, out5, _) = t5.run(&["setup", "--on-demand", "--with-com0com"]);
    assert_eq!(rc5, 0, "{out5}");
    let j5 = json(&out5);
    assert!(b(&j5, "ok"));
    assert_eq!(
        s(&j5["optional_components"]["com0com"], "reason"),
        "component_absent"
    );
}

#[test]
fn run_setup_wsl_needs_restart_carries_recovered_autostart_hold() {
    let t = TestEnv::posix()
        .with_wsl(true)
        .with_systemd(false)
        .with_supervisor_state("on-demand", false, false)
        .with_fs_read_override("/etc/wsl.conf", b"");
    // 預留一個可復原的 on-demand autostart-hold.json，驗證 needs_restart 回應攜帶 recovered_autostart_hold
    t.write_file(
        &t.state_dir().join("autostart-hold.json"),
        br#"{"schema_version":1,"op":"supervision_set","old_mode":"on-demand","target_mode":"systemd-user","kind":"no_supervisor","endpoint":"unix:///tmp/old.sock"}"#,
    );
    let stage = t.home().join(".local/share/serialwrap/wsl.conf");
    let stage_s = stage.display().to_string();
    let t = t.with_command(
        &["sudo", "install", "-m", "0644", &stage_s, "/etc/wsl.conf"],
        0,
        "",
        "",
    );
    let (rc, out, _) = t.run(&["setup", "--system", "--with-sudo"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    assert!(b(&j, "ok"));
    assert!(b(&j, "needs_restart"));
    assert!(j.get_key("recovered_autostart_hold").is_some(), "{j:?}");
}
