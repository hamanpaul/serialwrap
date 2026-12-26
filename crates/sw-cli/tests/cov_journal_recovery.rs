//! 0.5.3 覆蓋補測（sw-cli 一）：`recover_journal` 對損壞／不一致 journal 的處置。
//!
//! 做法：先以中斷注入留下一份真實的交易 journal，再逐欄改壞並呼叫 `recover_journal`，
//! 斷言復原報告（`ok`、`reason`、`message`、`journal_kept`）與磁碟狀態（journal 位元組、current、服務動作）；
//! 損壞的 journal 必須原樣保留、不得動任何檔案或監管項。

mod support;

use support::*;
use sw_proto::pyjson::{dumps_dict, PyDict, PyValue, DISK_STABLE};

fn crashed() -> TestEnv {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_crash_at("stop_supervisor:before_effect");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137, "中斷注入必須留下交易 journal");
    t
}

fn journal_path(t: &TestEnv) -> std::path::PathBuf {
    t.install_root().join("install-journal.json")
}

fn journal_dict(t: &TestEnv) -> PyDict {
    match t.journal_json().expect("journal 必須存在") {
        PyValue::Dict(d) => d,
        other => panic!("journal 不是物件：{other:?}"),
    }
}

fn put(t: &TestEnv, edit: impl FnOnce(&mut PyDict)) {
    let mut d = journal_dict(t);
    edit(&mut d);
    std::fs::write(journal_path(t), dumps_dict(&d, &DISK_STABLE)).unwrap();
}

fn nested<'a>(d: &'a mut PyDict, path: &[&str]) -> &'a mut PyDict {
    let mut cur = d;
    for key in path {
        cur = match cur.0.get_mut(*key) {
            Some(PyValue::Dict(inner)) => inner,
            other => panic!("路徑 {key} 不是物件：{other:?}"),
        };
    }
    cur
}

fn set(d: &mut PyDict, path: &[&str], key: &str, value: PyValue) {
    nested(d, path).0.insert(key.to_string(), value);
}

fn unset(d: &mut PyDict, path: &[&str], key: &str) {
    nested(d, path).0.shift_remove(key);
}

fn s_(v: &str) -> PyValue {
    PyValue::Str(v.to_string())
}

/// 復原必須失敗、journal 原樣保留、沒有任何副作用。
fn assert_refused(t: &TestEnv, reason: &str, message_part: &str) {
    let before = std::fs::read(journal_path(t)).unwrap();
    let cur = std::fs::read(t.root().current_file).unwrap();
    let report = t.recover().expect("有 journal 必須回報復原結果");
    assert!(!report.ok, "損壞的 journal 不得被當成復原成功：{report:?}");
    assert_eq!(report.error_code, Some("INTERNAL_ERROR"), "{report:?}");
    assert_eq!(report.reason.as_deref(), Some(reason), "{report:?}");
    let message = report.message.clone().unwrap_or_default();
    assert!(message.contains(message_part), "訊息應含「{message_part}」：{message}");
    assert_eq!(std::fs::read(journal_path(t)).unwrap(), before, "journal 必須原樣保留");
    assert_eq!(std::fs::read(t.root().current_file).unwrap(), cur, "不得動 current");
    assert!(t.service().actions().is_empty(), "不得動監管項：{:?}", t.service().actions());
}

#[test]
fn journal_that_is_not_json_is_refused_and_kept() {
    let t = crashed();
    std::fs::write(journal_path(&t), b"not json at all").unwrap();
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("journal_corrupt"));
    assert_eq!(report.from_step, "unknown");
    assert!(report.message.unwrap().contains("Expecting value"), "訊息要帶 JSON 解析錯誤原文");
    assert_eq!(std::fs::read(journal_path(&t)).unwrap(), b"not json at all");
}

#[test]
fn journal_whose_top_level_is_not_an_object_is_refused() {
    let t = crashed();
    std::fs::write(journal_path(&t), b"[1,2,3]").unwrap();
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("journal_corrupt"));
    assert_eq!(report.message.as_deref(), Some("install-journal.json 頂層必須為物件"));
    assert_eq!(std::fs::read(journal_path(&t)).unwrap(), b"[1,2,3]");
}

#[test]
fn unreadable_journal_is_reported_as_corrupt_without_removing_it() {
    let t = crashed().with_fs_fault_read_suffix("install-journal.json");
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("journal_corrupt"));
    assert!(report.message.unwrap().contains("fake read fault"));
    assert!(journal_path(&t).exists(), "讀不到的 journal 不得被刪除");
}

#[test]
fn journal_field_type_and_shape_errors_are_refused_with_the_offending_field() {
    type Edit = fn(&mut PyDict);
    let cases: Vec<(&str, Edit, &str)> = vec![
        ("未知 step", |d| d.insert("step", s_("bogus")), "journal step 不支援：bogus"),
        ("缺 step", |d| { d.0.shift_remove("step"); }, "journal 欄位 step 缺少或非字串"),
        ("缺 op", |d| { d.0.shift_remove("op"); }, "journal 欄位 op 缺少或非字串"),
        ("backup_dir 型別錯", |d| d.insert("backup_dir", PyValue::Bool(true)), "journal 欄位 backup_dir 必須為字串或 null"),
        ("snapshot_sha256 非陣列", |d| d.insert("snapshot_sha256", s_("x")), "snapshot_sha256 必須為陣列或 null"),
        ("snapshot_sha256 項目非陣列", |d| d.insert("snapshot_sha256", PyValue::List(vec![s_("x")])), "snapshot_sha256 每項必須為陣列"),
        ("snapshot_sha256 項目長度錯", |d| d.insert("snapshot_sha256", PyValue::List(vec![PyValue::List(vec![s_("x")])])), "snapshot_sha256 每項必須有 path/hash 兩欄"),
        ("original 非物件", |d| d.insert("original", s_("x")), "original 必須為物件"),
        ("entries 非陣列", |d| set(d, &["original"], "entries", s_("x")), "original.entries 必須為陣列"),
        ("daemon_start 無效", |d| set(d, &["original"], "daemon_start", s_("later")), "original.daemon_start 無效"),
        ("current 型別錯", |d| set(d, &["original"], "current", s_("x")), "original.current 必須為物件或 null"),
        ("daemon 型別錯", |d| set(d, &["original"], "daemon", s_("x")), "original.daemon 必須為物件或 null"),
        ("supervisor.running 缺漏", |d| unset(d, &["original", "supervisor"], "running"), "journal 欄位 running 缺少或非布林"),
        ("config_existed 型別錯", |d| set(d, &["original"], "config_existed", s_("yes")), "journal 欄位 config_existed 必須為布林或 null"),
        ("daemon.attached_paths 非陣列", |d| set(d, &["original", "daemon"], "attached_paths", s_("x")), "daemon.attached_paths 必須為陣列"),
        ("daemon.sessions 非陣列", |d| set(d, &["original", "daemon"], "sessions", s_("x")), "daemon.sessions 必須為陣列"),
        ("daemon.id.known 缺漏", |d| unset(d, &["original", "daemon", "id"], "known"), "journal 欄位 known 缺少或非布林"),
    ];
    for (name, edit, message) in cases {
        let t = crashed();
        put(&t, edit);
        let before = std::fs::read(journal_path(&t)).unwrap();
        let report = t.recover().unwrap_or_else(|| panic!("{name}：必須回報結果"));
        assert!(!report.ok, "{name}：損壞的 journal 不得當成成功");
        assert_eq!(report.reason.as_deref(), Some("journal_corrupt"), "{name}：{report:?}");
        assert_eq!(report.error_code, Some("INTERNAL_ERROR"), "{name}");
        let got = report.message.unwrap_or_default();
        assert!(got.contains(message), "{name}：訊息應含「{message}」，實得「{got}」");
        assert_eq!(std::fs::read(journal_path(&t)).unwrap(), before, "{name}：journal 必須原樣保留");
        assert!(t.service().actions().is_empty(), "{name}：不得動監管項");
    }
}

#[test]
fn journal_entry_and_current_shape_errors_are_refused() {
    type Edit = fn(&mut PyDict);
    let cases: Vec<(&str, Edit, &str)> = vec![
        ("entry kind 不支援", |d| {
            if let Some(PyValue::List(entries)) = nested(d, &["original"]).0.get_mut("entries") {
                if let Some(PyValue::Dict(first)) = entries.first_mut() {
                    first.insert("kind", s_("hardlink"));
                }
            }
        }, "entry kind 不支援：hardlink"),
        ("entry size 超出 u64", |d| {
            if let Some(PyValue::List(entries)) = nested(d, &["original"]).0.get_mut("entries") {
                if let Some(PyValue::Dict(first)) = entries.first_mut() {
                    first.insert("size", PyValue::Int(sw_proto::pyjson::PyInt::Big("99999999999999999999999999999999999999999".into())));
                }
            }
        }, "entry size 必須為非負整數"),
        ("daemon pid 超出範圍", |d| {
            if let Some(PyValue::Dict(daemon)) = nested(d, &["original"]).0.get_mut("daemon") {
                if let Some(PyValue::Dict(id)) = daemon.0.get_mut("id") {
                    if let Some(PyValue::List(tree)) = id.0.get_mut("tree") {
                        if let Some(PyValue::Dict(first)) = tree.first_mut() {
                            first.insert("pid", PyValue::Int(sw_proto::pyjson::PyInt::Big("99999999999999999999999999999999999999999".into())));
                        }
                    }
                }
            }
        }, "daemon pid 無效"),
        ("current.previous 型別錯", |d| {
            set(d, &["original"], "current", PyValue::Dict(PyDict::from_pairs(vec![
                ("bundle_version".into(), s_("0.4.0")),
                ("dir".into(), s_("versions/0.4.0")),
                ("switched_at".into(), s_("")),
                ("previous".into(), s_("x")),
            ])));
        }, "current.previous 必須為物件或 null"),
    ];
    for (name, edit, message) in cases {
        let t = crashed();
        put(&t, edit);
        let report = t.recover().unwrap_or_else(|| panic!("{name}：必須回報結果"));
        assert!(!report.ok, "{name}");
        assert_eq!(report.reason.as_deref(), Some("journal_corrupt"), "{name}：{report:?}");
        let got = report.message.unwrap_or_default();
        assert!(got.contains(message), "{name}：訊息應含「{message}」，實得「{got}」");
    }
}

#[test]
fn journal_past_snapshot_without_original_is_refused() {
    let t = crashed();
    put(&t, |d| { d.0.shift_remove("original"); });
    assert_refused(&t, "journal_corrupt", "snapshot_taken 之後的 journal 缺少 original");
}

#[test]
fn journal_with_relative_config_path_is_refused_before_any_side_effect() {
    let t = crashed();
    put(&t, |d| set(d, &["original"], "config_path", s_("relative/config.yaml")));
    assert_refused(&t, "config_path_unknown", "不是絕對路徑");
}

#[test]
fn journal_with_unknown_config_state_is_refused() {
    let t = crashed();
    put(&t, |d| unset(d, &["original"], "config_existed"));
    assert_refused(&t, "config_state_unknown", "缺少原交易 config 是否存在的狀態");

    let t = crashed();
    put(&t, |d| set(d, &["original"], "config_existed", PyValue::Bool(false)));
    assert_refused(&t, "config_state_unknown", "存在狀態與原始 SHA-256 不一致");
}

#[test]
fn journal_whose_written_config_record_disagrees_with_disk_is_refused() {
    // 目前 config 存在、journal 卻記錄「寫入後不存在」：無法確認 config 的擁有者，保留 journal。
    let t = crashed();
    put(&t, |d| {
        set(d, &["original"], "config_written_existed", PyValue::Bool(false));
        unset(d, &["original"], "config_written_sha256");
        unset(d, &["original"], "config_written_metadata");
    });
    assert_refused(&t, "config_ownership_unknown", "目前 config 存在狀態與交易記錄不一致或 journal 未記錄");
}

#[test]
fn journal_whose_config_permissions_changed_is_refused() {
    let t = crashed();
    let mismatched = match sw_pal::fs_ops::file_metadata_fingerprint(&t.config_path(), false).unwrap() {
        Some(actual) => {
            // 從實值解析出 uid／gid／mode 並翻轉 mode 位元，確保即使測試以 root＋0600 執行也保證不同。
            let field = |name: &str| {
                actual
                    .split(';')
                    .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
                    .expect("POSIX metadata 應含 uid/gid/mode")
            };
            let new_mode = if field("mode") == "0600" { "0644" } else { "0600" };
            format!("uid={};gid={};mode={new_mode}", field("uid"), field("gid"))
        }
        // 非 POSIX 平台實際指紋為 None，寫入有效的 POSIX 指紋使 (None, Some(_)) 判定不符。
        None => "uid=0;gid=0;mode=0600".to_string(),
    };
    put(&t, |d| set(d, &["original"], "config_written_metadata", s_(&mismatched)));
    assert_refused(&t, "config_ownership_unknown", "目前 config owner/group/mode 與交易記錄不一致");
}

#[test]
fn journal_whose_config_permission_record_is_unparsable_is_refused() {
    let t = crashed();
    put(&t, |d| set(d, &["original"], "config_written_metadata", s_("garbage")));
    if sw_pal::fs_ops::file_metadata_fingerprint(&t.config_path(), false).unwrap().is_some() {
        // POSIX 上實際檔案有指紋，但 journal 的 metadata 無法解析為 None：(Some, None) 視為不一致並拒絕。
        assert_refused(&t, "config_ownership_unknown", "目前 config owner/group/mode 與交易記錄不一致");
    } else {
        // 無 POSIX metadata 的平台（Windows）實際與無法解析的紀錄皆為 None：(None, None) 視為相符，可正常復原。
        let report = t.recover().expect("必須回報復原結果");
        assert!(report.ok, "無 POSIX metadata 平台上 (None, None) 應視為相符：{report:?}");
        assert!(!journal_path(&t).exists(), "復原完成後 journal 必須清除");
    }
}

#[test]
fn journal_whose_config_content_changed_is_refused() {
    let t = crashed();
    std::fs::write(t.config_path(), "supervision_mode: on-demand\n# 被別人改過\n").unwrap();
    assert_refused(&t, "config_ownership_unknown", "目前 config 內容與交易記錄不一致");
}

#[test]
fn journal_recorded_for_another_config_path_is_refused() {
    let t = crashed();
    let other = t.home().join("other-config.yaml").to_string_lossy().into_owned();
    put(&t, |d| set(d, &["original"], "config_path", s_(&other)));
    assert_refused(&t, "config_path_mismatch", "路徑與交易 journal 不一致");
}

#[test]
fn legacy_journal_without_written_config_flag_still_recovers() {
    // 舊版 journal 沒有 config_written_existed：由 config_written_sha256 推得「曾存在」，仍可復原。
    let t = crashed();
    put(&t, |d| unset(d, &["original"], "config_written_existed"));
    let report = t.recover().expect("必須回報結果");
    assert!(report.ok, "舊格式 journal 必須可復原：{report:?}");
    assert!(!journal_path(&t).exists(), "復原完成後 journal 必須清除");
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
}
