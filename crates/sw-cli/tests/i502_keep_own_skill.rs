//! issue 502：skill 位置（`~/.agents/skills/serialwrap`）若放著使用者自己的內容，`setup` 不得在沒有完整備份時刪掉它。

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use support::*;

const OLD_VERSION: &str = "0.4.0";
const SKILLS: [&str; 2] = ["SKILL.md", "SKILL_WINDOWS.md"];
const MINE: &[u8] = b"my own skill\n";
const NOTES: &[u8] = b"my notes\n";

fn health_status(pid: u32, version: &str) -> String {
    format!(r#"{{"ok":true,"pid":{pid},"version":"{version}","wal":{{"healthy":true}}}}"#)
}

fn old_skill(name: &str) -> Vec<u8> {
    format!("old skill {name}\n").into_bytes()
}

fn skill_dir(t: &TestEnv) -> PathBuf {
    t.home().join(".local/share/serialwrap/skill")
}

fn skill_link(t: &TestEnv) -> PathBuf {
    t.home().join(".agents/skills/serialwrap")
}

fn embedded_skill(name: &str) -> &'static [u8] {
    let rel = format!("skill/{name}");
    sw_cli::assets::SKILL_ASSETS.iter().find(|asset| asset.rel == rel).unwrap().bytes
}

fn embedded_files() -> Vec<(String, Vec<u8>)> {
    SKILLS.iter().map(|name| (name.to_string(), embedded_skill(name).to_vec())).collect()
}

fn old_files() -> Vec<(String, Vec<u8>)> {
    SKILLS.iter().map(|name| (name.to_string(), old_skill(name))).collect()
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

/// 舊版 setup 留下的樣子：data 目錄是舊內容，skill 位置連到（沒有權限時是複製）data 目錄。
fn write_old_assets(t: &TestEnv) {
    for name in SKILLS {
        t.write_file(&skill_dir(t).join(name), &old_skill(name));
    }
    std::fs::create_dir_all(skill_link(t).parent().unwrap()).unwrap();
    t.platform().fs.symlink_or_copy_dir(&skill_link(t), &skill_dir(t)).unwrap();
}

/// 不跟隨連結的完整內容：相對路徑加種類 → 位元組（連結記目標，讀不到的檔案記問號）。
fn tree(path: &Path) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    match std::fs::symlink_metadata(path) {
        Err(_) => {
            found.insert("(absent)".into(), String::new());
        }
        Ok(_) => walk(path, Path::new(""), &mut found),
    }
    found
}

fn walk(path: &Path, relative: &Path, found: &mut BTreeMap<String, String>) {
    let meta = std::fs::symlink_metadata(path).unwrap();
    let name = format!("{:?}", relative);
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).unwrap();
        found.insert(format!("{name} link"), target.to_string_lossy().into_owned());
    } else if meta.is_dir() {
        found.insert(format!("{name} dir"), String::new());
        let mut names: Vec<_> = std::fs::read_dir(path).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        for child in names {
            walk(&path.join(&child), &relative.join(&child), found);
        }
    } else {
        found.insert(format!("{name} file"), std::fs::read(path).map_or_else(|_| "?unreadable".to_string(), |bytes| String::from_utf8_lossy(&bytes).into_owned()));
    }
}

/// 跟隨連結後，目錄裡的檔案。
fn flat(path: &Path) -> Vec<(String, Vec<u8>)> {
    let Ok(entries) = std::fs::read_dir(path) else { return Vec::new() };
    let mut found: Vec<_> = entries
        .map(|entry| entry.unwrap().path())
        .map(|file| (file.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&file).unwrap()))
        .collect();
    found.sort();
    found
}

fn all_rows<T: std::fmt::Debug>(rows: impl IntoIterator<Item = T>, check: impl Fn(&T) -> Result<(), String>) {
    let failures: Vec<String> = rows.into_iter().filter_map(|row| check(&row).err().map(|why| format!("{row:?}：{why}"))).collect();
    assert!(failures.is_empty(), "{} 列失敗：\n{}", failures.len(), failures.join("\n"));
}

fn same(what: &str, now: &BTreeMap<String, String>, before: &BTreeMap<String, String>) -> Result<(), String> {
    if now == before { Ok(()) } else { Err(format!("{what} 被改動\n現在：{now:?}\n原本：{before:?}")) }
}

fn files_are(what: &str, now: Vec<(String, Vec<u8>)>, expected: Vec<(String, Vec<u8>)>) -> Result<(), String> {
    if now == expected { Ok(()) } else { Err(format!("{what} 內容不符\n現在：{now:?}\n預期：{expected:?}")) }
}

/// 有說明保留了哪個路徑，以及改用新版 skill 的方法。
fn explained_keeping(err: &str, link: &Path) -> Result<(), String> {
    let said = err.replace('\\', "/");
    let path = link.to_string_lossy().replace('\\', "/");
    if said.contains(&path) && said.contains("移走") && said.contains("serialwrap setup") {
        Ok(())
    } else {
        Err(format!("stderr 沒有說明保留了什麼與改用新版的方法：{err:?}"))
    }
}

fn mentions(err: &str, link: &Path) -> Result<(), String> {
    let path = link.to_string_lossy().replace('\\', "/");
    if err.replace('\\', "/").contains(&path) { Ok(()) } else { Err(format!("stderr 沒有說明：{err:?}")) }
}

// ---- 同版本重跑 setup（沒有建立備份的路徑） ----

fn plain_env(copy_mode: bool) -> TestEnv {
    let t = TestEnv::posix().with_real_service().with_config("supervision_mode: on-demand\n");
    if copy_mode { t.with_dir_links_copied() } else { t }
}

fn plain_setup(t: &TestEnv) -> (i32, String, String) {
    t.run(&["setup", "--on-demand"])
}

/// 使用者放的目錄或檔案：名稱 → 內容位元組（None 表示一般檔案本身）。
#[derive(Clone, Copy, Debug)]
enum PlainOwn {
    DirectoryWithOwnSkill,
    DirectoryWithOnlyNotesAdded,
    RegularFile,
}

#[test]
fn i502_plain_setup_keeps_the_users_directory() {
    all_rows([PlainOwn::DirectoryWithOwnSkill, PlainOwn::DirectoryWithOnlyNotesAdded, PlainOwn::RegularFile], |own| {
        let t = plain_env(false);
        for name in SKILLS {
            t.write_file(&skill_dir(&t).join(name), &old_skill(name));
        }
        let link = skill_link(&t);
        match own {
            PlainOwn::DirectoryWithOwnSkill => t.write_file(&link.join("SKILL.md"), MINE),
            PlainOwn::DirectoryWithOnlyNotesAdded => {
                for name in SKILLS {
                    t.write_file(&link.join(name), embedded_skill(name));
                }
                t.write_file(&link.join("notes.md"), NOTES);
            }
            PlainOwn::RegularFile => t.write_file(&link, MINE),
        }
        let before = tree(&link);
        assert!(!before.contains_key("(absent)"), "前提：使用者的內容存在");
        let (rc, out, err) = plain_setup(&t);
        if rc != 0 {
            return Err(format!("setup 失敗：{out}\n{err}"));
        }
        same("skill 位置", &tree(&link), &before)?;
        files_are("data 目錄的 skill", flat(&skill_dir(&t)), embedded_files())?;
        explained_keeping(&err, &link)
    });
}

#[derive(Clone, Copy, Debug)]
enum Ours {
    Absent,
    LinkToData,
    LinkToUsersDirectory,
    CopyFromOldSetup,
    EmptyDirectory,
}

#[test]
fn i502_plain_setup_still_refreshes_our_own() {
    let rows = [Ours::Absent, Ours::LinkToData, Ours::LinkToUsersDirectory, Ours::CopyFromOldSetup, Ours::EmptyDirectory];
    all_rows(rows, |ours| {
        let copy = matches!(ours, Ours::CopyFromOldSetup);
        let t = plain_env(copy);
        for name in SKILLS {
            t.write_file(&skill_dir(&t).join(name), &old_skill(name));
        }
        let link = skill_link(&t);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        let users = t.home().join("my-skill");
        match ours {
            Ours::Absent => {}
            Ours::LinkToData => drop(t.platform().fs.symlink_or_copy_dir(&link, &skill_dir(&t)).unwrap()),
            Ours::LinkToUsersDirectory => {
                t.write_file(&users.join("SKILL.md"), MINE);
                t.platform().fs.symlink_or_copy_dir(&link, &users).unwrap();
            }
            Ours::CopyFromOldSetup => drop(t.platform().fs.symlink_or_copy_dir(&link, &skill_dir(&t)).unwrap()),
            Ours::EmptyDirectory => std::fs::create_dir(&link).unwrap(),
        }
        let users_before = tree(&users);
        match ours {
            Ours::CopyFromOldSetup => {
                if std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink() {
                    return Err("前提：複製模式下應是複製出來的目錄".into());
                }
                files_are("前提的複製", flat(&link), old_files())?;
            }
            Ours::EmptyDirectory => assert!(flat(&link).is_empty() && link.is_dir(), "前提：空目錄"),
            Ours::Absent => assert!(!link.exists(), "前提：不存在"),
            _ => assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "前提：是連結"),
        }
        let (rc, out, err) = plain_setup(&t);
        if rc != 0 {
            return Err(format!("setup 失敗：{out}\n{err}"));
        }
        files_are("skill 位置", flat(&link), embedded_files())?;
        files_are("data 目錄的 skill", flat(&skill_dir(&t)), embedded_files())?;
        same("連結目標", &tree(&users), &users_before)?;
        if matches!(ours, Ours::LinkToUsersDirectory) {
            // issue 511：連結被換掉，說明原本連到哪裡。
            said_where_it_pointed(&err, &link, &users.to_string_lossy())?;
        } else if !err.is_empty() {
            return Err(format!("不該有說明：{err:?}"));
        }
        Ok(())
    });
}

/// stderr 剛好一行說明：有 skill 位置、原本連到的目標（照連結記錄的原樣）與目標內容沒有更動。
fn said_where_it_pointed(err: &str, link: &Path, recorded_target: &str) -> Result<(), String> {
    let lines: Vec<&str> = err.lines().filter(|line| !line.trim().is_empty()).collect();
    if lines.len() != 1 {
        return Err(format!("stderr 必須剛好一行說明：{err:?}"));
    }
    let said = lines[0].replace('\\', "/");
    let path = link.to_string_lossy().replace('\\', "/");
    if said.contains(&path) && said.contains(&recorded_target.replace('\\', "/")) && said.contains("沒有更動") {
        Ok(())
    } else {
        Err(format!("說明缺少 skill 位置、原本的目標或「沒有更動」：{err:?}"))
    }
}

// ---- 升級（有備份的路徑）：無法完整備份的位置保留 ----

#[derive(Clone, Copy, Debug)]
enum Odd {
    BrokenLink,
    LinkToFile,
    LinkToDirectory,
    LoopLink,
    Unreadable,
    #[cfg(all(test, unix))]
    NonUtf8Name,
    BackupCopyFails,
}

fn odd_rows() -> Vec<Odd> {
    let mut rows = vec![Odd::BrokenLink, Odd::LinkToFile, Odd::LinkToDirectory, Odd::LoopLink, Odd::Unreadable, Odd::BackupCopyFails];
    #[cfg(all(test, unix))]
    rows.push(Odd::NonUtf8Name);
    rows
}

/// 舊版已安裝，skill 位置是使用者的目錄（自己的 SKILL.md 與 notes.md），再加上一個讓它無法完整備份的東西。
fn odd_env(new_version: &str, odd: Odd, failing: bool) -> Result<TestEnv, String> {
    let t = upgrade_env(false, new_version);
    let mut t = if failing { t.with_restart_on_failure() } else { t };
    write_old_assets(&t);
    let link = skill_link(&t);
    t.platform().fs.remove_tree(&link).unwrap();
    t.write_file(&link.join("SKILL.md"), MINE);
    t.write_file(&link.join("notes.md"), NOTES);
    let mut marker = None;
    match odd {
        Odd::BrokenLink => {
            t.platform().fs.symlink_file(&link.join("dangling.md"), &t.home().join("no-such-file")).unwrap();
            marker = Some("dangling.md");
        }
        Odd::LinkToFile => {
            t.write_file(&t.home().join("other.md"), b"other\n");
            t.platform().fs.symlink_file(&link.join("file-link.md"), &t.home().join("other.md")).unwrap();
            marker = Some("file-link.md");
        }
        Odd::LinkToDirectory => {
            t.write_file(&t.home().join("other-dir/x.md"), b"x\n");
            sw_pal::testutil::symlink_dir(&link.join("dir-link"), &t.home().join("other-dir")).unwrap();
            marker = Some("dir-link");
        }
        Odd::LoopLink => {
            sw_pal::testutil::symlink_dir(&link.join("loop-a"), Path::new("loop-b")).unwrap();
            sw_pal::testutil::symlink_dir(&link.join("loop-b"), Path::new("loop-a")).unwrap();
            marker = Some("loop-a");
        }
        Odd::Unreadable => {
            let file = link.join("secret.md");
            t.write_file(&file, b"secret\n");
            t.platform().fs.set_mode(&file, 0).unwrap();
            if std::fs::read(&file).is_ok() {
                // 以 root 執行時權限擋不住讀取，改由測試台注入讀取失敗。
                t = t.with_fs_fault_read_suffix("secret.md");
            }
            marker = Some("secret.md");
        }
        #[cfg(all(test, unix))]
        Odd::NonUtf8Name => {
            t.write_file(&link.join(sw_pal::testutil::file_name_from_bytes(b"caf\xe9.md")), b"mine\n");
            marker = Some("caf");
        }
        Odd::BackupCopyFails => t = t.with_fs_fault_copy_tree_into("assets/skill_link"),
    }
    if let Some(marker) = marker {
        if !tree(&link).keys().any(|key| key.contains(marker)) {
            return Err(format!("前提：skill 位置應有 {marker}"));
        }
    }
    Ok(t)
}

fn upgrade(t: &TestEnv) -> (String, String) {
    let (rc, out, err) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "升級失敗：{out}\n{err}");
    (out, err)
}

fn rollback(t: &TestEnv) -> (i32, String, String) {
    t.rpc().respond_after_relaunch(&endpoint(t, false), "health.status", &health_status(5353, OLD_VERSION));
    t.run(&["setup", "--rollback"])
}

fn backup_dir(t: &TestEnv) -> PathBuf {
    t.backup_dir_of(&json(&String::from_utf8(std::fs::read(t.root().current_file).unwrap()).unwrap()))
}

fn record_has_no_skill_link(t: &TestEnv) -> Result<(), String> {
    let record = std::fs::read_to_string(backup_dir(t).join("assets.json")).unwrap();
    if record.contains("skill_link") { Err(format!("assets.json 不該記 skill_link：{record}")) } else { Ok(()) }
}

#[test]
fn i502_upgrade_keeps_what_it_cannot_back_up() {
    all_rows(odd_rows(), |odd| {
        let t = odd_env(CURRENT_VERSION, *odd, false)?;
        let link = skill_link(&t);
        let before = tree(&link);
        let (_, err) = upgrade(&t);
        same("skill 位置", &tree(&link), &before)?;
        files_are("data 目錄的 skill", flat(&skill_dir(&t)), embedded_files())?;
        explained_keeping(&err, &link)?;
        record_has_no_skill_link(&t)
    });
}

#[test]
fn i502_rollback_leaves_the_kept_directory_alone() {
    all_rows(odd_rows(), |odd| {
        let t = odd_env(CURRENT_VERSION, *odd, false)?;
        let link = skill_link(&t);
        let before = tree(&link);
        let (_, upgrade_err) = upgrade(&t);
        same("升級後的 skill 位置", &tree(&link), &before)?;
        explained_keeping(&upgrade_err, &link)?;
        let (rc, out, err) = rollback(&t);
        if rc != 0 {
            return Err(format!("退回失敗：{out}\n{err}"));
        }
        if err.contains("未換回") {
            return Err(format!("退回不該回報未換回：{err:?}"));
        }
        same("skill 位置", &tree(&link), &before)?;
        files_are("data 目錄的 skill", flat(&skill_dir(&t)), old_files())?;
        let current = sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap();
        if current.bundle_version != OLD_VERSION {
            return Err(format!("版本沒有退回：{}", current.bundle_version));
        }
        Ok(())
    });
}

#[test]
fn i502_failed_upgrade_leaves_the_kept_directory_alone() {
    all_rows(odd_rows(), |odd| {
        let t = odd_env(OLD_VERSION, *odd, true)?;
        let link = skill_link(&t);
        let before = tree(&link);
        let (rc, out, err) = t.run_from_bundle(&["setup"]);
        if rc != 2 || json(&out)["update"]["reverted"] != true {
            return Err(format!("前提：升級失敗並自動還原：rc={rc}\n{out}\n{err}"));
        }
        same("skill 位置", &tree(&link), &before)?;
        explained_keeping(&err, &link)?;
        if !t.service().query_now().running {
            return Err("daemon 沒有啟動回來".into());
        }
        files_are("data 目錄的 skill", flat(&skill_dir(&t)), old_files())
    });
}

// ---- 升級後使用者改動 ----

#[test]
fn i502_file_replaced_by_a_link_is_kept() {
    let t = upgrade_env(false, CURRENT_VERSION);
    write_old_assets(&t);
    let link = skill_link(&t);
    t.platform().fs.remove_tree(&link).unwrap();
    t.write_file(&link.join("SKILL.md"), MINE);
    t.write_file(&link.join("notes.md"), NOTES);
    let original = tree(&link);
    upgrade(&t);
    assert_eq!(flat(&link), embedded_files(), "前提：可完整備份的目錄已換成新版");
    // 升級後使用者把 skill 位置換成自己的目錄，SKILL.md 是連到自己檔案的連結。
    t.platform().fs.remove_tree(&link).unwrap();
    std::fs::create_dir_all(&link).unwrap();
    t.write_file(&t.home().join("mine.md"), MINE);
    t.platform().fs.symlink_file(&link.join("SKILL.md"), &t.home().join("mine.md")).unwrap();
    let mine = tree(&link);
    assert!(mine.keys().any(|key| key.ends_with("link")), "前提：目錄內有連結");
    assert_ne!(mine, original);
    let (rc, out, err) = rollback(&t);
    assert_eq!(rc, 0, "{out}\n{err}");
    same("skill 位置", &tree(&link), &mine).unwrap();
    mentions(&err, &link).unwrap();
    assert_eq!(std::fs::read(t.home().join("mine.md")).unwrap(), MINE, "連結目標不受影響");
    files_are("data 目錄的 skill", flat(&skill_dir(&t)), old_files()).unwrap();
}

#[test]
fn i502_link_restored_as_a_copy_is_reported() {
    for windows in [false, true] {
        let t = upgrade_env(windows, CURRENT_VERSION).with_dir_links_copied();
        write_old_assets(&t);
        let link = skill_link(&t);
        let mine = t.home().join("my-skill");
        t.write_file(&mine.join("SKILL.md"), MINE);
        t.platform().fs.remove_tree(&link).unwrap();
        sw_pal::testutil::symlink_dir(&link, &mine).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), mine, "前提：升級前是使用者的連結");
        let (rc, out, err) = t.run_from_bundle(&["setup"]);
        assert_eq!(rc, 0, "{out}\n{err}");
        t.rpc().respond_after_relaunch(&endpoint(&t, windows), "health.status", &health_status(5353, OLD_VERSION));
        let (rc, out, err) = t.run(&["setup", "--rollback"]);
        assert_eq!(rc, 0, "windows={windows}：{out}\n{err}");
        let restored = tree(&link);
        assert!(restored.contains_key("\"\" dir") && !restored.keys().any(|key| key.ends_with("link")), "windows={windows}：應是目錄而不是連結：{restored:?}");
        assert_eq!(flat(&link), [("SKILL.md".to_string(), MINE.to_vec())], "windows={windows}：內容應等於連結目標");
        files_are("data 目錄的 skill", flat(&skill_dir(&t)), old_files()).unwrap();
        let said = err.replace('\\', "/");
        assert!(said.contains("複製"), "windows={windows}：沒有說明已改為複製：{err:?}");
        assert!(said.contains(&mine.to_string_lossy().replace('\\', "/")), "windows={windows}：沒有說明原本的連結目標：{err:?}");
    }
}

#[test]
fn i502_backed_up_directory_still_replaced() {
    all_rows([false, true], |nested| {
        let t = upgrade_env(false, CURRENT_VERSION);
        write_old_assets(&t);
        let link = skill_link(&t);
        t.platform().fs.remove_tree(&link).unwrap();
        t.write_file(&link.join("SKILL.md"), MINE);
        t.write_file(&link.join("notes.md"), NOTES);
        if *nested {
            t.write_file(&link.join("scripts/run.sh"), b"my script\n");
        }
        let before = tree(&link);
        let (_, err) = upgrade(&t);
        files_are("升級後的 skill 位置", flat(&link), embedded_files())?;
        files_are("升級後 data 目錄的 skill", flat(&skill_dir(&t)), embedded_files())?;
        if !err.is_empty() {
            return Err(format!("不該有說明：{err:?}"));
        }
        let (rc, out, err) = rollback(&t);
        if rc != 0 {
            return Err(format!("退回失敗：{out}\n{err}"));
        }
        if err.contains("未換回") {
            return Err(format!("退回不該回報未換回：{err:?}"));
        }
        same("退回後的 skill 位置", &tree(&link), &before)?;
        files_are("data 目錄的 skill", flat(&skill_dir(&t)), old_files())
    });
}

/// 退回時把新內容換上去的那次改名失敗：現況（升級後的連結）留在原處，旁邊不留暫存。
#[test]
fn i502_failed_swap_keeps_the_current_content() {
    let (t, fault) = upgrade_env(false, CURRENT_VERSION).with_fs_fault_handle();
    write_old_assets(&t);
    let link = skill_link(&t);
    t.platform().fs.remove_tree(&link).unwrap();
    t.write_file(&link.join("SKILL.md"), MINE);
    t.write_file(&link.join("notes.md"), NOTES);
    upgrade(&t);
    fault.fail_replace_when_src_contains(".serialwrap.restore.tmp");
    let now = tree(&link);
    assert!(now.keys().any(|key| key.ends_with("link")), "前提：升級後是連結");
    let (rc, out, err) = rollback(&t);
    assert_eq!(rc, 0, "{out}\n{err}");
    same("skill 位置", &tree(&link), &now).unwrap();
    assert!(err.contains("未換回"), "沒有說明未換回：{err:?}");
    let left: Vec<_> = std::fs::read_dir(link.parent().unwrap()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(left.len(), 1, "旁邊留下暫存：{left:?}");
    files_are("data 目錄的 skill", flat(&skill_dir(&t)), old_files()).unwrap();
}

// ---- issue 511：同版本重跑 setup 把使用者的連結換掉時，說明原本連到哪裡 ----

/// 用平台的分隔符號組出相對路徑：Windows 的相對連結若寫成斜線，系統無法解析。
fn native_relative(parts: &[&str]) -> PathBuf {
    parts.iter().collect()
}

#[derive(Clone, Copy, Debug)]
enum Pointed {
    AbsoluteToUsersDirectory,
    RelativeToUsersDirectory,
    TargetMissing,
}

#[test]
fn i511_plain_setup_says_where_the_link_pointed() {
    all_rows([Pointed::AbsoluteToUsersDirectory, Pointed::RelativeToUsersDirectory, Pointed::TargetMissing], |row| {
        let t = plain_env(false);
        for name in SKILLS {
            t.write_file(&skill_dir(&t).join(name), &old_skill(name));
        }
        let link = skill_link(&t);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        let users = t.home().join("my-skill");
        let recorded = match row {
            Pointed::AbsoluteToUsersDirectory => {
                t.write_file(&users.join("SKILL.md"), MINE);
                sw_pal::testutil::symlink_dir(&link, &users).unwrap();
                users.clone()
            }
            Pointed::RelativeToUsersDirectory => {
                t.write_file(&users.join("SKILL.md"), MINE);
                let relative = native_relative(&["..", "..", "my-skill"]);
                sw_pal::testutil::symlink_dir(&link, &relative).unwrap();
                relative
            }
            Pointed::TargetMissing => {
                sw_pal::testutil::symlink_dir(&link, &t.home().join("nowhere")).unwrap();
                t.home().join("nowhere")
            }
        };
        if std::fs::read_link(&link).map_err(|e| format!("前提：必須是連結：{e}"))? != recorded {
            return Err("前提：連結記錄的目標不符".into());
        }
        let users_before = tree(&users);
        let (rc, out, err) = plain_setup(&t);
        if rc != 0 {
            return Err(format!("setup 失敗：{out}\n{err}"));
        }
        files_are("skill 位置", flat(&link), embedded_files())?;
        files_are("data 目錄的 skill", flat(&skill_dir(&t)), embedded_files())?;
        same("原本的目標", &tree(&users), &users_before)?;
        said_where_it_pointed(&err, &link, &recorded.to_string_lossy())
    });
}

#[derive(Clone, Copy, Debug)]
enum Nothing {
    Absent,
    AbsoluteToData,
    RelativeToData,
    UsersLinkReplacedByUpgrade,
}

#[test]
fn i511_no_note_when_nothing_was_lost() {
    all_rows([Nothing::Absent, Nothing::AbsoluteToData, Nothing::RelativeToData, Nothing::UsersLinkReplacedByUpgrade], |row| {
        if matches!(row, Nothing::UsersLinkReplacedByUpgrade) {
            // 升級有備份：換掉使用者的連結不說明，退回後連結換回來。
            let t = upgrade_env(false, CURRENT_VERSION);
            write_old_assets(&t);
            let link = skill_link(&t);
            t.platform().fs.remove_tree(&link).unwrap();
            let users = t.home().join("my-skill");
            t.write_file(&users.join("SKILL.md"), MINE);
            sw_pal::testutil::symlink_dir(&link, &users).unwrap();
            if std::fs::read_link(&link).map_err(|e| format!("前提：必須是連結：{e}"))? != users {
                return Err("前提：連結必須連到使用者目錄".into());
            }
            let (_, err) = upgrade(&t);
            if err.contains("沒有更動") || err.contains(&*users.to_string_lossy()) {
                return Err(format!("升級不該印連結說明：{err:?}"));
            }
            files_are("升級後的 skill 位置", flat(&link), embedded_files())?;
            let (rc, out, err) = rollback(&t);
            if rc != 0 {
                return Err(format!("退回失敗：{out}\n{err}"));
            }
            return match std::fs::read_link(&link) {
                Ok(target) if target == users => Ok(()),
                other => Err(format!("退回後連結必須換回使用者的目錄：{other:?}")),
            };
        }
        let t = plain_env(false);
        for name in SKILLS {
            t.write_file(&skill_dir(&t).join(name), &old_skill(name));
        }
        let link = skill_link(&t);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        match row {
            Nothing::Absent => assert!(!link.exists(), "前提：不存在"),
            Nothing::AbsoluteToData => sw_pal::testutil::symlink_dir(&link, &skill_dir(&t)).unwrap(),
            _ => sw_pal::testutil::symlink_dir(&link, &native_relative(&["..", "..", ".local", "share", "serialwrap", "skill"])).unwrap(),
        }
        if !matches!(row, Nothing::Absent) {
            if std::fs::read_link(&link).is_err() || flat(&link) != old_files() {
                return Err("前提：必須是連到 data 目錄的連結".into());
            }
        }
        let (rc, out, err) = plain_setup(&t);
        if rc != 0 {
            return Err(format!("setup 失敗：{out}\n{err}"));
        }
        files_are("skill 位置", flat(&link), embedded_files())?;
        if !err.is_empty() {
            return Err(format!("不該有說明：{err:?}"));
        }
        Ok(())
    });
}

// ---- issue 513：換 skill 位置要先建好新的再換掉舊的，任何一步失敗或中斷都不能讓位置變空 ----

const STAGE_NAME: &str = ".serialwrap.restore.tmp";
const ASIDE_NAME: &str = ".serialwrap.replaced.tmp";

fn aside_of(link: &Path) -> PathBuf {
    link.with_file_name(ASIDE_NAME)
}

fn is_absent(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err()
}

/// skill 位置同一層的所有名稱。
fn beside(link: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(link.parent().unwrap()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    found.sort();
    found
}

fn only_the_link_beside(link: &Path) -> Result<(), String> {
    let found = beside(link);
    if found == ["serialwrap"] { Ok(()) } else { Err(format!("同一層只該有 serialwrap，實際有：{found:?}")) }
}

/// 失敗時 stderr 不得出現 issue 511 的連結說明。
fn no_link_note(err: &str) -> Result<(), String> {
    if err.contains("沒有更動") || err.contains("原本連到") { Err(format!("失敗時不該印連結說明：{err:?}")) } else { Ok(()) }
}

/// 改名失敗時，訊息要寫出 skill 位置（Windows 路徑在 JSON 裡的反斜線多一層跳脫）。
fn says_which_location(said: &str, link: &Path) -> Result<(), String> {
    if said.replace("\\\\", "\\").contains(&*link.to_string_lossy()) { Ok(()) } else { Err(format!("訊息沒有寫出 {}：{said}", link.display())) }
}

#[derive(Clone, Copy, Debug)]
enum Was {
    UsersLink,
    LinkToMissingTarget,
    LinkToData,
    CopyFromOldSetup,
    EmptyDirectory,
}

/// 同版本重跑 setup 之前的樣子；回傳環境與使用者連結目標目錄。
fn was_env(was: Was) -> Result<(TestEnv, PathBuf), String> {
    let t = plain_env(matches!(was, Was::CopyFromOldSetup));
    for name in SKILLS {
        t.write_file(&skill_dir(&t).join(name), &old_skill(name));
    }
    let link = skill_link(&t);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    let users = t.home().join("my-skill");
    match was {
        Was::UsersLink => {
            t.write_file(&users.join("SKILL.md"), MINE);
            sw_pal::testutil::symlink_dir(&link, &users).unwrap();
            if std::fs::read_link(&link).map_err(|e| format!("前提：必須是連結：{e}"))? != users {
                return Err("前提：連結必須連到使用者的目錄".into());
            }
        }
        Was::LinkToMissingTarget => {
            sw_pal::testutil::symlink_dir(&link, &t.home().join("nowhere")).unwrap();
            if std::fs::read_link(&link).is_err() || link.exists() {
                return Err("前提：必須是目標不存在的連結".into());
            }
        }
        Was::LinkToData => {
            sw_pal::testutil::symlink_dir(&link, &skill_dir(&t)).unwrap();
            if std::fs::read_link(&link).map_err(|e| format!("前提：必須是連結：{e}"))? != skill_dir(&t) {
                return Err("前提：連結必須連到 data 目錄".into());
            }
        }
        Was::CopyFromOldSetup => {
            t.platform().fs.symlink_or_copy_dir(&link, &skill_dir(&t)).unwrap();
            if std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink() {
                return Err("前提：複製模式下應是複製出來的目錄".into());
            }
            files_are("前提的複製", flat(&link), old_files())?;
        }
        Was::EmptyDirectory => {
            std::fs::create_dir(&link).unwrap();
            if !link.is_dir() || !flat(&link).is_empty() {
                return Err("前提：必須是空目錄".into());
            }
        }
    }
    Ok((t, users))
}

#[derive(Clone, Copy, Debug)]
enum Fail {
    CreatingTheStage,
    SecondRename,
}

const WAS_ROWS: [Was; 5] = [Was::UsersLink, Was::LinkToMissingTarget, Was::LinkToData, Was::CopyFromOldSetup, Was::EmptyDirectory];

#[test]
fn i513_failed_replacement_keeps_what_was_there() {
    let rows = WAS_ROWS.into_iter().flat_map(|was| [Fail::CreatingTheStage, Fail::SecondRename].map(move |fail| (was, fail)));
    all_rows(rows, |(was, fail)| {
        let (t, users) = was_env(*was)?;
        let link = skill_link(&t);
        let before = tree(&link);
        if before.contains_key("(absent)") {
            return Err("前提：原本的內容存在".into());
        }
        let beside_before = beside(&link);
        let users_before = tree(&users);
        let t = match fail {
            Fail::CreatingTheStage => t.with_next_dir_link_failing(),
            Fail::SecondRename => t.with_fs_fault_replace_source_contains(STAGE_NAME),
        };
        let (rc, out, err) = plain_setup(&t);
        if rc == 0 {
            return Err(format!("setup 應該失敗：{out}\n{err}"));
        }
        if matches!(fail, Fail::CreatingTheStage) && !format!("{out}{err}").contains("建立 skill link") {
            return Err(format!("沒有說明建立 skill link 失敗：{out}\n{err}"));
        }
        says_which_location(&format!("{out}{err}"), &link)?;
        same("skill 位置", &tree(&link), &before)?;
        same("連結目標", &tree(&users), &users_before)?;
        if beside(&link) != beside_before {
            return Err(format!("同一層多了或少了東西：{:?}，原本 {beside_before:?}", beside(&link)));
        }
        no_link_note(&err)
    });
}

#[test]
fn i513_first_rename_failure_keeps_what_was_there() {
    all_rows(["同版本重跑 setup", "setup --rollback"], |row| {
        if *row == "同版本重跑 setup" {
            let (t, _) = was_env(Was::UsersLink)?;
            let link = skill_link(&t);
            let before = tree(&link);
            let beside_before = beside(&link);
            let t = t.with_fs_fault_replace_source_contains(&link.to_string_lossy());
            let (rc, out, err) = plain_setup(&t);
            if rc == 0 {
                return Err(format!("setup 應該失敗：{out}\n{err}"));
            }
            says_which_location(&format!("{out}{err}"), &link)?;
            same("skill 位置", &tree(&link), &before)?;
            if beside(&link) != beside_before {
                return Err(format!("同一層留下東西：{:?}", beside(&link)));
            }
            return no_link_note(&err);
        }
        let (t, fault) = upgrade_env(false, CURRENT_VERSION).with_fs_fault_handle();
        write_old_assets(&t);
        let link = skill_link(&t);
        t.platform().fs.remove_tree(&link).unwrap();
        t.write_file(&link.join("SKILL.md"), MINE);
        t.write_file(&link.join("notes.md"), NOTES);
        upgrade(&t);
        let now = tree(&link);
        if !now.keys().any(|key| key.ends_with("link")) {
            return Err("前提：升級後是連結".into());
        }
        fault.fail_replace_when_src_contains(&link.to_string_lossy());
        let (rc, out, err) = rollback(&t);
        if rc != 0 {
            return Err(format!("退回失敗：{out}\n{err}"));
        }
        same("skill 位置", &tree(&link), &now)?;
        only_the_link_beside(&link)?;
        if err.contains("未換回") { Ok(()) } else { Err(format!("沒有說明未換回：{err:?}")) }
    });
}

#[test]
fn i513_interrupted_swap_is_put_back_first() {
    all_rows(["a", "b", "c", "d", "e", "f"], |row| {
        match *row {
            "a" | "c" => {
                // 同版本 setup、原本是使用者的連結；中斷在兩次改名之間。
                let (t, users) = was_env(Was::UsersLink)?;
                let link = skill_link(&t);
                let aside = aside_of(&link);
                std::fs::rename(&link, &aside).map_err(|e| format!("前提：改名失敗：{e}"))?;
                if !is_absent(&link) || std::fs::read_link(&aside).ok().as_deref() != Some(users.as_path()) {
                    return Err("前提：skill 位置不存在、旁置是使用者的連結".into());
                }
                let users_before = tree(&users);
                let t = if *row == "c" { t.with_next_dir_link_failing() } else { t };
                let (rc, out, err) = plain_setup(&t);
                same("連結目標", &tree(&users), &users_before)?;
                only_the_link_beside(&link)?;
                if *row == "a" {
                    if rc != 0 {
                        return Err(format!("setup 失敗：{out}\n{err}"));
                    }
                    files_are("skill 位置", flat(&link), embedded_files())?;
                    said_where_it_pointed(&err, &link, &users.to_string_lossy())
                } else {
                    if rc == 0 {
                        return Err(format!("setup 應該失敗：{out}\n{err}"));
                    }
                    if std::fs::read_link(&link).ok().as_deref() != Some(users.as_path()) {
                        return Err(format!("skill 位置必須是使用者的連結：{:?}", tree(&link)));
                    }
                    no_link_note(&err)
                }
            }
            "b" => {
                let t = plain_env(false);
                for name in SKILLS {
                    t.write_file(&skill_dir(&t).join(name), &old_skill(name));
                }
                let link = skill_link(&t);
                t.write_file(&link.join("SKILL.md"), MINE);
                t.write_file(&link.join("notes.md"), NOTES);
                let before = tree(&link);
                let aside = aside_of(&link);
                std::fs::rename(&link, &aside).map_err(|e| format!("前提：改名失敗：{e}"))?;
                if !is_absent(&link) || tree(&aside) != before {
                    return Err("前提：skill 位置不存在、旁置是使用者的目錄".into());
                }
                let (rc, out, err) = plain_setup(&t);
                if rc != 0 {
                    return Err(format!("setup 失敗：{out}\n{err}"));
                }
                same("skill 位置", &tree(&link), &before)?;
                only_the_link_beside(&link)?;
                explained_keeping(&err, &link)
            }
            "d" => {
                let (t, fault) = upgrade_env(false, CURRENT_VERSION).with_fs_fault_handle();
                write_old_assets(&t);
                let link = skill_link(&t);
                t.platform().fs.remove_tree(&link).unwrap();
                t.write_file(&link.join("SKILL.md"), MINE);
                t.write_file(&link.join("notes.md"), NOTES);
                upgrade(&t);
                let now = tree(&link);
                if !now.keys().any(|key| key.ends_with("link")) {
                    return Err("前提：升級後是連結".into());
                }
                std::fs::rename(&link, aside_of(&link)).map_err(|e| format!("前提：改名失敗：{e}"))?;
                if !is_absent(&link) {
                    return Err("前提：skill 位置不存在".into());
                }
                fault.fail_replace_when_src_contains(STAGE_NAME);
                let (rc, out, err) = rollback(&t);
                if rc != 0 {
                    return Err(format!("退回失敗：{out}\n{err}"));
                }
                same("skill 位置", &tree(&link), &now)?;
                only_the_link_beside(&link)?;
                if err.contains("未換回") { Ok(()) } else { Err(format!("沒有說明未換回：{err:?}")) }
            }
            "e" => {
                let t = upgrade_env(false, OLD_VERSION).with_restart_on_failure();
                write_old_assets(&t);
                let link = skill_link(&t);
                t.platform().fs.remove_tree(&link).unwrap();
                t.write_file(&link.join("SKILL.md"), MINE);
                t.write_file(&link.join("notes.md"), NOTES);
                let original = tree(&link);
                let mut t = t.with_crash_at("entries_switching:after_effect");
                let (rc, out, err) = t.run_from_bundle(&["setup"]);
                if rc != 137 {
                    return Err(format!("沒有做到當機點：{out}\n{err}"));
                }
                t.clear_crash();
                if t.journal_json().is_none() {
                    return Err("前提：當機後要留下 journal".into());
                }
                // 當機時 skill 位置已換成升級後的連結；把它改名成旁置，模擬中斷在兩次改名之間。
                let mid = tree(&link);
                if mid == original || mid.contains_key("(absent)") {
                    return Err(format!("前提：當機時 skill 位置已換成新的內容：{mid:?}"));
                }
                std::fs::rename(&link, aside_of(&link)).map_err(|e| format!("前提：改名失敗：{e}"))?;
                if !is_absent(&link) || tree(&aside_of(&link)) != mid {
                    return Err("前提：skill 位置不存在、旁置是當機時的內容".into());
                }
                t.rpc().respond_after_relaunch(&endpoint(&t, false), "health.status", &health_status(5353, OLD_VERSION));
                let (report, _, err) = t.with_cli_ctx_io(|ctx| {
                    let root = sw_cli::install_layout::resolve_install_root(ctx);
                    sw_cli::rollback::recover_journal(ctx, &root)
                });
                let report = report.ok_or("前提：有未完成的記錄")?;
                if !report.ok {
                    return Err(format!("復原失敗：{:?}\n{err}", report.message));
                }
                same("skill 位置", &tree(&link), &original)?;
                only_the_link_beside(&link)
            }
            _ => {
                // f：升級開始前就有旁置，原本是使用者的目錄。
                let t = upgrade_env(false, CURRENT_VERSION);
                write_old_assets(&t);
                let link = skill_link(&t);
                t.platform().fs.remove_tree(&link).unwrap();
                t.write_file(&link.join("SKILL.md"), MINE);
                t.write_file(&link.join("notes.md"), NOTES);
                let original = tree(&link);
                std::fs::rename(&link, aside_of(&link)).map_err(|e| format!("前提：改名失敗：{e}"))?;
                if !is_absent(&link) || tree(&aside_of(&link)) != original {
                    return Err("前提：skill 位置不存在、旁置是使用者的目錄".into());
                }
                upgrade(&t);
                let record = std::fs::read_to_string(backup_dir(&t).join("assets.json")).unwrap();
                if !record.contains("skill_link") {
                    return Err(format!("備份沒有記下 skill 位置：{record}"));
                }
                files_are("升級後的 skill 位置", flat(&link), embedded_files())?;
                let (rc, out, err) = rollback(&t);
                if rc != 0 {
                    return Err(format!("退回失敗：{out}\n{err}"));
                }
                same("退回後的 skill 位置", &tree(&link), &original)?;
                only_the_link_beside(&link)
            }
        }
    });
}

#[test]
fn i513_successful_setup_is_unchanged() {
    all_rows(["不存在", "連到 data 目錄", "複製模式的舊目錄", "一般的升級與退回"], |row| {
        if *row == "一般的升級與退回" {
            let t = upgrade_env(false, CURRENT_VERSION);
            write_old_assets(&t);
            let link = skill_link(&t);
            let (_, err) = upgrade(&t);
            if !err.is_empty() {
                return Err(format!("升級不該有說明：{err:?}"));
            }
            files_are("升級後的 skill 位置", flat(&link), embedded_files())?;
            only_the_link_beside(&link)?;
            let (rc, out, err) = rollback(&t);
            if rc != 0 || !err.is_empty() {
                return Err(format!("退回 rc={rc}：{out}\n{err}"));
            }
            files_are("退回後的 skill 位置", flat(&link), old_files())?;
            return only_the_link_beside(&link);
        }
        let was = match *row {
            "不存在" => Was::LinkToData,
            "連到 data 目錄" => Was::LinkToData,
            _ => Was::CopyFromOldSetup,
        };
        let (t, _) = was_env(was)?;
        let link = skill_link(&t);
        if *row == "不存在" {
            std::fs::remove_file(&link).or_else(|_| std::fs::remove_dir(&link)).map_err(|e| format!("前提：{e}"))?;
            if !is_absent(&link) {
                return Err("前提：不存在".into());
            }
        }
        let dirs = sw_cli::setup_cmd::user_dirs(&sw_proto::runtime_paths::EnvSnapshot::from_pairs(vec![]), &t.home());
        let (report, _, err) = t.with_cli_ctx_io(|ctx| sw_cli::setup_cmd::materialize_assets(ctx, &dirs, false));
        let report = report.map_err(|e| format!("{e:?}"))?;
        let expected = if matches!(was, Was::CopyFromOldSetup) { sw_cli::setup_cmd::LinkKind::Copied } else { sw_cli::setup_cmd::LinkKind::Symlink };
        if report.skill_link_kind != expected {
            return Err(format!("skill_link 種類不符：{:?}", report.skill_link_kind));
        }
        if !err.is_empty() {
            return Err(format!("不該有說明：{err:?}"));
        }
        files_are("skill 位置", flat(&link), embedded_files())?;
        only_the_link_beside(&link)
    });
}

#[test]
fn i513_leftover_after_success_is_removed() {
    all_rows(["旁置與位置都在", "setup 保留使用者的目錄", "setup --rollback 位置已相同"], |row| {
        if *row == "旁置與位置都在" {
            let (t, _) = was_env(Was::LinkToData)?;
            let link = skill_link(&t);
            let aside = aside_of(&link);
            t.write_file(&aside.join("stale.md"), b"left over\n");
            if !aside.is_dir() || std::fs::read_link(&link).is_err() {
                return Err("前提：skill 位置與旁置都存在".into());
            }
            let (rc, out, err) = plain_setup(&t);
            if rc != 0 {
                return Err(format!("setup 失敗：{out}\n{err}"));
            }
            if !is_absent(&aside) {
                return Err(format!("旁置沒有被刪除：{:?}", beside(&link)));
            }
            files_are("skill 位置", flat(&link), embedded_files())?;
            if !err.is_empty() {
                return Err(format!("不該有說明：{err:?}"));
            }
            return only_the_link_beside(&link);
        }
        if *row == "setup 保留使用者的目錄" {
            let t = plain_env(false);
            let link = skill_link(&t);
            t.write_file(&link.join("SKILL.md"), MINE);
            t.write_file(&link.join("notes.md"), NOTES);
            let stage = link.with_file_name(STAGE_NAME);
            t.write_file(&stage.join("stale.md"), b"left over\n");
            let before = tree(&link);
            if before.contains_key("(absent)") || !stage.is_dir() {
                return Err("前提：使用者的目錄與待換殘留都存在".into());
            }
            let (rc, out, err) = plain_setup(&t);
            if rc != 0 {
                return Err(format!("setup 失敗：{out}\n{err}"));
            }
            if !is_absent(&stage) {
                return Err(format!("待換沒有被清掉：{:?}", beside(&link)));
            }
            same("使用者的目錄", &tree(&link), &before)?;
            return only_the_link_beside(&link);
        }
        let t = upgrade_env(false, CURRENT_VERSION);
        write_old_assets(&t);
        let link = skill_link(&t);
        let original = tree(&link);
        upgrade(&t);
        let now = tree(&link);
        same("前提：升級後的 skill 位置和要退回的相同", &now, &original)?;
        let stage = link.with_file_name(STAGE_NAME);
        t.write_file(&stage.join("stale.md"), b"left over\n");
        if !stage.is_dir() {
            return Err("前提：待換殘留存在".into());
        }
        let (rc, out, err) = rollback(&t);
        if rc != 0 {
            return Err(format!("退回失敗：{out}\n{err}"));
        }
        if !is_absent(&stage) {
            return Err(format!("待換沒有被清掉：{:?}", beside(&link)));
        }
        same("skill 位置", &tree(&link), &now)?;
        only_the_link_beside(&link)
    });
}
