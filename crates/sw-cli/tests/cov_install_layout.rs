//! 0.5.3 覆蓋補測（sw-cli 一）：安裝版面（`install_layout`）的解析、驗證、切換與還原失敗路徑。
//!
//! 直接呼叫公開 API（`read_current`、`verify_bundle*`、`stage_version`、`switch_entries`、`revert_entries`、
//! `locate_manifest`、`classify_exe`、`install_lock`），以替身檔案系統製造單一失敗條件，斷言回傳的錯誤種類、
//! 錯誤文字、差異清單與磁碟上留下的入口與暫存檔。

mod support;

use std::path::{Path, PathBuf};

use support::*;
use sw_cli::install_layout::{self as layout, ExeLocation, InstallRoot, LayoutError};
use sw_cli::pairing::PairingDiff;
use sw_pal::PalErrorKind;
use sw_proto::release_manifest::{parse_manifest, ReleaseManifest};

fn manifest_of(dir: &Path) -> ReleaseManifest {
    parse_manifest(&std::fs::read_to_string(dir.join("release-manifest.json")).unwrap()).expect("測試 manifest 必須可解析")
}

fn verify(t: &TestEnv, dir: &Path) -> Result<Vec<String>, Vec<PairingDiff>> {
    let m = manifest_of(dir);
    t.with_cli_ctx(|ctx| layout::verify_bundle_with_warnings(ctx, dir, &m))
}

fn fields(diffs: &[PairingDiff]) -> Vec<&str> {
    diffs.iter().map(|d| d.field.as_str()).collect()
}

fn diff_for<'a>(diffs: &'a [PairingDiff], field: &str) -> &'a PairingDiff {
    diffs.iter().find(|d| d.field == field).unwrap_or_else(|| panic!("缺少差異 {field}：{diffs:?}"))
}

// ---- read_current ---------------------------------------------------------------------

fn parse_err(root: &InstallRoot) -> String {
    match layout::read_current(root) {
        Err(LayoutError::Parse { path, message }) => {
            assert_eq!(path, root.current_file, "錯誤必須指向 current-release.json");
            message
        }
        other => panic!("應為 Parse 錯誤：{other:?}"),
    }
}

#[test]
fn read_current_reports_each_malformed_shape_with_the_offending_field() {
    let cases: Vec<(&[u8], &str)> = vec![
        (b"\xff\xfe", "JSON 必須為 UTF-8"),
        (b"{x", "Expecting property name"),
        (b"[1]", "current-release.json 頂層必須為物件"),
        (b"{}", "缺少欄位 bundle_version"),
        (br#"{"bundle_version":5,"dir":"d"}"#, "欄位 bundle_version 必須為字串"),
        (br#"{"bundle_version":"1.0.0"}"#, "缺少欄位 dir"),
        (br#"{"bundle_version":"1.0.0","dir":"d","previous":"x"}"#, "欄位 previous 必須為物件或 null"),
        (br#"{"bundle_version":"1.0.0","dir":"d","previous":{"dir":"p"}}"#, "缺少欄位 bundle_version"),
        (br#"{"bundle_version":"1.0.0","dir":"d","previous":{"bundle_version":"0.9.0"}}"#, "缺少欄位 dir"),
        (br#"{"bundle_version":"1.0.0","dir":"d","previous":{"bundle_version":"0.9.0","dir":5}}"#, "欄位 previous.dir 必須為字串"),
        (br#"{"bundle_version":"1.0.0","dir":"d","backup_dir":5}"#, "欄位 backup_dir 必須為字串或 null"),
        (br#"{"bundle_version":"1.0.0","dir":"d","switched_at":5}"#, "欄位 switched_at 必須為字串或 null"),
    ];
    for (bytes, expected) in cases {
        let t = TestEnv::posix().with_install_root();
        let root = t.root();
        std::fs::write(&root.current_file, bytes).unwrap();
        let message = parse_err(&root);
        assert!(message.contains(expected), "{bytes:?}：訊息應含「{expected}」，實得「{message}」");
    }
}

#[test]
fn read_current_returns_none_when_missing_and_io_error_when_unreadable() {
    let t = TestEnv::posix().with_install_root();
    let root = t.root();
    assert_eq!(layout::read_current(&root).unwrap(), None, "沒有 current 檔是正常狀態");
    // current 路徑是目錄：讀取失敗不是「不存在」，必須回 Io 而不是 None。
    std::fs::create_dir_all(&root.current_file).unwrap();
    match layout::read_current(&root) {
        Err(LayoutError::Io { path, .. }) => assert_eq!(path, root.current_file),
        other => panic!("應為 Io 錯誤：{other:?}"),
    }
}

#[test]
fn read_current_ignores_unknown_keys_and_keeps_previous_and_backup() {
    let t = TestEnv::posix().with_install_root();
    let root = t.root();
    std::fs::write(
        &root.current_file,
        br#"{"bundle_version":"1.0.0","dir":"versions/1.0.0","future":{"x":1},"previous":{"bundle_version":"0.9.0","dir":"versions/0.9.0"},"backup_dir":"/b","switched_at":"T"}"#,
    )
    .unwrap();
    let current = layout::read_current(&root).unwrap().unwrap();
    assert_eq!(current.bundle_version, "1.0.0");
    assert_eq!(current.previous.as_ref().map(|p| (p.bundle_version.as_str(), p.dir.as_str())), Some(("0.9.0", "versions/0.9.0")));
    assert_eq!(current.backup_dir.as_deref(), Some("/b"));
    assert_eq!(current.switched_at, "T");
}

#[test]
fn layout_error_messages_name_the_cause_for_every_variant() {
    let io = LayoutError::Io { path: PathBuf::from("/p"), message: "boom".into() };
    let parse = LayoutError::Parse { path: PathBuf::from("/q"), message: "bad".into() };
    assert_eq!(LayoutError::ExistingCorrupt(PathBuf::from("/v/1.0.0")).to_string(), "既有版本驗證失敗：/v/1.0.0");
    assert_eq!(parse.to_string(), "資料無效（/q）：bad");
    assert_eq!(LayoutError::ManifestNotFound("找不到".into()).to_string(), "找不到");
    assert_eq!(
        LayoutError::RevertEntriesFailed(vec![io.clone(), parse.clone()]).to_string(),
        "入口回復失敗：檔案操作失敗（/p）：boom; 資料無效（/q）：bad"
    );
    assert_eq!(
        LayoutError::RevertFailed { original: Box::new(io.clone()), revert: Box::new(parse) }.to_string(),
        "入口切換失敗：檔案操作失敗（/p）：boom；回復失敗：資料無效（/q）：bad"
    );
    let diffs: Vec<PairingDiff> = (0..21)
        .map(|n| PairingDiff { field: format!("f{n}"), expected: "e".into(), actual: "a".into() })
        .collect();
    let text = LayoutError::BundleVerificationFailed { path: PathBuf::from("/b"), diffs: diffs.clone() }.to_string();
    assert!(text.contains("f19: expected e, actual a") && !text.contains("f20:"), "{text}");
    assert!(text.ends_with("另有 1 項差異"), "{text}");
    let few = LayoutError::BundleVerificationFailed { path: PathBuf::from("/b"), diffs: diffs[..2].to_vec() }.to_string();
    assert_eq!(few, "bundle 驗證失敗（/b）：f0: expected e, actual a; f1: expected e, actual a");
}

// ---- verify_bundle：SHA256SUMS 與 manifest ----------------------------------------------

fn good_bundle() -> TestEnv {
    TestEnv::posix().with_bundle(CURRENT_VERSION)
}

#[test]
fn verify_bundle_accepts_complete_bundle_and_warns_about_unlisted_bytecode_only() {
    let t = good_bundle();
    let dir = t.bundle_dir();
    std::fs::write(dir.join("py/sw_core/__pycache__/extra.cpython-312.pyc"), b"unlisted bytecode").unwrap();
    let warnings = verify(&t, &dir).expect("__pycache__ 內未列入 SHA256SUMS 的 .pyc 只是警告");
    assert_eq!(warnings, ["未列入 SHA256SUMS 的 Python bytecode：py/sw_core/__pycache__/extra.cpython-312.pyc"]);
    // 同名 .pyc 若不在 __pycache__ 內就不是容許的例外。
    std::fs::write(dir.join("py/sw_core/extra.pyc"), b"unlisted bytecode").unwrap();
    let diffs = verify(&t, &dir).unwrap_err();
    assert_eq!(fields(&diffs), ["sha256:py/sw_core/extra.pyc"]);
    assert_eq!((diffs[0].expected.as_str(), diffs[0].actual.as_str()), ("checksum 項目", "missing"));
}

#[test]
fn verify_bundle_reports_every_kind_of_checksum_manifest_damage() {
    let sums_of = |t: &TestEnv| std::fs::read_to_string(t.bundle_dir().join("SHA256SUMS")).unwrap();
    let first_line = |t: &TestEnv| sums_of(t).lines().next().unwrap().to_string();

    // 無法讀取
    let t = good_bundle();
    std::fs::remove_file(t.bundle_dir().join("SHA256SUMS")).unwrap();
    let diffs = verify(&t, &t.bundle_dir()).unwrap_err();
    let d = diff_for(&diffs, "sha256:SHA256SUMS");
    assert_eq!(d.expected, "checksum manifest");
    assert!(d.actual.starts_with("unreadable:"), "{d:?}");

    // 非 UTF-8
    let t = good_bundle();
    std::fs::write(t.bundle_dir().join("SHA256SUMS"), b"\xff\xfe").unwrap();
    let diffs = verify(&t, &t.bundle_dir()).unwrap_err();
    assert_eq!(diff_for(&diffs, "sha256:SHA256SUMS").expected, "UTF-8 checksum manifest");

    // 缺兩個空白分隔
    let t = good_bundle();
    let text = format!("{}garbage-line\n", sums_of(&t));
    std::fs::write(t.bundle_dir().join("SHA256SUMS"), text).unwrap();
    let diffs = verify(&t, &t.bundle_dir()).unwrap_err();
    let d = diff_for(&diffs, "sha256:SHA256SUMS");
    assert_eq!((d.expected.as_str(), d.actual.as_str()), ("<64 lowercase hex>  <path>", "garbage-line"));

    // 摘要格式錯與不安全路徑
    for (line, field) in [
        ("ABCDEF  bin/short-digest".to_string(), "sha256:bin/short-digest"),
        (format!("{}  ../evil", "a".repeat(64)), "sha256:../evil"),
        (format!("{}  /abs/path", "b".repeat(64)), "sha256:/abs/path"),
    ] {
        let t = good_bundle();
        let text = format!("{}{line}\n", sums_of(&t));
        std::fs::write(t.bundle_dir().join("SHA256SUMS"), text).unwrap();
        let diffs = verify(&t, &t.bundle_dir()).unwrap_err();
        let d = diff_for(&diffs, field);
        assert_eq!((d.expected.as_str(), d.actual.as_str()), ("安全的相對路徑與 SHA-256", line.as_str()));
    }

    // 重複項目
    let t = good_bundle();
    let line = first_line(&t);
    let path = line.split_once("  ").unwrap().1.to_string();
    let text = format!("{}{line}\n", sums_of(&t));
    std::fs::write(t.bundle_dir().join("SHA256SUMS"), text).unwrap();
    let diffs = verify(&t, &t.bundle_dir()).unwrap_err();
    let d = diff_for(&diffs, &format!("sha256:{path}"));
    assert_eq!((d.expected.as_str(), d.actual.as_str()), ("唯一 checksum 項目", "重複項目"));
}

#[test]
fn verify_bundle_reports_manifest_that_is_not_utf8() {
    let t = good_bundle();
    let dir = t.bundle_dir();
    let m = manifest_of(&dir);
    std::fs::write(dir.join("release-manifest.json"), b"\xff\xfe\xfd").unwrap();
    let diffs = t.with_cli_ctx(|ctx| layout::verify_bundle(ctx, &dir, &m)).unwrap_err();
    let d = diff_for(&diffs, "release-manifest.json");
    assert_eq!((d.expected.as_str(), d.actual.as_str()), ("valid manifest matching verifier input", "invalid UTF-8"));
}

#[test]
fn verify_bundle_reports_changed_profiles_tree_and_undeclared_digests() {
    // 資產 profile 被改：樹摘要與 SHA256SUMS 都要指出。
    let t = good_bundle();
    let dir = t.bundle_dir();
    std::fs::write(dir.join("py/sw_core/assets/profiles/default.yaml"), b"profile: tampered\n").unwrap();
    let diffs = verify(&t, &dir).unwrap_err();
    assert!(fields(&diffs).contains(&"tree_sha256:profiles"), "{diffs:?}");
    assert!(fields(&diffs).contains(&"sha256:py/sw_core/assets/profiles/default.yaml"), "{diffs:?}");

    // manifest 沒宣告 profiles 與 package 樹摘要：回報 undeclared。
    let t = good_bundle();
    let dir = t.bundle_dir();
    let text = std::fs::read_to_string(dir.join("release-manifest.json")).unwrap();
    let mut doc = match sw_proto::pyjson::loads(&text).unwrap() {
        sw_proto::pyjson::PyValue::Dict(d) => d,
        _ => panic!(),
    };
    if let Some(sw_proto::pyjson::PyValue::Dict(components)) = doc.0.get_mut("components") {
        if let Some(sw_proto::pyjson::PyValue::Dict(assets)) = components.0.get_mut("assets") {
            assets.0.shift_remove("profiles_sha256");
        }
        if let Some(sw_proto::pyjson::PyValue::Dict(daemon)) = components.0.get_mut("daemon") {
            if let Some(sw_proto::pyjson::PyValue::Dict(package)) = daemon.0.get_mut("package") {
                package.0.shift_remove("tree_sha256");
            }
        }
    }
    let edited = sw_proto::pyjson::dumps_dict(&doc, &sw_proto::pyjson::DISK_STABLE);
    std::fs::write(dir.join("release-manifest.json"), &edited).unwrap();
    match parse_manifest(&edited) {
        Ok(m) => {
            let diffs = t.with_cli_ctx(|ctx| layout::verify_bundle_with_warnings(ctx, &dir, &m)).unwrap_err();
            for field in ["tree_sha256:profiles", "tree_sha256:daemon"] {
                let d = diff_for(&diffs, field);
                assert_eq!((d.expected.as_str(), d.actual.as_str()), ("declared tree SHA-256", "undeclared"), "{field}");
            }
        }
        Err(error) => panic!("缺少樹摘要的 manifest 應可解析並由驗證回報 undeclared：{error}"),
    }
}

#[test]
fn verify_bundle_reports_declared_com0com_component_without_files() {
    let t = TestEnv::posix();
    let dir = t.bundle_dir();
    let helper_sha = sha256_hex(b"helper");
    let component = format!(
        r#"{{"optional":true,"default_selected":false,"requires_elevation":true,"experimental":true,"version":"3.0.0.0","path":"optional/com0com/","sha256":"{}","license":"GPL-2.0","license_file":"optional/com0com/LICENSE-GPLv2.txt","source_offer_file":"optional/com0com/SOURCE.md","provenance_file":"optional/com0com/PROVENANCE.json","helper":{{"path":"bin/sw-com0com-helper","sha256":"{helper_sha}"}},"default_pair":["COM20","COM21"]}}"#,
        "0".repeat(64)
    );
    write_complete_bundle(&dir, CURRENT_VERSION, "x86_64-unknown-linux-gnu", false, &[("bin/sw-com0com-helper", b"helper".to_vec())], &[("com0com", component)]);
    let diffs = verify(&t, &dir).unwrap_err();
    let d = diff_for(&diffs, "components.com0com.sha256");
    assert_eq!(d.expected, "0".repeat(64));
    assert!(!d.actual.is_empty(), "必須說明 com0com 目錄為何無法計算摘要：{d:?}");
    assert!(
        !fields(&diffs).contains(&"components.com0com.helper.sha256"),
        "helper 本身完好，不得列為差異：{diffs:?}"
    );
}

// ---- stage_version ----------------------------------------------------------------------

#[test]
fn stage_version_replaces_leftover_staging_directory_and_installs_verified_copy() {
    let t = good_bundle().with_install_root();
    let root = t.root();
    let m = manifest_of(&t.bundle_dir());
    let staging = root.versions.join(format!("{CURRENT_VERSION}.staging"));
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join("leftover"), b"x").unwrap();
    let dir = t.with_cli_ctx(|ctx| layout::stage_version(ctx, &root, &t.bundle_dir(), &m)).unwrap();
    assert_eq!(dir, root.versions.join(CURRENT_VERSION));
    assert!(!staging.exists(), "暫存目錄必須清掉");
    assert!(!dir.join("leftover").exists(), "前次失敗的殘留不得混進版本目錄");
    assert_eq!(
        std::fs::read(dir.join("bin/serialwrap")).unwrap(),
        std::fs::read(t.bundle_dir().join("bin/serialwrap")).unwrap()
    );
}

#[test]
fn stage_version_rejects_invalid_version_and_corrupt_existing_directory() {
    let t = good_bundle().with_install_root();
    let root = t.root();
    let mut m = manifest_of(&t.bundle_dir());
    m.bundle_version = "1.0".to_string();
    match t.with_cli_ctx(|ctx| layout::stage_version(ctx, &root, &t.bundle_dir(), &m)) {
        Err(LayoutError::Parse { message, .. }) => assert_eq!(message, "bundle_version 格式不合法"),
        other => panic!("{other:?}"),
    }
    // 既有版本目錄內容被改：不覆寫，回報 ExistingCorrupt。
    let m = manifest_of(&t.bundle_dir());
    let existing = root.versions.join(CURRENT_VERSION);
    std::fs::create_dir_all(existing.join("bin")).unwrap();
    std::fs::write(existing.join("bin/serialwrap"), b"old").unwrap();
    match t.with_cli_ctx(|ctx| layout::stage_version(ctx, &root, &t.bundle_dir(), &m)) {
        Err(LayoutError::ExistingCorrupt(path)) => assert_eq!(path, existing),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read(existing.join("bin/serialwrap")).unwrap(), b"old", "既有目錄不得被覆寫");
}

// ---- switch_entries / revert_entries -----------------------------------------------------

fn posix_with_symlink_entries() -> (TestEnv, PathBuf) {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_virtual_symlinks();
    let root = t.root();
    std::fs::create_dir_all(&root.bin).unwrap();
    for name in &root.entry_names {
        let _ = std::fs::remove_file(root.bin.join(name));
        t.fs_symlink_file(&root.bin.join(name), &root.versions.join("0.4.0").join("bin").join(name));
    }
    let new_version = root.versions.join(CURRENT_VERSION);
    (t, new_version)
}

fn link_target(t: &TestEnv, path: &Path) -> PathBuf {
    t.fs_read_link(path).expect("入口應為 symlink")
}

fn assert_entries_point_to(t: &TestEnv, version: &str) {
    let root = t.root();
    for name in &root.entry_names {
        assert_eq!(
            link_target(t, &root.bin.join(name)),
            root.versions.join(version).join("bin").join(name),
            "{name} 應指向 {version}"
        );
        assert!(!t.fs_exists(&root.bin.join(format!("{name}.new"))) && t.fs_read_link(&root.bin.join(format!("{name}.new"))).is_none(), "{name}.new 暫存必須清掉");
        assert!(!t.fs_exists(&root.bin.join(format!("{name}.restore"))) && t.fs_read_link(&root.bin.join(format!("{name}.restore"))).is_none(), "{name}.restore 暫存必須清掉");
    }
}

#[test]
fn switch_entries_rejects_relative_version_dir_and_non_regular_sources() {
    let (t, version_dir) = posix_with_symlink_entries();
    let root = t.root();
    match t.with_cli_ctx(|ctx| layout::switch_entries(ctx, &root, Path::new("versions/x"))) {
        Err(LayoutError::Parse { message, .. }) => assert_eq!(message, "版本目錄必須是絕對路徑"),
        other => panic!("{other:?}"),
    }
    // 入口來源本身是 symlink：不得接受（指向隔離目錄內的目標，不碰主機檔案）。
    let outside = t.home().join("outside-target");
    std::fs::write(&outside, b"outside").unwrap();
    let source = version_dir.join("bin").join(&root.entry_names[0]);
    std::fs::remove_file(&source).unwrap();
    t.fs_symlink_file(&source, &outside);
    match t.with_cli_ctx(|ctx| layout::switch_entries(ctx, &root, &version_dir)) {
        Err(LayoutError::Parse { message, path }) => {
            assert_eq!(message, "版本入口必須是已存在的一般檔案");
            assert_eq!(path, source);
        }
        other => panic!("{other:?}"),
    }
    assert_entries_point_to(&t, "0.4.0");
}

#[test]
fn switch_entries_failure_on_second_entry_restores_the_first_symlink() {
    let (t, version_dir) = posix_with_symlink_entries();
    let t = t.with_fs_fault_replace_source_contains("serialwrapd.new");
    let root = t.root();
    let err = t.with_cli_ctx(|ctx| layout::switch_entries(ctx, &root, &version_dir)).unwrap_err();
    match &err {
        LayoutError::Io { message, .. } => assert_eq!(message, "fake replace fault"),
        other => panic!("原始錯誤應原樣回報（還原成功時）：{other:?}"),
    }
    assert_entries_point_to(&t, "0.4.0");
}

#[test]
fn switch_entries_reports_revert_failure_together_with_the_original_error() {
    let (t, version_dir) = posix_with_symlink_entries();
    let t = t.with_fs_fault_replace_source_contains("serialwrapd.new").with_fs_fault_replace_suffix(".restore");
    let root = t.root();
    let err = t.with_cli_ctx(|ctx| layout::switch_entries(ctx, &root, &version_dir)).unwrap_err();
    match err {
        LayoutError::RevertFailed { original, revert } => {
            assert!(matches!(*original, LayoutError::Io { .. }), "{original:?}");
            match *revert {
                LayoutError::RevertEntriesFailed(errors) => {
                    // 失敗的第二個入口與已切換的第一個入口都沒能還原。
                    assert_eq!(errors.len(), 2, "{errors:?}");
                    assert!(errors.iter().all(|e| e.to_string().contains("fake replace fault")), "{errors:?}");
                }
                other => panic!("{other:?}"),
            }
        }
        other => panic!("{other:?}"),
    }
    // 還原失敗時第一個入口仍指向新版：journal 必須保留，由呼叫端據此復原；暫存檔不得殘留。
    let root = t.root();
    assert_eq!(link_target(&t, &root.bin.join(&root.entry_names[0])), version_dir.join("bin").join(&root.entry_names[0]));
    assert!(t.fs_read_link(&root.bin.join("serialwrapd.new")).is_none());
}

#[test]
fn switch_entries_combines_revert_and_staged_cleanup_errors_when_new_entry_cannot_be_removed() {
    // 第二個入口 replace 失敗，且後續移除 `.new` 暫存檔也失敗：revert_entries 與 switch_entries 清理錯誤都必須納入 RevertFailed。
    let (t, version_dir) = posix_with_symlink_entries();
    let t = t
        .with_fs_fault_replace_source_contains("serialwrapd.new")
        .with_fs_fault_remove_suffix(".new");
    let root = t.root();
    let err = t.with_cli_ctx(|ctx| layout::switch_entries(ctx, &root, &version_dir)).unwrap_err();
    match err {
        LayoutError::RevertFailed { original, revert } => {
            assert!(matches!(*original, LayoutError::Io { ref message, .. } if message == "fake replace fault"), "{original:?}");
            match *revert {
                LayoutError::RevertEntriesFailed(errors) => {
                    assert!(errors.len() >= 2, "revert 與收尾清理的 remove 錯誤都應保留：{errors:?}");
                    assert!(errors.iter().all(|e| e.to_string().contains("fake remove fault")), "{errors:?}");
                }
                other => panic!("{other:?}"),
            }
        }
        other => panic!("{other:?}"),
    }
    // 第一個入口仍已成功還原回 0.4.0。
    assert_eq!(
        link_target(&t, &root.bin.join(&root.entry_names[0])),
        root.versions.join("0.4.0").join("bin").join(&root.entry_names[0])
    );
}

#[cfg(all(test, unix))]
#[test]
fn posix_real_symlink_switch_and_revert_restore_os_symlinks() {
    let t = TestEnv::posix().with_install_root().with_installed("0.4.0").with_installed(CURRENT_VERSION);
    let root = t.root();
    std::fs::create_dir_all(&root.bin).unwrap();
    for name in &root.entry_names {
        let entry = root.bin.join(name);
        let _ = std::fs::remove_file(&entry);
        sw_pal::fakes::real_fs()
            .symlink_file(&entry, &root.versions.join("0.4.0").join("bin").join(name))
            .expect("POSIX 真實 symlink 建立失敗");
    }
    let new_version = root.versions.join(CURRENT_VERSION);
    let report = t.with_cli_ctx(|ctx| layout::switch_entries(ctx, &root, &new_version)).unwrap();
    for name in &root.entry_names {
        assert_eq!(std::fs::read_link(root.bin.join(name)).unwrap(), new_version.join("bin").join(name));
    }
    t.with_cli_ctx(|ctx| layout::revert_entries(ctx, &root, &report)).unwrap();
    for name in &root.entry_names {
        assert_eq!(std::fs::read_link(root.bin.join(name)).unwrap(), root.versions.join("0.4.0").join("bin").join(name));
    }
}

#[test]
fn revert_entries_restores_old_file_or_removes_entry_that_did_not_exist() {
    let t = TestEnv::windows().with_install_root().with_installed("0.4.0").with_installed(CURRENT_VERSION).with_current("0.4.0", None);
    let root = t.root();
    let version_dir = root.versions.join(CURRENT_VERSION);
    let before: Vec<Vec<u8>> = root.entry_names.iter().map(|n| std::fs::read(root.bin.join(n)).unwrap()).collect();
    // 第二個入口原本不存在：還原時必須移除新放進去的檔案。
    let removed = root.bin.join(&root.entry_names[1]);
    std::fs::remove_file(&removed).unwrap();
    let report = t.with_cli_ctx(|ctx| layout::switch_entries(ctx, &root, &version_dir)).unwrap();
    assert_eq!(report.replaced.len(), 2);
    assert_eq!(report.old_files.len(), 1, "只有原本存在的入口會留下 .old 保存檔");
    assert_eq!(
        std::fs::read(root.bin.join(&root.entry_names[0])).unwrap(),
        std::fs::read(version_dir.join("bin").join(&root.entry_names[0])).unwrap()
    );
    t.with_cli_ctx(|ctx| layout::revert_entries(ctx, &root, &report)).unwrap();
    assert_eq!(std::fs::read(root.bin.join(&root.entry_names[0])).unwrap(), before[0], "原有入口必須回到舊內容");
    assert!(!removed.exists(), "原本不存在的入口必須移除");
}

#[test]
fn switch_entries_clears_generated_old_files_but_keeps_look_alikes() {
    let t = TestEnv::windows().with_install_root().with_installed("0.4.0").with_installed(CURRENT_VERSION).with_current("0.4.0", None);
    let root = t.root();
    let name = root.entry_names[0].clone();
    let old_active_bytes = std::fs::read(root.bin.join(&name)).unwrap();
    let stale_sentinel = b"stale-generated-sentinel";
    assert_ne!(old_active_bytes.as_slice(), stale_sentinel);
    for generated in ["20260101-010101", "20260101-010101-007", "20260101-010101-overflow"] {
        std::fs::write(root.bin.join(format!("{name}.old.{generated}")), stale_sentinel).unwrap();
    }
    let keep = ["20260101-010101-12", "2026-0101-010101", "20260101-010101-ab7"];
    for suffix in keep {
        std::fs::write(root.bin.join(format!("{name}.old.{suffix}")), b"keep").unwrap();
    }
    std::fs::write(root.bin.join("other.old.20260101-010101"), b"keep").unwrap();
    let report = t.with_cli_ctx(|ctx| layout::switch_entries(ctx, &root, &root.versions.join(CURRENT_VERSION))).unwrap();
    assert_eq!(report.old_files.len(), 2, "本次切換應保存兩個既有入口：{:?}", report.old_files);
    for generated in ["20260101-010101", "20260101-010101-007", "20260101-010101-overflow"] {
        let path = root.bin.join(format!("{name}.old.{generated}"));
        if report.old_files.contains(&path) {
            // 若執行當秒剛好與檔名碰撞，舊哨兵仍須已被清除，磁碟上留下的是本次新建的備份內容。
            let content = std::fs::read(&path).unwrap();
            assert_ne!(content.as_slice(), stale_sentinel, "舊哨兵必須已被清除");
            assert_eq!(content, old_active_bytes, "同檔名只允許來自本次新建的舊入口備份");
        } else {
            assert!(!path.exists(), "{generated} 是本程式產生的保存檔，應被清掉");
        }
    }
    for suffix in keep {
        assert_eq!(std::fs::read(root.bin.join(format!("{name}.old.{suffix}"))).unwrap(), b"keep", "{suffix} 不是本程式產生的格式，不得刪除");
    }
    assert_eq!(std::fs::read(root.bin.join("other.old.20260101-010101")).unwrap(), b"keep");
}

// ---- install_lock ------------------------------------------------------------------------

#[test]
fn install_lock_reports_unexpected_lock_errors_and_unwritable_root() {
    let t = TestEnv::posix().with_install_root().with_fs_fault_lock(PalErrorKind::Io);
    let root = t.root();
    let detail = t.with_cli_ctx(|ctx| layout::install_lock(ctx, &root)).unwrap_err();
    assert_eq!(s(&detail, "error_code"), "INTERNAL_ERROR");
    assert!(s(&detail, "message").contains("無法取得安裝鎖") && s(&detail, "message").contains("fake lock fault"), "{detail:?}");

    let t = TestEnv::posix().with_install_root().with_fs_fault_mkdirs_suffix("install");
    let root = t.root();
    let detail = t.with_cli_ctx(|ctx| layout::install_lock(ctx, &root)).unwrap_err();
    assert_eq!(s(&detail, "error_code"), "INTERNAL_ERROR");
    assert!(s(&detail, "message").starts_with("無法建立安裝根"), "{detail:?}");
}

// ---- locate_manifest / classify_exe ------------------------------------------------------

#[test]
fn locate_manifest_prefers_override_then_bundle_root_and_fails_closed() {
    // SERIALWRAP_RELEASE_MANIFEST 指到存在的檔案：以它為準。
    let t = good_bundle();
    let other = t.home().join("elsewhere-manifest.json");
    std::fs::copy(t.bundle_dir().join("release-manifest.json"), &other).unwrap();
    let t = t.with_var("SERIALWRAP_RELEASE_MANIFEST", &other.to_string_lossy());
    let (path, m) = t.with_cli_ctx(|ctx| layout::locate_manifest(ctx)).unwrap();
    assert_eq!(path, other);
    assert_eq!(m.bundle_version, CURRENT_VERSION);

    // 覆寫路徑不存在（放在測試隔離 tempdir 內，不碰主機檔案系統）：回到執行檔上兩層的 bundle manifest。
    let t = good_bundle();
    let missing = t.home().join("missing-manifest.json");
    assert!(!missing.exists());
    let t = t.with_var("SERIALWRAP_RELEASE_MANIFEST", &missing.to_string_lossy());
    let (path, _) = t.with_cli_ctx(|ctx| layout::locate_manifest(ctx)).unwrap();
    assert_eq!(path, t.bundle_dir().join("release-manifest.json"));

    // 找到但壞掉：回 Parse，不退回其他來源。
    let t = good_bundle();
    std::fs::write(t.bundle_dir().join("release-manifest.json"), b"{bad").unwrap();
    match t.with_cli_ctx(|ctx| layout::locate_manifest(ctx)) {
        Err(LayoutError::Parse { message, .. }) => assert!(message.starts_with("release manifest 無效："), "{message}"),
        other => panic!("{other:?}"),
    }
    let t = good_bundle();
    std::fs::write(t.bundle_dir().join("release-manifest.json"), b"\xff\xfe").unwrap();
    match t.with_cli_ctx(|ctx| layout::locate_manifest(ctx)) {
        Err(LayoutError::Parse { message, .. }) => assert!(message.starts_with("manifest 非 UTF-8："), "{message}"),
        other => panic!("{other:?}"),
    }

    // 沒有任何來源。
    let t = TestEnv::posix();
    std::fs::remove_file(t.bundle_dir().join("release-manifest.json")).ok();
    match t.with_cli_ctx(|ctx| layout::locate_manifest(ctx)) {
        Err(LayoutError::ManifestNotFound(message)) => assert_eq!(message, "找不到 release-manifest.json"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn locate_manifest_for_installed_windows_entry_follows_current_release() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_installed_entry_exe();
    let (path, m) = t.with_cli_ctx(|ctx| layout::locate_manifest(ctx)).unwrap();
    assert_eq!(m.bundle_version, "0.4.0");
    assert!(path.to_string_lossy().replace('\\', "/").ends_with("versions/0.4.0/release-manifest.json"), "{path:?}");

    // current 記錄的是絕對路徑：照用；該目錄沒有 manifest 就視為找不到。
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_installed_entry_exe();
    let empty = t.home().join("empty-version-dir");
    std::fs::create_dir_all(&empty).unwrap();
    let current = std::fs::read_to_string(&t.root().current_file).unwrap().replace("versions/0.4.0", &empty.to_string_lossy().replace('\\', "\\\\"));
    t.write_file(&t.root().current_file, current.as_bytes());
    match t.with_cli_ctx(|ctx| layout::locate_manifest(ctx)) {
        Err(LayoutError::ManifestNotFound(_)) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn classify_exe_distinguishes_installed_version_stable_entry_and_external() {
    type Case = (fn(&InstallRoot) -> PathBuf, fn(&InstallRoot) -> ExeLocation);
    let cases: Vec<Case> = vec![
        (
            |r| r.versions.join("1.2.3").join("bin").join(&r.entry_names[0]),
            |_| ExeLocation::InstalledVersion("1.2.3".into()),
        ),
        (|r| r.bin.join(&r.entry_names[0]), |_| ExeLocation::StableEntry),
        // versions 底下但不是入口檔名：視為外部，以 bin 的上一層為準。
        (
            |r| r.versions.join("1.2.3").join("bin").join("other-tool"),
            |r| ExeLocation::External(r.versions.join("1.2.3")),
        ),
        // 穩定入口目錄裡不是入口的檔案。
        (
            |r| r.bin.join("something-else"),
            |r| ExeLocation::External(r.bin.parent().unwrap().to_path_buf()),
        ),
        // 不在 bin 目錄下的外部執行檔：以其所在目錄為準。
        (|_| PathBuf::from("/opt/tools/serialwrap"), |_| ExeLocation::External(PathBuf::from("/opt/tools"))),
    ];
    for (index, (exe_of, expected_of)) in cases.into_iter().enumerate() {
        let probe = TestEnv::posix().with_install_root();
        let exe = exe_of(&probe.root());
        let t = probe.with_current_exe_path(&exe);
        let root = t.root();
        assert_eq!(t.with_cli_ctx(|ctx| layout::classify_exe(ctx, &root)), expected_of(&root), "案例 {index}：{exe:?}");
    }
}

// ---- 退役（Python daemon 已移除）bundle 的驗證 ---------------------------------------------

mod retired {
    use super::*;

    const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
    const V: &str = "1.0.0";

    fn files() -> Vec<(String, Vec<u8>)> {
        vec![
            ("bin/serialwrap".into(), b"cli\n".to_vec()),
            ("bin/serialwrapd".into(), b"launcher\n".to_vec()),
            ("assets/skill/SKILL.md".into(), b"skill\n".to_vec()),
            ("assets/skill/SKILL_WINDOWS.md".into(), b"skill windows\n".to_vec()),
            ("assets/profiles/default.yaml".into(), b"profile: default\n".to_vec()),
        ]
    }

    /// 與 `tree_digest` 相同的樹摘要（路徑 NUL 摘要 LF，依位元組序）。
    fn tree_digest(root: &Path) -> String {
        let mut entries: Vec<(String, String)> = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                    entries.push((rel, sha256_hex(std::fs::read(&path).unwrap())));
                }
            }
        }
        entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        sha256_hex(entries.iter().map(|(rel, digest)| format!("{rel}\0{digest}\n")).collect::<String>().as_bytes())
    }

    fn rewrite_sums(dir: &Path) {
        let mut sums: Vec<(String, String)> = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(current) = stack.pop() {
            for entry in std::fs::read_dir(&current).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let rel = path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/");
                    if rel != "release-manifest.json" && rel != "SHA256SUMS" {
                        sums.push((rel, sha256_hex(std::fs::read(&path).unwrap())));
                    }
                }
            }
        }
        sums.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        std::fs::write(dir.join("SHA256SUMS"), sums.iter().map(|(p, d)| format!("{d}  {p}\n")).collect::<String>()).unwrap();
    }

    /// 寫出退役 bundle；`extra` 為額外併入 `components` 的 JSON 片段（含前導逗號）。
    pub fn write(dir: &Path, extra: &str, drop_profiles_digest: bool) {
        for (rel, body) in files() {
            let path = dir.join(&rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let sha = |rel: &str| sha256_hex(std::fs::read(dir.join(rel)).unwrap());
        let profiles = if drop_profiles_digest { String::new() } else { format!(r#","profiles_sha256":"{}""#, tree_digest(&dir.join("assets/profiles"))) };
        let supervisor_sha = sha256_hex(b"UNITS = []\n");
        let task_xml_sha = sha256_hex(sw_pal::service_ctl::TASK_XML_TEMPLATE);
        let launcher = sha("bin/serialwrapd");
        let manifest = format!(
            r#"{{"schema_version":1,"bundle_version":"{V}","stage":"3","created_at":"2026-12-19T00:00:00+00:00","target":"x86_64-unknown-linux-gnu","git_revision":"{REVISION}","contract_revision":"{REVISION}","retirement":{{"python_daemon":"removed"}},"components":{{"cli":{{"implementation":"rust","version":"{V}","git_revision":"{REVISION}","path":"bin/serialwrap","sha256":"{}"}},"daemon":{{"implementation":"rust","version":"{V}","git_revision":"{REVISION}","launcher":{{"path":"bin/serialwrapd","sha256":"{launcher}"}},"code_fingerprint":"{}"}},"assets":{{"skill_sha256":"{}","skill_windows_sha256":"{}"{profiles}}},"supervisor":{{"default_mode":"on-demand","definition_sha256":"{supervisor_sha}","task_xml_template_sha256":"{task_xml_sha}"}}{extra}}},"pairing":{{"rule":"exact","cli_version":"{V}","daemon_version":"{V}"}}}}"#,
            sha("bin/serialwrap"),
            &launcher[..12],
            sha("assets/skill/SKILL.md"),
            sha("assets/skill/SKILL_WINDOWS.md"),
        );
        std::fs::write(dir.join("release-manifest.json"), manifest).unwrap();
        rewrite_sums(dir);
    }

    pub fn resum(dir: &Path) {
        rewrite_sums(dir)
    }

    pub fn com0com_json(digest: &str, helper_sha: &str) -> String {
        format!(
            r#","com0com":{{"optional":true,"default_selected":false,"requires_elevation":true,"experimental":true,"version":"3.0.0.0","path":"optional/com0com/","sha256":"{digest}","license":"GPL-2.0","license_file":"optional/com0com/LICENSE-GPLv2.txt","source_offer_file":"optional/com0com/SOURCE.md","provenance_file":"optional/com0com/PROVENANCE.json","helper":{{"path":"bin/sw-com0com-helper","sha256":"{helper_sha}"}},"default_pair":["COM20","COM21"]}}"#
        )
    }
}

#[test]
fn retired_bundle_baseline_is_clean() {
    let t = TestEnv::posix();
    let dir = t.bundle_dir();
    retired::write(&dir, "", false);
    assert_eq!(verify(&t, &dir), Ok(Vec::new()));
}

#[test]
fn retired_bundle_reports_changed_missing_and_undeclared_profiles_digest() {
    // 資產 profile 內容被改（SHA256SUMS 同步重算，只剩樹摘要不符）。
    let t = TestEnv::posix();
    let dir = t.bundle_dir();
    retired::write(&dir, "", false);
    std::fs::write(dir.join("assets/profiles/default.yaml"), b"profile: tampered\n").unwrap();
    retired::resum(&dir);
    let diffs = verify(&t, &dir).unwrap_err();
    assert_eq!(fields(&diffs), ["tree_sha256:profiles"], "{diffs:?}");
    assert_ne!(diffs[0].expected, diffs[0].actual);

    // manifest 沒宣告 profiles 摘要。
    let t = TestEnv::posix();
    let dir = t.bundle_dir();
    retired::write(&dir, "", true);
    let diffs = verify(&t, &dir).unwrap_err();
    let d = diff_for(&diffs, "tree_sha256:profiles");
    assert_eq!((d.expected.as_str(), d.actual.as_str()), ("declared tree SHA-256", "undeclared"));

    // profiles 目錄整個不見：以讀取錯誤作為實際值。
    let t = TestEnv::posix();
    let dir = t.bundle_dir();
    retired::write(&dir, "", false);
    std::fs::remove_dir_all(dir.join("assets/profiles")).unwrap();
    retired::resum(&dir);
    let diffs = verify(&t, &dir).unwrap_err();
    let d = diff_for(&diffs, "tree_sha256:profiles");
    assert!(d.expected.len() == 64 && !d.actual.is_empty(), "{d:?}");
}

#[test]
fn retired_bundle_checks_com0com_component_and_its_helper() {
    let helper = b"helper-bytes".to_vec();
    // 摘要依相對路徑的位元組序計算：大寫的 SOURCE.md 排在 setupc.exe 前面。
    let component_files = [("optional/com0com/SOURCE.md", b"src".to_vec()), ("optional/com0com/setupc.exe", b"setupc".to_vec())];
    let digest = {
        let mut buf = Vec::new();
        for (rel, body) in &component_files {
            buf.extend_from_slice(rel.as_bytes());
            buf.push(0);
            buf.extend_from_slice(body);
        }
        sha256_hex(&buf)
    };
    // 摘要與實際檔案相符：com0com 與 helper 都不得有差異。
    let t = TestEnv::posix();
    let dir = t.bundle_dir();
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("bin/sw-com0com-helper"), &helper).unwrap();
    for (rel, body) in &component_files {
        std::fs::create_dir_all(dir.join(rel).parent().unwrap()).unwrap();
        std::fs::write(dir.join(rel), body).unwrap();
    }
    retired::write(&dir, &retired::com0com_json(&digest, &sha256_hex(&helper)), false);
    let result = verify(&t, &dir);
    assert_eq!(result, Ok(Vec::new()), "摘要相符的 com0com 與 helper 不得有任何差異");

    // 元件摘要與 helper 摘要都不符。
    let t = TestEnv::posix();
    let dir = t.bundle_dir();
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("bin/sw-com0com-helper"), &helper).unwrap();
    for (rel, body) in &component_files {
        std::fs::create_dir_all(dir.join(rel).parent().unwrap()).unwrap();
        std::fs::write(dir.join(rel), body).unwrap();
    }
    retired::write(&dir, &retired::com0com_json(&"0".repeat(64), &"1".repeat(64)), false);
    let diffs = verify(&t, &dir).unwrap_err();
    let d = diff_for(&diffs, "components.com0com.sha256");
    assert_eq!((d.expected.as_str(), d.actual.as_str()), ("0".repeat(64).as_str(), digest.as_str()));
    let h = diff_for(&diffs, "components.com0com.helper.sha256");
    assert_eq!(h.expected, "1".repeat(64));
    assert_eq!(h.actual, sha256_hex(&helper));
}
