//! 0.5.3 覆蓋補測（sw-cli 二）：`wslconf`、`user_path`、`pairing` 邊界與失敗路徑。
//!
//! 每個案例皆以公開函式或命令入口驗證回傳值、差異清單、磁碟內容與替身紀錄，不依賴真實主機狀態。

mod support;

use support::*;
use sw_cli::pairing::{check_pairing, pairing_item, PairingDiff};
use sw_cli::user_path::{
    ensure_user_path, reorder_user_path, restore_path_backup, user_path_record_path, UserPathValue,
};
use sw_cli::wslconf::merge_wsl_conf_systemd;
use sw_proto::pyjson::PyValue;
use sw_proto::release_manifest::parse_manifest;

// ---- wslconf.rs -----------------------------------------------------------------------

#[test]
fn wslconf_malformed_headers_and_options_reset_to_minimal_boot_systemd() {
    let cases = [
        "[boot\nsystemd = false\n",
        "[]\nsystemd = false\n",
        "[DEFAULT]\nnot_an_option\n",
        "[DEFAULT]\na = 1\na = 2\n",
        "[interop]\nno_delimiter_here\n",
        "[interop]\n=missing_key\n",
        "[interop]\n:missing_key\n",
    ];
    for raw in cases {
        assert_eq!(
            merge_wsl_conf_systemd(raw),
            "[boot]\nsystemd = true\n\n",
            "格式錯誤的 wsl.conf 必須安全回退為最小 [boot] systemd=true：{raw:?}"
        );
    }
}

#[test]
fn wslconf_preserves_multiline_default_and_section_continuations_and_colon_delimiter() {
    let raw = "\
[DEFAULT]
  multi: first:part=kept
    second_line

    after_blank
  sibling = ok

[network]
  note = alpha
    beta

    gamma
  other: x=y
";
    let merged = merge_wsl_conf_systemd(raw);
    assert_eq!(
        merged,
        "\
[DEFAULT]
multi = first:part=kept
\tsecond_line
\t
\tafter_blank
sibling = ok

[network]
note = alpha
\tbeta
\t
\tgamma
other = x=y

[boot]
systemd = true

"
    );
}

// ---- user_path.rs ---------------------------------------------------------------------

#[test]
fn restore_path_backup_rejects_invalid_shapes_with_specific_errors() {
    assert_eq!(
        restore_path_backup("[1, 2]").unwrap_err(),
        "PATH 備份不是 JSON 物件"
    );
    assert_eq!(
        restore_path_backup(r#"{"present":"yes"}"#).unwrap_err(),
        "PATH 備份缺少布林 present"
    );
    assert_eq!(
        restore_path_backup(r#"{"present":true,"expandable":false}"#).unwrap_err(),
        "PATH 備份缺少字串 value"
    );
    assert_eq!(
        restore_path_backup(r#"{"present":true,"value":"C:\\bin"}"#).unwrap_err(),
        "PATH 備份缺少布林 expandable"
    );
}

#[test]
fn reorder_user_path_preserves_windows_drive_root_without_stripping_root_backslash() {
    let plan = reorder_user_path(Some(r"C:\;C:\;D:\Tools\"), r"C:\Apps\bin", &[]);
    assert_eq!(plan.value, r"C:\Apps\bin;C:\;D:\Tools\");
    assert!(plan.changed);
    assert!(plan.shadowed.is_empty());

    let drive_bundle = reorder_user_path(Some(r"D:\Tools;C:\"), r"C:\", &[]);
    assert_eq!(drive_bundle.value, r"C:\;D:\Tools");
    assert!(drive_bundle.changed);
}

#[test]
fn ensure_user_path_handles_unclosed_empty_and_unknown_percent_variables() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_current(CURRENT_VERSION, None);
    let initial = UserPathValue {
        value: r"%UNCLOSED_VAR;C:\%%keep%%;%UNKNOWN_TOKEN%;%USERPROFILE%/tools".to_string(),
        expandable: true,
    };
    t.registry().seed_user_path(Some(initial.clone()));
    let tools_dir = t.home().join("tools");
    t.write_file(&tools_dir.join("serialwrap.exe"), b"old-exe");

    let root = t.root();
    let update = t
        .with_cli_ctx(|ctx| ensure_user_path(ctx, &root))
        .expect("ensure_user_path 應成功")
        .expect("應回報已調整 PATH");
    assert!(update.changed);
    assert_eq!(update.shadowed, vec!["%USERPROFILE%/tools".to_string()]);
    assert_eq!(update.record_path, user_path_record_path(&root));

    let backup_text = std::fs::read_to_string(&update.record_path).expect("備份檔應已寫入");
    assert_eq!(
        restore_path_backup(&backup_text).expect("備份應可還原"),
        Some(initial)
    );
    let stored = t
        .registry()
        .current_user_path()
        .expect("HKCU Path 應已更新");
    assert!(stored.expandable, "原本為 REG_EXPAND_SZ 時須保留型別");
    assert!(
        stored.value.starts_with(&format!("{};", root.bin.display())),
        "bundle bin 須移到最前：{}",
        stored.value
    );
    assert!(
        stored.value.contains(r"%UNCLOSED_VAR;C:\%%keep%%;%UNKNOWN_TOKEN%"),
        "未展開或未閉合的 % 語法須原樣保留：{}",
        stored.value
    );
    assert_eq!(t.registry().environment_broadcast_count(), 1);
}

// ---- pairing.rs -----------------------------------------------------------------------

fn write_base_bundle(t: &TestEnv, version: &str) -> (std::path::PathBuf, String) {
    let dir = t.bundle_dir();
    write_complete_bundle(&dir, version, "x86_64-unknown-linux-gnu", false, &[], &[]);
    let raw = std::fs::read_to_string(dir.join("release-manifest.json")).expect("讀 manifest");
    (dir, raw)
}

#[test]
fn check_pairing_reports_rule_cli_daemon_and_digest_mismatches() {
    let t = TestEnv::posix();
    let (dir, raw) = write_base_bundle(&t, "0.5.3");
    let manifest = parse_manifest(&raw).expect("解析 manifest");
    let cli_sha = sw_proto::digest::sha256_hex(&std::fs::read(dir.join("bin/serialwrap")).unwrap());
    let launcher_sha =
        sw_proto::digest::sha256_hex(&std::fs::read(dir.join("bin/serialwrapd")).unwrap());
    let runtime_sha =
        sw_proto::digest::sha256_hex(&std::fs::read(dir.join("py/bin/python3")).unwrap());
    let tree_sha = match &manifest.raw.get("components").unwrap() {
        PyValue::Dict(c) => match c.get("python_cli_delegate").unwrap() {
            PyValue::Dict(d) => match d.get("tree_sha256").unwrap() {
                PyValue::Str(s) => s.clone(),
                _ => panic!("tree_sha256"),
            },
            _ => panic!("python_cli_delegate"),
        },
        _ => panic!("components"),
    };

    // 完全相符的摘要（涵蓋 cli、launcher、runtime、tree_sha256:daemon、tree_sha256:python_cli_delegate、stable_entry）
    let ok_digests = vec![
        ("bin/serialwrap".into(), cli_sha.clone()),
        ("bin/serialwrapd".into(), launcher_sha.clone()),
        ("py/bin/python3".into(), runtime_sha.clone()),
        ("tree_sha256:daemon".into(), tree_sha.clone()),
        ("tree_sha256:python_cli_delegate".into(), tree_sha.clone()),
        ("stable_entry:serialwrap".into(), cli_sha.clone()),
        ("stable_entry:serialwrapd".into(), launcher_sha.clone()),
    ];
    assert!(
        check_pairing(&manifest, "0.5.3", Some("0.5.3"), &ok_digests).is_empty(),
        "全部符合時不應有差異"
    );

    // 不安全相對路徑、摘要不符、未宣告元件、版本不符
    let bad_digests = vec![
        ("../escape".into(), "aa".into()),
        ("bin/serialwrap".into(), "00".repeat(32)),
        ("bin/unknown".into(), "11".repeat(32)),
        ("stable_entry:other".into(), "22".repeat(32)),
    ];
    let diffs = check_pairing(&manifest, "0.5.2", Some("0.5.1"), &bad_digests);
    assert!(diffs.contains(&PairingDiff {
        field: "cli_version".into(),
        expected: "0.5.3".into(),
        actual: "0.5.2".into(),
    }));
    assert!(diffs.contains(&PairingDiff {
        field: "daemon_version".into(),
        expected: "0.5.3".into(),
        actual: "0.5.1".into(),
    }));
    assert!(diffs.contains(&PairingDiff {
        field: "sha256:../escape".into(),
        expected: "bundle-relative path".into(),
        actual: "../escape".into(),
    }));
    assert!(diffs.contains(&PairingDiff {
        field: "sha256:bin/serialwrap".into(),
        expected: cli_sha,
        actual: "00".repeat(32),
    }));
    assert!(diffs.contains(&PairingDiff {
        field: "sha256:bin/unknown".into(),
        expected: "declared component digest".into(),
        actual: "11".repeat(32),
    }));
    assert!(diffs.contains(&PairingDiff {
        field: "stable_entry:other".into(),
        expected: "declared component digest".into(),
        actual: "22".repeat(32),
    }));
}

#[test]
fn check_pairing_and_pairing_item_catch_declared_component_and_rule_mismatches() {
    let t = TestEnv::posix();
    let (dir, raw) = write_base_bundle(&t, "0.5.3");

    // 1) pairing.rule 不是 exact、pairing.cli_version 與 pairing.daemon_version 不等於 bundle_version
    let mut m1 = parse_manifest(&raw).unwrap();
    if let Some(PyValue::Dict(p)) = m1.raw.0.get_mut("pairing") {
        p.insert("rule", PyValue::Str("loose".into()));
        p.insert("cli_version", PyValue::Str("0.4.0".into()));
        p.insert("daemon_version", PyValue::Str("0.4.1".into()));
    }
    let diffs1 = check_pairing(&m1, "0.5.3", Some("0.5.3"), &[]);
    assert!(diffs1.contains(&PairingDiff {
        field: "pairing.rule".into(),
        expected: "exact".into(),
        actual: "loose".into(),
    }));
    assert!(diffs1.contains(&PairingDiff {
        field: "cli_version".into(),
        expected: "0.5.3".into(),
        actual: "0.4.0".into(),
    }));
    assert!(diffs1.contains(&PairingDiff {
        field: "daemon_version".into(),
        expected: "0.5.3".into(),
        actual: "0.4.1".into(),
    }));

    let item1 = pairing_item(&m1, &dir, "0.5.3", Some("0.5.3"));
    assert_eq!(item1.get("ok"), Some(&PyValue::Bool(false)));
    let mismatches1: Vec<&str> = match item1.get("mismatches") {
        Some(PyValue::List(items)) => items
            .iter()
            .filter_map(|v| match v {
                PyValue::Str(s) => Some(s.as_str()),
                _ => None,
            })
            .collect(),
        _ => panic!("mismatches"),
    };
    assert!(mismatches1.contains(&"pairing_rule"), "{mismatches1:?}");
    assert!(mismatches1.contains(&"cli_version"), "{mismatches1:?}");
    assert!(mismatches1.contains(&"daemon_version"), "{mismatches1:?}");

    // 2) components.cli.version / components.daemon.version 與 bundle_version 不符，
    //    以及 profiles_sha256 / supervisor.definition_sha256 格式錯誤
    let mut m2 = parse_manifest(&raw).unwrap();
    if let Some(PyValue::Dict(comps)) = m2.raw.0.get_mut("components") {
        if let Some(PyValue::Dict(cli)) = comps.0.get_mut("cli") {
            cli.insert("version", PyValue::Str("0.4.2".into()));
        }
        if let Some(PyValue::Dict(daemon)) = comps.0.get_mut("daemon") {
            daemon.insert("version", PyValue::Str("0.4.3".into()));
        }
        if let Some(PyValue::Dict(assets)) = comps.0.get_mut("assets") {
            assets.insert("profiles_sha256", PyValue::Str("NOT_HEX".into()));
        }
        if let Some(PyValue::Dict(sup)) = comps.0.get_mut("supervisor") {
            sup.insert("definition_sha256", PyValue::Str("SHORT".into()));
        }
    }
    let diffs2 = check_pairing(&m2, "0.5.3", Some("0.5.3"), &[]);
    assert!(diffs2.contains(&PairingDiff {
        field: "cli_version".into(),
        expected: "0.5.3".into(),
        actual: "0.4.2".into(),
    }));
    assert!(diffs2.contains(&PairingDiff {
        field: "bundle_version".into(),
        expected: "0.5.3".into(),
        actual: "0.4.2".into(),
    }));
    assert!(diffs2.contains(&PairingDiff {
        field: "daemon_version".into(),
        expected: "0.5.3".into(),
        actual: "0.4.3".into(),
    }));
    assert!(diffs2.contains(&PairingDiff {
        field: "bundle_version".into(),
        expected: "0.5.3".into(),
        actual: "0.4.3".into(),
    }));

    let item2 = pairing_item(&m2, &dir, "0.5.3", Some("0.5.3"));
    let detail2 = match item2.get("detail") {
        Some(PyValue::Str(s)) => s.as_str(),
        _ => panic!("detail"),
    };
    assert!(detail2.contains("profiles_sha256_format"), "{detail2}");
    assert!(
        detail2.contains("supervisor_definition_sha256_format"),
        "{detail2}"
    );

    // 3) 非字典中間節點與非字串欄位（涵蓋 value/string 的 None 路徑）
    let mut m3 = parse_manifest(&raw).unwrap();
    m3.raw.insert("pairing", PyValue::Bool(true));
    let diffs3 = check_pairing(&m3, "0.5.3", None, &[]);
    assert!(diffs3.iter().any(|d| d.field == "pairing.rule" && d.actual == "missing"));

    let mut m4 = parse_manifest(&raw).unwrap();
    if let Some(PyValue::Dict(p)) = m4.raw.0.get_mut("pairing") {
        p.insert("rule", PyValue::Bool(false));
    }
    let diffs4 = check_pairing(&m4, "0.5.3", None, &[]);
    assert!(diffs4.iter().any(|d| d.field == "pairing.rule" && d.actual == "missing"));
}

#[test]
fn pairing_item_reports_com0com_mismatch_when_component_dir_is_empty() {
    let t = TestEnv::windows();
    let dir = t.bundle_dir();
    let helper_sha = sw_proto::digest::sha256_hex(b"helper");
    let fake_digest = "a".repeat(64);
    let com0com_json = format!(
        r#"{{"optional":true,"default_selected":false,"requires_elevation":true,"experimental":true,"version":"3.0.0.0","path":"optional/com0com/","sha256":"{fake_digest}","license":"GPL-2.0","license_file":"optional/com0com/LICENSE-GPLv2.txt","source_offer_file":"optional/com0com/SOURCE.md","provenance_file":"optional/com0com/PROVENANCE.json","helper":{{"path":"bin/sw-com0com-helper.exe","sha256":"{helper_sha}"}},"default_pair":["COM20","COM21"]}}"#
    );
    write_complete_bundle(
        &dir,
        CURRENT_VERSION,
        "x86_64-pc-windows-gnu",
        true,
        &[("bin/sw-com0com-helper.exe", b"helper".to_vec())],
        &[("com0com", com0com_json)],
    );
    // 建立空目錄 optional/com0com/（無任何檔案），應使 com0com_component_sha256 回 None 並報 com0com_sha256
    std::fs::create_dir_all(dir.join("optional/com0com")).unwrap();
    let manifest = parse_manifest(&std::fs::read_to_string(dir.join("release-manifest.json")).unwrap()).unwrap();
    let item = pairing_item(&manifest, &dir, CURRENT_VERSION, Some(CURRENT_VERSION));
    assert_eq!(item.get("ok"), Some(&PyValue::Bool(false)));
    let detail = match item.get("detail") {
        Some(PyValue::Str(s)) => s.as_str(),
        _ => "",
    };
    assert!(detail.contains("com0com_sha256"), "{detail}");
    assert!(!detail.contains("com0com_helper_sha256"), "{detail}");
}
