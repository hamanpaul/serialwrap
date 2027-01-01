//! issue 486：`setup --rollback` 與升級失敗還原須一併還原 wrapper 與 skill（紅燈測試）。

mod support;

use std::path::{Path, PathBuf};

use support::*;

const OLD_VERSION: &str = "0.4.0";
const WRAPPERS: [(&str, &str); 3] = [
    ("serialwrap-minicom", "tools/minicom_router.sh"),
    ("serialwrap-minicom-broker", "tools/minicom-broker.sh"),
    ("serialwrap-minicom-raw", "tools/minicom-raw.sh"),
];
const SKILLS: [&str; 2] = ["SKILL.md", "SKILL_WINDOWS.md"];

fn health_status(pid: u32, version: &str) -> String {
    format!(r#"{{"ok":true,"pid":{pid},"version":"{version}","wal":{{"healthy":true}}}}"#)
}

fn old_wrapper(name: &str) -> Vec<u8> {
    format!("#!/bin/sh\n# old wrapper {name}\n").into_bytes()
}

fn old_skill(name: &str) -> Vec<u8> {
    format!("old skill {name}\n").into_bytes()
}

fn wrapper_path(t: &TestEnv, name: &str) -> PathBuf {
    t.home().join(".local/bin").join(name)
}

fn skill_dir(t: &TestEnv) -> PathBuf {
    t.home().join(".local/share/serialwrap/skill")
}

fn skill_link(t: &TestEnv) -> PathBuf {
    t.home().join(".agents/skills/serialwrap")
}

fn embedded_tool(rel: &str) -> &'static [u8] {
    sw_cli::assets::TOOL_ASSETS.iter().find(|asset| asset.rel == rel).unwrap().bytes
}

fn embedded_skill(name: &str) -> &'static [u8] {
    let rel = format!("skill/{name}");
    sw_cli::assets::SKILL_ASSETS.iter().find(|asset| asset.rel == rel).unwrap().bytes
}

fn endpoint(t: &TestEnv, windows: bool) -> String {
    if windows { TestEnv::win_endpoint().to_string() } else { t.default_socket() }
}

/// 舊版（0.4.0）已安裝、尚未升級；`new_version` 為升級後 daemon 回報的版本。
fn upgrade_env(windows: bool, new_version: &str) -> TestEnv {
    if windows {
        TestEnv::windows()
            .with_install_root()
            .with_installed(OLD_VERSION)
            .with_current(OLD_VERSION, None)
            .with_bundle(CURRENT_VERSION)
            .with_supervisor_state("windows-task", true, true)
            .with_idle_daemon(TestEnv::win_endpoint(), 4242)
            .with_new_daemon_reporting_version(new_version)
    } else {
        TestEnv::posix()
            .with_install_root()
            .with_installed(OLD_VERSION)
            .with_current(OLD_VERSION, None)
            .with_bundle(CURRENT_VERSION)
            .with_systemd(true)
            .with_var("USER", "alice")
            .with_supervisor_state("systemd-user", true, true)
            .with_idle_daemon_default(4242)
            .with_new_daemon_reporting_version(new_version)
    }
}

fn write_old_assets(t: &TestEnv, with_wrappers: bool) {
    if with_wrappers {
        for (name, _) in WRAPPERS {
            t.write_file(&wrapper_path(t, name), &old_wrapper(name));
        }
    }
    for name in SKILLS {
        t.write_file(&skill_dir(t).join(name), &old_skill(name));
    }
    // 舊版的 setup 也建立過 skill 連結（沒有權限時是整份複製）。
    std::fs::create_dir_all(skill_link(t).parent().unwrap()).unwrap();
    t.platform().fs.symlink_or_copy_dir(&skill_link(t), &skill_dir(t)).unwrap();
}

/// 一個位置的完整內容：連結目標，或目錄內每個檔案。
fn snapshot(path: &Path) -> Vec<(String, Vec<u8>)> {
    if path.is_symlink() {
        return vec![("->".into(), std::fs::read_link(path).unwrap().to_string_lossy().into_owned().into_bytes())];
    }
    let Ok(entries) = std::fs::read_dir(path) else { return Vec::new() };
    let mut found: Vec<_> = entries.map(|entry| entry.unwrap().path()).map(|file| (file.file_name().unwrap().to_string_lossy().into_owned(), read(&file))).collect();
    found.sort();
    found
}

/// 使用者自己放在 skill 連結位置的東西。
#[derive(Clone, Copy, Debug)]
enum Own {
    Nothing,
    Directory,
    Link,
}

const OWN: [Own; 3] = [Own::Nothing, Own::Directory, Own::Link];

fn put_own(t: &TestEnv, own: Own) {
    let link = skill_link(t);
    t.platform().fs.remove_tree(&link).unwrap();
    match own {
        Own::Nothing => {}
        Own::Directory => {
            t.write_file(&link.join(SKILLS[0]), b"my own skill\n");
            t.write_file(&link.join("notes.md"), b"my notes\n");
        }
        Own::Link => {
            let mine = t.home().join("my-skill");
            t.write_file(&mine.join(SKILLS[0]), b"my own skill\n");
            t.platform().fs.symlink_or_copy_dir(&link, &mine).unwrap();
        }
    }
}

fn upgrade(t: &TestEnv) {
    let (rc, out, err) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "升級失敗：{out}\n{err}");
}

fn rollback(t: &TestEnv, windows: bool) -> (i32, String, String) {
    t.rpc().respond_after_relaunch(
        &endpoint(t, windows),
        "health.status",
        &health_status(5353, OLD_VERSION),
    );
    t.run(&["setup", "--rollback"])
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|error| panic!("讀取 {} 失敗：{error}", path.display()))
}

/// 退回時確實設定權限（只看 `since` 之後的寫入記錄），而且檔案實際為 0755；沒有 POSIX 權限的平台取不到指紋，不檢查。
fn assert_set_mode_after(t: &TestEnv, since: usize, path: &Path) {
    let expected = format!("set_mode:{}", path.display());
    assert!(
        t.fs_mutations()[since..].iter().any(|item| *item == expected),
        "退回後須對 {} 設定權限 0755",
        path.display()
    );
    if let Some(fingerprint) = sw_pal::fs_ops::file_metadata_fingerprint(path, false).unwrap() {
        assert!(fingerprint.contains(";mode=0755;"), "{} 的權限應為 0755：{fingerprint}", path.display());
    }
}

#[test]
fn i486_rollback_restores_wrappers_and_skill() {
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    upgrade(&t);
    for (name, rel) in WRAPPERS {
        assert_eq!(read(&wrapper_path(&t, name)), embedded_tool(rel), "升級後 wrapper 應為新內容");
    }
    for name in SKILLS {
        assert_eq!(read(&skill_dir(&t).join(name)), embedded_skill(name), "升級後 skill 應為新內容");
    }
    let since = t.fs_mutations().len();
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    for (name, _) in WRAPPERS {
        let path = wrapper_path(&t, name);
        assert_eq!(read(&path), old_wrapper(name), "{name} 退回後應為舊內容");
        assert_set_mode_after(&t, since, &path);
    }
    for name in SKILLS {
        assert_eq!(read(&skill_dir(&t).join(name)), old_skill(name), "{name} 退回後應為舊內容");
        assert_eq!(read(&skill_link(&t).join(name)), old_skill(name), "經 skill 連結讀到的 {name} 應為舊內容");
    }
}

#[test]
fn i486_rollback_restores_skill_on_windows() {
    let t = upgrade_env(true, CURRENT_VERSION);
    write_old_assets(&t, false);
    upgrade(&t);
    for name in SKILLS {
        assert_eq!(read(&skill_dir(&t).join(name)), embedded_skill(name), "升級後 skill 應為新內容");
        assert_eq!(read(&skill_link(&t).join(name)), embedded_skill(name), "升級後 skill 連結應為新內容");
    }
    for (name, _) in WRAPPERS {
        assert!(!wrapper_path(&t, name).exists(), "Windows 不寫 wrapper");
    }
    let (rc, out, err) = rollback(&t, true);
    assert_eq!(rc, 0, "{out}\n{err}");
    for name in SKILLS {
        assert_eq!(read(&skill_dir(&t).join(name)), old_skill(name), "{name} 退回後應為舊內容");
        assert_eq!(read(&skill_link(&t).join(name)), old_skill(name), "skill 連結或複製目錄的 {name} 應為舊內容");
    }
    for (name, _) in WRAPPERS {
        assert!(!wrapper_path(&t, name).exists(), "Windows 退回後仍不得產生 wrapper");
    }
}

#[test]
fn i486_asset_absent_before_upgrade() {
    const MISSING: &str = "serialwrap-minicom-raw";
    // 情境一：升級後未改動，退回後移除。
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    std::fs::remove_file(wrapper_path(&t, MISSING)).unwrap();
    upgrade(&t);
    assert_eq!(read(&wrapper_path(&t, MISSING)), embedded_tool("tools/minicom-raw.sh"));
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert!(!wrapper_path(&t, MISSING).exists(), "升級前不存在且未被改動的 wrapper 退回後應被移除");
    for (name, _) in WRAPPERS.iter().filter(|(name, _)| *name != MISSING) {
        assert_eq!(read(&wrapper_path(&t, name)), old_wrapper(name));
    }

    // 情境二：升級後使用者改過內容，退回後保留。
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    std::fs::remove_file(wrapper_path(&t, MISSING)).unwrap();
    upgrade(&t);
    let mine = b"#!/bin/sh\n# user edited\n";
    t.write_file(&wrapper_path(&t, MISSING), mine);
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert_eq!(read(&wrapper_path(&t, MISSING)), mine, "使用者改過的 wrapper 退回後必須保留");
}

/// 升級後使用者改過的檔案（升級前就存在）：退回後保留改過的內容並說明，沒改過的照樣換回舊版。
#[test]
fn i486_files_edited_after_the_upgrade_are_kept() {
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    upgrade(&t);
    let mine = b"edited after the upgrade\n";
    let edited = [wrapper_path(&t, WRAPPERS[0].0), skill_dir(&t).join(SKILLS[0])];
    for path in &edited {
        t.write_file(path, mine);
    }
    let since = t.fs_mutations().len();
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    for path in &edited {
        assert_eq!(read(path), mine, "{} 應保留使用者改過的內容", path.display());
        let shown = |text: &str| text.replace('\\', "/");
        assert!(shown(&err).contains(&shown(&path.display().to_string())), "stderr 應說明保留的檔案：{err}");
        let touched = t.fs_mutations()[since..].iter().filter(|item| item.ends_with(&format!(":{}", path.display()))).count();
        assert_eq!(touched, 0, "{} 不得重寫或改權限", path.display());
    }
    for (name, _) in &WRAPPERS[1..] {
        assert_eq!(read(&wrapper_path(&t, name)), old_wrapper(name));
    }
    assert_eq!(read(&skill_dir(&t).join(SKILLS[1])), old_skill(SKILLS[1]));
}

#[test]
fn i486_profile_rule_unchanged() {
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    let profile = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(&profile, b"profiles:\n  renamed-prpl:\n    platform: prpl\n    prompt_regex: x\n");
    upgrade(&t);
    let migrated = read(&profile);
    assert!(
        migrated.windows(b"timeout_recovery_keys: [CTRL_C]".len()).any(|part| part == b"timeout_recovery_keys: [CTRL_C]"),
        "升級應已遷移 profile"
    );
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert_eq!(read(&profile), migrated, "退回後已遷移的 profile 必須逐位元組不變（issue 290）");
}

#[test]
fn i486_backup_without_assets_record() {
    // 歷史備份（由 with_current 建立）沒有 assets.json。
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed(OLD_VERSION)
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some(OLD_VERSION))
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(OLD_VERSION);
    t.with_previous_backup_mode("systemd-user");
    let current = t.root().current_file;
    let backup = t.backup_dir_of(&json(&String::from_utf8(read(&current)).unwrap()));
    assert!(!backup.join("assets.json").exists());
    for (name, rel) in WRAPPERS {
        t.write_file(&wrapper_path(&t, name), embedded_tool(rel));
    }
    for name in SKILLS {
        t.write_file(&skill_dir(&t).join(name), embedded_skill(name));
    }
    let mine = b"#!/bin/sh\n# user edited\n";
    t.write_file(&wrapper_path(&t, WRAPPERS[0].0), mine);
    let (rc, out, err) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert_eq!(read(&wrapper_path(&t, WRAPPERS[0].0)), mine, "使用者改過的內容也要維持");
    for (name, rel) in &WRAPPERS[1..] {
        assert_eq!(read(&wrapper_path(&t, name)), embedded_tool(rel), "{name} 應維持目前內容");
    }
    for name in SKILLS {
        assert_eq!(read(&skill_dir(&t).join(name)), embedded_skill(name), "{name} 應維持目前內容");
    }
    let notes = err.lines().filter(|line| line.contains("assets.json")).count();
    assert_eq!(notes, 1, "stderr 應有且僅有一行 assets.json 說明：{err}");
}

/// 改寫目前備份的 assets.json，並更新 manifest 內的雜湊。
fn edit_record(t: &TestEnv, edit: impl FnOnce(&str) -> String) {
    let backup = backup_dir(t);
    let (record_path, manifest_path) = (backup.join("assets.json"), backup.join("manifest.json"));
    let record = String::from_utf8(read(&record_path)).unwrap();
    let edited = edit(&record);
    assert_ne!(edited, record, "前提：有改到");
    let manifest = String::from_utf8(read(&manifest_path)).unwrap();
    let hash = |text: &str| sw_proto::digest::sha256_hex(text.as_bytes());
    assert!(manifest.contains(&hash(&record)), "manifest 應含 assets.json 的雜湊");
    std::fs::write(&record_path, &edited).unwrap();
    std::fs::write(&manifest_path, manifest.replace(&hash(&record), &hash(&edited))).unwrap();
}

/// 備份由別的版本建立、多了本版不認得的檔案：略過並說明，其餘照常還原。
#[test]
fn i486_unknown_backup_entry_is_skipped() {
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    upgrade(&t);
    edit_record(&t, |record| {
        let at = record.find('[').expect("assets.json 應有 items 清單") + 1;
        format!("{}{{\"id\":\"wrapper/from-other-version\",\"present\":true}},{}", &record[..at], &record[at..])
    });
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert!(err.contains("wrapper/from-other-version"), "stderr 應說明略過的檔案：{err}");
    for (name, _) in WRAPPERS {
        assert_eq!(read(&wrapper_path(&t, name)), old_wrapper(name), "{name} 仍應還原");
    }
}

#[test]
fn i486_failed_update_restores_assets() {
    // 新 daemon 回報錯誤版本，升級在資產寫完之後失敗並自動還原。
    let t = upgrade_env(false, OLD_VERSION).with_restart_on_failure();
    write_old_assets(&t, true);
    let (rc, out, err) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}\n{err}");
    assert_eq!(json(&out)["update"]["reverted"], true, "{out}");
    for (name, _) in WRAPPERS {
        assert_eq!(read(&wrapper_path(&t, name)), old_wrapper(name), "{name} 自動還原後應為升級前內容");
    }
    for name in SKILLS {
        assert_eq!(read(&skill_dir(&t).join(name)), old_skill(name), "{name} 自動還原後應為升級前內容");
        assert_eq!(read(&skill_link(&t).join(name)), old_skill(name));
    }
}

#[test]
fn i486_restore_failure_is_reported() {
    const FAILING: &str = "serialwrap-minicom-raw";
    // 升級寫一次，第二次（退回時自備份換回）起注入寫入失敗。
    let t = upgrade_env(false, CURRENT_VERSION)
        .with_fs_fault_write_suffix_after(&format!(".local/bin/{FAILING}"), 1);
    write_old_assets(&t, true);
    upgrade(&t);
    let (rc, out, err) = rollback(&t, false);
    assert_ne!(rc, 0, "還原失敗不得回報成功：{out}\n{err}");
    let j = json(&out);
    assert_eq!(j["rollback"]["ok"], false, "{out}");
    assert_eq!(j["rollback"]["reason"], "asset_materialization_failed", "{out}");
    assert!(t.fs_write_fault_hits() >= 1, "注入的寫入失敗必須被觸發");
    for (name, rel) in WRAPPERS {
        assert_eq!(read(&wrapper_path(&t, name)), embedded_tool(rel), "{name} 應為退回前（新版）內容");
    }
    for name in SKILLS {
        assert_eq!(read(&skill_dir(&t).join(name)), embedded_skill(name), "{name} 應為退回前（新版）內容");
    }
    let current = sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap();
    assert_eq!(current.bundle_version, CURRENT_VERSION, "目前版本仍應是退回前的版本");
}

/// 由別的版本的 CLI 執行退回：判斷依備份記下的雜湊，不是這支 CLI 的內嵌內容；沒改過的檔案照樣換回舊版。
#[test]
fn i486_rollback_by_another_cli_version() {
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    upgrade(&t);
    let (name, rel) = WRAPPERS[0];
    let theirs = b"#!/bin/sh\n# installed by another version\n";
    let hash = sw_proto::digest::sha256_hex;
    edit_record(&t, |record| record.replace(&hash(embedded_tool(rel)), &hash(theirs)));
    t.write_file(&wrapper_path(&t, name), theirs);
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert_eq!(read(&wrapper_path(&t, name)), old_wrapper(name));
    assert!(!err.contains("保留升級後改過的檔案"), "{err}");
}

/// 退回之後再退回一次（回到新版）：沒改過的檔案換成新版內容，第一次退回時保留的修改仍在。
#[test]
fn i486_rolling_back_twice_returns_to_the_new_files() {
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    upgrade(&t);
    let mine = b"edited after the upgrade\n";
    t.write_file(&wrapper_path(&t, WRAPPERS[0].0), mine);
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    t.rpc().respond_after_relaunch(&endpoint(&t, false), "health.status", &health_status(5454, CURRENT_VERSION));
    let (rc, out, err) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert_eq!(read(&wrapper_path(&t, WRAPPERS[0].0)), mine);
    for (name, rel) in &WRAPPERS[1..] {
        assert_eq!(read(&wrapper_path(&t, name)), embedded_tool(rel), "{name} 應回到新版");
    }
    for name in SKILLS {
        assert_eq!(read(&skill_dir(&t).join(name)), embedded_skill(name), "{name} 應回到新版");
    }
}

/// 退回失敗後的自動還原：動手前（升級後被刪掉）不存在的檔案，不得留下退回寫的那一份。
#[test]
fn i486_failed_rollback_removes_what_it_created() {
    // 第三個 wrapper 升級時寫得進去，退回時寫入失敗；第一個在它之前已寫好。
    let t = upgrade_env(false, CURRENT_VERSION).with_fs_fault_write_suffix_after(&format!(".local/bin/{}", WRAPPERS[2].0), 1);
    write_old_assets(&t, true);
    upgrade(&t);
    let gone = wrapper_path(&t, WRAPPERS[0].0);
    std::fs::remove_file(&gone).unwrap();
    let since = t.fs_mutations().len();
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 2, "{out}\n{err}");
    let written = format!("write_file:{}", gone.display());
    assert!(t.fs_mutations()[since..].iter().any(|item| *item == written), "前提：退回寫過這個檔案");
    assert!(!gone.exists(), "還原後應回到動手前（不存在）：{err}");
    for (name, rel) in &WRAPPERS[1..] {
        assert_eq!(read(&wrapper_path(&t, name)), embedded_tool(rel), "{name} 應為退回前的內容");
    }
}

/// 升級寫到一半失敗（磁碟寫滿）：自動還原後不得留下殘檔，不論升級前有沒有這個檔案。
#[test]
fn i486_partial_write_leaves_nothing_behind() {
    let (name, _) = WRAPPERS[2];
    for existed in [false, true] {
        let t = upgrade_env(false, OLD_VERSION).with_restart_on_failure();
        write_old_assets(&t, true);
        if !existed {
            std::fs::remove_file(wrapper_path(&t, name)).unwrap();
        }
        let t = t.with_fs_next_write_halfway(&format!(".local/bin/{name}"));
        let (rc, out, err) = t.run_from_bundle(&["setup"]);
        assert_eq!(rc, 2, "{out}\n{err}");
        assert_eq!(json(&out)["update"]["reverted"], true, "{out}\n{err}");
        assert!(t.fs_write_fault_hits() >= 1, "前提：寫到一半失敗");
        if existed {
            assert_eq!(read(&wrapper_path(&t, name)), old_wrapper(name));
        } else {
            assert!(!wrapper_path(&t, name).exists(), "不得留下殘檔");
        }
    }
}

/// wrapper 不能寫（例如曾用 sudo 安裝）或路徑是目錄：升級失敗，但自動還原要完成並重新啟動 daemon，不能卡在這個檔案。
#[test]
fn i486_unusable_wrapper_does_not_block_the_revert() {
    let (name, _) = WRAPPERS[0];
    for directory in [false, true] {
        let t = upgrade_env(false, OLD_VERSION).with_restart_on_failure();
        write_old_assets(&t, true);
        let path = wrapper_path(&t, name);
        if directory {
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
        let t = t.with_fs_fault_write_suffix(&format!(".local/bin/{name}"));
        let (rc, out, err) = t.run_from_bundle(&["setup"]);
        assert_eq!(rc, 2, "{out}\n{err}");
        let report = &json(&out)["update"];
        assert_eq!(report["reverted"], true, "directory={directory}：{out}\n{err}");
        assert_ne!(report["revert_pending"], true, "directory={directory}：{out}");
        assert!(!t.fs_mutations().iter().any(|item| *item == format!("set_mode:{}", path.display())), "內容沒變就不改權限");
        for (other, _) in &WRAPPERS[1..] {
            assert_eq!(read(&wrapper_path(&t, other)), old_wrapper(other));
        }
        if directory {
            assert!(path.is_dir(), "不得動使用者的目錄");
        }
    }
}

/// skill 連結是複製的目錄時，使用者改的是 agent 實際讀的那一份：退回要保留，不得被重建的複製蓋掉。
#[test]
fn i486_edited_skill_copy_is_kept() {
    let t = upgrade_env(true, CURRENT_VERSION).with_dir_links_copied();
    write_old_assets(&t, false);
    upgrade(&t);
    let copy = skill_link(&t).join(SKILLS[0]);
    assert!(!skill_link(&t).is_symlink() && copy.is_file(), "前提：連結是複製的目錄");
    let mine = b"edited in the agent directory\n";
    t.write_file(&copy, mine);
    let (rc, out, err) = rollback(&t, true);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert_eq!(read(&copy), mine);
    assert!(err.contains("保留升級後改過的檔案"), "{err}");
    assert_eq!(read(&skill_link(&t).join(SKILLS[1])), old_skill(SKILLS[1]), "沒改過的照樣換回舊版");
}

/// 退回時 wrapper 的路徑已換成目錄（讀不到）：說明並略過，其餘照常退回。
#[test]
fn i486_unreadable_wrapper_is_skipped_on_rollback() {
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    upgrade(&t);
    let path = wrapper_path(&t, WRAPPERS[0].0);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert!(path.is_dir() && err.contains(WRAPPERS[0].0), "{err}");
    for (name, _) in &WRAPPERS[1..] {
        assert_eq!(read(&wrapper_path(&t, name)), old_wrapper(name));
    }
}

/// 每一列都跑完再一次回報，不在第一列就停。
fn all_rows<T: std::fmt::Debug>(rows: impl IntoIterator<Item = T>, check: impl Fn(&T) -> Result<(), String>) {
    let failed: Vec<_> = rows.into_iter().filter_map(|row| check(&row).err().map(|why| format!("{row:?}：{why}"))).collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

fn show(files: &[(String, Vec<u8>)]) -> String {
    files.iter().map(|(name, bytes)| format!("{name}={:?}", String::from_utf8_lossy(bytes).chars().take(40).collect::<String>())).collect::<Vec<_>>().join(", ")
}

fn same(what: &str, now: &[(String, Vec<u8>)], before: &[(String, Vec<u8>)]) -> Result<(), String> {
    if now == before { Ok(()) } else { Err(format!("{what} 不同：現在 [{}]，原本 [{}]", show(now), show(before))) }
}

/// 還沒寫任何 wrapper 或 skill 就失敗：自動還原不得動這些檔案，也不得動使用者自己放的 skill 目錄或連結。
#[test]
fn i486_early_failure_leaves_assets_untouched() {
    all_rows(OWN, |own| {
        let t = upgrade_env(false, OLD_VERSION).with_restart_on_failure().with_fs_next_write_halfway("profiles/default.yaml");
        write_old_assets(&t, true);
        put_own(&t, *own);
        let before = (snapshot(&skill_link(&t)), snapshot(&skill_dir(&t)));
        let since = t.fs_mutations().len();
        let (rc, out, err) = t.run_from_bundle(&["setup"]);
        assert_eq!(rc, 2, "{own:?}：{out}\n{err}");
        assert!(t.fs_write_fault_hits() >= 1, "前提：profile 寫入失敗");
        assert_eq!(json(&out)["update"]["reverted"], true, "{own:?}：{out}\n{err}");
        let writes = t.fs_mutations()[since..].to_vec();
        same("agent 位置", &snapshot(&skill_link(&t)), &before.0)?;
        same("data 目錄", &snapshot(&skill_dir(&t)), &before.1)?;
        let paths = [t.home().join(".local/bin"), skill_dir(&t), skill_link(&t)];
        let touched: Vec<_> = writes.into_iter().filter(|item| {
            let path = item.split_once(':').map_or("", |(_, path)| path);
            paths.iter().any(|dir| Path::new(path).starts_with(dir))
        }).collect();
        if touched.is_empty() { Ok(()) } else { Err(format!("沒有改過的檔案不得重寫 {touched:?}")) }
    });
}

/// wrapper 與 skill 都寫完之後才失敗：skill 位置回到動手前的樣子，包含使用者自己放的其他檔案。
#[test]
fn i486_late_failure_puts_the_users_skill_back() {
    all_rows(OWN, |own| {
        let t = upgrade_env(false, OLD_VERSION).with_restart_on_failure();
        write_old_assets(&t, true);
        put_own(&t, *own);
        let before = (snapshot(&skill_link(&t)), snapshot(&skill_dir(&t)));
        let (rc, out, err) = t.run_from_bundle(&["setup"]);
        assert_eq!(rc, 2, "{own:?}：{out}\n{err}");
        assert_eq!(json(&out)["update"]["reverted"], true, "{own:?}：{out}\n{err}");
        let wrote = |item: &String| item.split_once(':').is_some_and(|(what, path)| what == "write_file" && Path::new(path) == skill_dir(&t).join(SKILLS[0]));
        assert!(t.fs_mutations().iter().any(wrote), "前提：寫過 skill");
        same("agent 位置", &snapshot(&skill_link(&t)), &before.0)?;
        same("data 目錄", &snapshot(&skill_dir(&t)), &before.1)
    });
}

/// 換掉連結時做到一半（舊的刪了、新的沒建成）就失敗：一樣回到動手前的樣子。
#[test]
fn i486_failure_while_relinking_puts_the_users_skill_back() {
    all_rows(OWN, |own| {
        let t = upgrade_env(false, OLD_VERSION).with_restart_on_failure();
        write_old_assets(&t, true);
        put_own(&t, *own);
        let before = (snapshot(&skill_link(&t)), snapshot(&skill_dir(&t)));
        let t = t.with_next_dir_link_failing();
        let (rc, out, err) = t.run_from_bundle(&["setup"]);
        assert_eq!(rc, 2, "{own:?}：{out}\n{err}");
        assert!(out.contains("建立 skill link"), "前提：建立連結失敗：{out}");
        assert_eq!(json(&out)["update"]["reverted"], true, "{own:?}：{out}\n{err}");
        same("agent 位置", &snapshot(&skill_link(&t)), &before.0)?;
        same("data 目錄", &snapshot(&skill_dir(&t)), &before.1)
    });
}

/// 升級成功會換掉使用者自己放的東西（1.0.0 起就是如此）；退回時換回來。
#[test]
fn i486_rollback_returns_the_users_own_skill() {
    all_rows(OWN, |own| {
        let t = upgrade_env(false, CURRENT_VERSION);
        write_old_assets(&t, true);
        put_own(&t, *own);
        let before = (snapshot(&skill_link(&t)), snapshot(&skill_dir(&t)));
        upgrade(&t);
        assert_eq!(read(&skill_link(&t).join(SKILLS[0])), embedded_skill(SKILLS[0]), "前提：已換成新版");
        let (rc, out, err) = rollback(&t, false);
        assert_eq!(rc, 0, "{own:?}：{out}\n{err}");
        same("agent 位置", &snapshot(&skill_link(&t)), &before.0)?;
        same("data 目錄", &snapshot(&skill_dir(&t)), &before.1)
    });
}

/// 升級後使用者把 skill 位置換成自己的：退回時不動它並說明，data 目錄照樣退回。
#[test]
fn i486_skill_location_replaced_after_the_upgrade_is_kept() {
    // 升級前的樣子：None 是舊版 setup 建立的連結。原本是目錄時逐檔比對，由複製模式的測試涵蓋。
    let rows = [
        (None, Own::Directory),
        (None, Own::Link),
        (Some(Own::Nothing), Own::Directory),
        (Some(Own::Nothing), Own::Link),
        (Some(Own::Link), Own::Directory),
    ];
    all_rows(rows, |(original, own)| {
        let t = upgrade_env(false, CURRENT_VERSION);
        write_old_assets(&t, true);
        if let Some(original) = original {
            put_own(&t, *original);
        }
        upgrade(&t);
        put_own(&t, *own);
        t.write_file(&skill_link(&t).join("after.md"), b"written after the upgrade\n");
        let mine = snapshot(&skill_link(&t));
        let (rc, out, err) = rollback(&t, false);
        assert_eq!(rc, 0, "{out}\n{err}");
        same("agent 位置", &snapshot(&skill_link(&t)), &mine)?;
        if !err.replace('\\', "/").contains(".agents/skills/serialwrap") {
            return Err(format!("沒有說明保留了什麼：{err}"));
        }
        assert_eq!(read(&skill_dir(&t).join(SKILLS[0])), old_skill(SKILLS[0]), "data 目錄照樣退回");
        Ok(())
    });
}

/// 沒有連結權限時 skill 有兩份。兩份各改了什麼 × 升級成功後退回或升級失敗：各自換回，不互相覆蓋。
#[test]
fn i486_both_skill_copies_are_restored_separately() {
    let data: fn(&TestEnv) -> PathBuf = skill_dir;
    let agent: fn(&TestEnv) -> PathBuf = skill_link;
    let edits = [("只改 data", vec![data]), ("只改 agent", vec![agent]), ("兩份都改", vec![data, agent])];
    let rows = edits.into_iter().flat_map(|(name, dirs)| {
        [false, true].into_iter().flat_map(move |fails| { let dirs = dirs.clone(); [false, true].map(move |notes| (name, dirs.clone(), fails, notes)) })
    });
    all_rows(rows.map(|(name, dirs, fails, notes)| Row { name, dirs, fails, notes }), |row| {
        let t = upgrade_env(true, if row.fails { OLD_VERSION } else { CURRENT_VERSION }).with_dir_links_copied();
        let t = if row.fails { t.with_restart_on_failure() } else { t };
        write_old_assets(&t, false);
        assert!(!skill_link(&t).is_symlink(), "前提：連結是複製的目錄");
        for dir in &row.dirs {
            let dir = dir(&t);
            t.write_file(&dir.join(SKILLS[0]), format!("edited in {}\n", dir.display()).as_bytes());
        }
        if row.notes {
            t.write_file(&skill_link(&t).join("notes.md"), b"my notes\n");
        }
        let before = (snapshot(&skill_link(&t)), snapshot(&skill_dir(&t)));
        let (rc, out, err) = t.run_from_bundle(&["setup"]);
        assert_eq!(rc, if row.fails { 2 } else { 0 }, "{out}\n{err}");
        if !row.fails {
            assert_eq!(read(&skill_link(&t).join(SKILLS[0])), embedded_skill(SKILLS[0]), "前提：已換成新版");
            let (rc, out, err) = rollback(&t, true);
            assert_eq!(rc, 0, "{out}\n{err}");
        }
        same("agent 位置", &snapshot(&skill_link(&t)), &before.0)?;
        same("data 目錄", &snapshot(&skill_dir(&t)), &before.1)
    });
}

struct Row {
    name: &'static str,
    dirs: Vec<fn(&TestEnv) -> PathBuf>,
    fails: bool,
    notes: bool,
}

impl std::fmt::Debug for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}，升級{}{}", self.name, if self.fails { "失敗" } else { "成功後退回" }, if self.notes { "，agent 目錄另有使用者的檔" } else { "" })
    }
}

/// 升級後兩份都改過、退回又失敗：兩份都回到退回前的樣子。
#[test]
fn i486_failed_rollback_keeps_edits_in_both_copies() {
    let t = upgrade_env(true, CURRENT_VERSION).with_dir_links_copied();
    write_old_assets(&t, false);
    upgrade(&t);
    t.write_file(&skill_dir(&t).join(SKILLS[0]), b"edited in the data directory\n");
    t.write_file(&skill_link(&t).join(SKILLS[0]), b"edited in the agent directory\n");
    let before = (snapshot(&skill_link(&t)), snapshot(&skill_dir(&t)));
    let t = t.with_fs_next_write_halfway(&format!("serialwrap/skill/{}", SKILLS[1]));
    let (rc, out, err) = rollback(&t, true);
    assert_eq!(rc, 2, "{out}\n{err}");
    assert!(t.fs_write_fault_hits() >= 1, "前提：寫入失敗");
    let checks = [same("agent 位置", &snapshot(&skill_link(&t)), &before.0), same("data 目錄", &snapshot(&skill_dir(&t)), &before.1)];
    let failed: Vec<_> = checks.into_iter().filter_map(Result::err).collect();
    assert!(failed.is_empty(), "{}\n{err}", failed.join("\n"));
}

/// 備份沒有記錄 skill 位置的原狀態：不碰它，其他檔案照常退回。
#[test]
fn i486_backup_without_the_skill_location_leaves_it_alone() {
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t, true);
    upgrade(&t);
    edit_record(&t, |record| record.replacen("\"skill_link\"", "\"skill_link_from_other_version\"", 1));
    let before = snapshot(&skill_link(&t));
    let (rc, out, err) = rollback(&t, false);
    assert_eq!(rc, 0, "{out}\n{err}");
    same("agent 位置", &snapshot(&skill_link(&t)), &before).unwrap();
    assert_eq!(read(&skill_dir(&t).join(SKILLS[0])), old_skill(SKILLS[0]));
}

/// 檔名含反斜線（例如來自 Windows 壓縮檔）或不是 UTF-8：不論在使用者的 skill 目錄或 profile 目錄，都不能讓退回或當機後的復原失敗。
#[cfg(unix)]
#[test]
fn i486_odd_file_names_do_not_block_recovery() {
    use std::os::unix::ffi::OsStrExt;
    let names: [&[u8]; 2] = [b"scripts\\run.py", b"caf\xe9.md"];
    let actions = ["退回", "升級途中當機", "退回途中當機"];
    let rows = names.into_iter().flat_map(|name| ["skill", "profiles"].into_iter().flat_map(move |place| actions.map(move |action| (String::from_utf8_lossy(name).into_owned(), name, place, action))));
    all_rows(rows, |(_, name, place, action)| {
        let crash = "entries_switching:after_effect";
        let upgrading = *action == "升級途中當機";
        let t = upgrade_env(false, if upgrading { OLD_VERSION } else { CURRENT_VERSION }).with_restart_on_failure();
        write_old_assets(&t, true);
        put_own(&t, Own::Directory);
        let directory = if *place == "skill" { skill_link(&t) } else { t.config_dir().join("profiles") };
        t.write_file(&directory.join(std::ffi::OsStr::from_bytes(name)), b"mine\n");
        let look = |t: &TestEnv| (snapshot(&skill_link(t)), snapshot(&skill_dir(t)));
        let original = look(&t);
        if !upgrading {
            upgrade(&t);
        }
        if *action == "退回" {
            let (rc, out, err) = rollback(&t, false);
            if rc != 0 {
                return Err(format!("退回失敗：{out}\n{err}"));
            }
            let now = look(&t);
            same("agent 位置", &now.0, &original.0)?;
            return same("data 目錄", &now.1, &original.1);
        }
        let before = look(&t);
        let mut t = t.with_crash_at(crash);
        let (rc, out, err) = if upgrading { t.run_from_bundle(&["setup"]) } else { rollback(&t, false) };
        if rc != 137 {
            return Err(format!("沒有做到當機點：{out}\n{err}"));
        }
        t.clear_crash();
        assert_ne!(look(&t), before, "前提：當機時已換過檔案");
        t.rpc().respond_after_relaunch(&endpoint(&t, false), "health.status", &health_status(5353, if upgrading { OLD_VERSION } else { CURRENT_VERSION }));
        let (report, _, err) = t.with_cli_ctx_io(|ctx| {
            let root = sw_cli::install_layout::resolve_install_root(ctx);
            sw_cli::rollback::recover_journal(ctx, &root)
        });
        let report = report.expect("前提：有未完成的記錄");
        if !report.ok || t.journal_json().is_some() || !t.service().query_now().running {
            return Err(format!("沒有復原或 daemon 沒有啟動：{:?}\n{err}", report.message));
        }
        let now = look(&t);
        same("agent 位置", &now.0, &before.0)?;
        same("data 目錄", &now.1, &before.1)
    });
}

/// 使用者要求退回，skill 位置卻放不回原樣：版本照常退回並說明，而且不能把目前可用的 skill 弄丟。
#[test]
fn i486_skill_that_cannot_be_put_back_does_not_block_the_rollback() {
    all_rows(["連結目標已刪除", "備份的副本少了檔案", "備份的副本被改過"], |case| {
        let linked = *case == "連結目標已刪除";
        let t = upgrade_env(true, CURRENT_VERSION).with_dir_links_copied();
        write_old_assets(&t, false);
        put_own(&t, Own::Directory);
        if linked {
            // 建立連結需要權限，但既有的連結可能是另外建立的。
            t.platform().fs.remove_tree(&skill_link(&t)).unwrap();
            t.write_file(&t.home().join("my-skill/SKILL.md"), b"my own skill\n");
            make_dir_link(&skill_link(&t), &t.home().join("my-skill"));
        }
        upgrade(&t);
        let installed = snapshot(&skill_link(&t));
        let copy = backup_dir(&t).join("assets/skill_link");
        match *case {
            "連結目標已刪除" => std::fs::remove_dir_all(t.home().join("my-skill")).unwrap(),
            "備份的副本少了檔案" => std::fs::remove_file(copy.join("notes.md")).unwrap(),
            _ => std::fs::write(copy.join("notes.md"), b"damaged\n").unwrap(),
        }
        let (rc, out, err) = rollback(&t, true);
        if rc != 0 {
            return Err(format!("退回失敗：{out}\n{err}"));
        }
        if !err.replace('\\', "/").contains(".agents/skills/serialwrap") {
            return Err(format!("沒有說明：{err}"));
        }
        assert_eq!(read(&skill_dir(&t).join(SKILLS[0])), old_skill(SKILLS[0]), "data 目錄照樣退回");
        same("agent 位置", &snapshot(&skill_link(&t)), &installed)?;
        let left: Vec<_> = std::fs::read_dir(skill_link(&t).parent().unwrap()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        if left.len() == 1 { Ok(()) } else { Err(format!("留下暫存：{left:?}")) }
    });
}

/// 原本的連結是相對路徑、還原時只能用複製的：相對的是連結所在的目錄，不是目前的工作目錄。
#[test]
fn i486_relative_link_is_copied_from_beside_the_link() {
    let t = upgrade_env(true, CURRENT_VERSION).with_dir_links_copied();
    write_old_assets(&t, false);
    t.platform().fs.remove_tree(&skill_link(&t)).unwrap();
    t.write_file(&t.home().join(".agents/mine/SKILL.md"), b"my own skill\n");
    make_dir_link(&skill_link(&t), Path::new("../mine"));
    upgrade(&t);
    let (rc, out, err) = rollback(&t, true);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert_eq!(snapshot(&skill_link(&t)), [("SKILL.md".to_string(), b"my own skill\n".to_vec())]);
}

/// 升級前後都是目錄。使用者已整個換成自己的（升級裝上去的檔案一個都不剩）：整個不動，不把舊檔混進去。
/// 還留著升級裝上去的檔案時逐檔決定；其中放不回去的保留並列出，其餘照常換回。
#[test]
fn i486_directory_changed_after_the_upgrade() {
    let file = |name: &str, bytes: &[u8]| (name.to_string(), bytes.to_vec());
    let (mine, notes, blocker) = (file(SKILLS[0], b"my own skill\n"), file("notes.md", b"my notes\n"), file("scripts", b"a file, not a directory\n"));
    let rows = [
        ("加了同名的檔案擋住舊目錄", vec![mine.clone(), notes.clone(), blocker.clone()], Some("/scripts")),
        ("備份的副本被改過", vec![mine.clone(), blocker.clone()], Some("/notes.md")),
        ("整個換成自己的", vec![blocker.clone()], Some("")),
        ("清空", vec![mine, notes], None),
    ];
    all_rows(rows, |(case, expected, named)| {
        let t = upgrade_env(false, CURRENT_VERSION).with_dir_links_copied();
        write_old_assets(&t, true);
        put_own(&t, Own::Directory);
        if *case != "清空" {
            t.write_file(&skill_link(&t).join("scripts/run.sh"), b"my script\n");
        }
        upgrade(&t);
        if matches!(*case, "整個換成自己的" | "清空") {
            t.platform().fs.remove_tree(&skill_link(&t)).unwrap();
            std::fs::create_dir(skill_link(&t)).unwrap();
        }
        if *case != "清空" {
            t.write_file(&skill_link(&t).join("scripts"), b"a file, not a directory\n");
        }
        if *case == "備份的副本被改過" {
            std::fs::write(backup_dir(&t).join("assets/skill_link/notes.md"), b"damaged\n").unwrap();
        }
        let (rc, out, err) = rollback(&t, false);
        if rc != 0 {
            return Err(format!("退回失敗：{out}\n{err}"));
        }
        same("agent 位置", &snapshot(&skill_link(&t)), expected)?;
        let said = err.replace('\\', "/");
        match named {
            Some(name) if !said.contains(&format!(".agents/skills/serialwrap{name}")) => Err(format!("沒有說明保留了什麼：{err}")),
            None if said.contains(".agents/skills/serialwrap") => Err(format!("全部換回時不該說明：{err}")),
            _ => Ok(()),
        }
    });
}

fn backup_dir(t: &TestEnv) -> PathBuf {
    t.backup_dir_of(&json(&String::from_utf8(read(&t.root().current_file)).unwrap()))
}

#[cfg(unix)]
fn make_dir_link(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
fn make_dir_link(link: &Path, target: &Path) {
    std::os::windows::fs::symlink_dir(target, link).unwrap();
}
