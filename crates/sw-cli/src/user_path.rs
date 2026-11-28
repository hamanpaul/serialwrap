//! Windows 使用者 PATH 重排與回復資料；演算法本身不依賴 Windows，可在 Linux 測試。

use std::path::PathBuf;

use crate::ctx::CliCtx;
use crate::install_layout::InstallRoot;
use sw_pal::device_source::windows_model::UserPathValue as RegistryPathValue;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathPlan {
    pub value: String,
    pub changed: bool,
    pub shadowed: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPathValue {
    pub value: String,
    pub expandable: bool,
}

pub fn reorder_user_path(
    original: Option<&str>,
    bundle_bin: &str,
    contains_serialwrap_exe: &[bool],
) -> PathPlan {
    #[derive(Clone)]
    struct Entry {
        value: String,
        has_exe: bool,
    }

    let raw_entries: Vec<&str> = original.map(|value| value.split(';').collect()).unwrap_or_default();
    let mut entries = Vec::with_capacity(raw_entries.len() + 1);
    let mut seen = std::collections::HashSet::new();
    for (index, value) in raw_entries.into_iter().enumerate() {
        let normalized = normalize_windows_path(value);
        if !normalized.is_empty() && !seen.insert(normalized) {
            continue;
        }
        entries.push(Entry {
            value: value.to_string(),
            has_exe: contains_serialwrap_exe.get(index).copied().unwrap_or(false),
        });
    }

    let bundle_key = normalize_windows_path(bundle_bin);
    let bundle_position = entries
        .iter()
        .position(|entry| normalize_windows_path(&entry.value) == bundle_key);
    let bundle_entry = Entry {
        value: bundle_bin.to_string(),
        has_exe: true,
    };
    let old_install_positions: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            (entry.has_exe && normalize_windows_path(&entry.value) != bundle_key)
                .then_some(index)
        })
        .collect();
    let shadowed = old_install_positions
        .iter()
        .map(|index| entries[*index].value.clone())
        .collect();

    if let Some(position) = bundle_position {
        let entry = entries.remove(position);
        let first_old = entries.iter().position(|entry| entry.has_exe);
        let insert_at = first_old.unwrap_or(position.min(entries.len()));
        entries.insert(insert_at, entry);
    } else {
        let insert_at = entries
            .iter()
            .position(|entry| entry.has_exe)
            .unwrap_or(entries.len());
        entries.insert(insert_at, bundle_entry);
    }

    let value = entries
        .into_iter()
        .map(|entry| entry.value)
        .collect::<Vec<_>>()
        .join(";");
    PathPlan {
        changed: original.unwrap_or_default() != value,
        value,
        shadowed,
    }
}

pub fn encode_path_backup(original: Option<&UserPathValue>) -> String {
    use sw_proto::pyjson::{dumps, PyDict, PyValue, CLI_STDOUT};

    let mut backup = PyDict::new();
    match original {
        Some(value) => {
            backup.insert("present", PyValue::Bool(true));
            backup.insert("value", PyValue::Str(value.value.clone()));
            backup.insert("expandable", PyValue::Bool(value.expandable));
        }
        None => backup.insert("present", PyValue::Bool(false)),
    }
    dumps(&PyValue::Dict(backup), &CLI_STDOUT)
}

pub fn restore_path_backup(encoded: &str) -> Result<Option<UserPathValue>, String> {
    use sw_proto::pyjson::{loads, PyValue};

    let PyValue::Dict(value) = loads(encoded).map_err(|error| error.to_string())? else {
        return Err("PATH 備份不是 JSON 物件".into());
    };
    match value.get("present") {
        Some(PyValue::Bool(false)) => Ok(None),
        Some(PyValue::Bool(true)) => {
            let Some(PyValue::Str(path)) = value.get("value") else {
                return Err("PATH 備份缺少字串 value".into());
            };
            let Some(PyValue::Bool(expandable)) = value.get("expandable") else {
                return Err("PATH 備份缺少布林 expandable".into());
            };
            Ok(Some(UserPathValue {
                value: path.clone(),
                expandable: *expandable,
            }))
        }
        _ => Err("PATH 備份缺少布林 present".into()),
    }
}

fn normalize_windows_path(path: &str) -> String {
    let mut normalized = path.replace('/', "\\");
    while normalized.ends_with('\\') {
        let drive_root = normalized.len() == 3
            && normalized.as_bytes().get(1) == Some(&b':')
            && normalized.as_bytes().get(2) == Some(&b'\\');
        if drive_root {
            break;
        }
        normalized.pop();
    }
    normalized.to_ascii_lowercase()
}

const PATH_BACKUP_NAME: &str = "user-path-backup.json";

/// 將目前 bundle 的 `bin` 放到 HKCU User PATH 中所有舊 serialwrap 安裝之前。
/// 回傳被排到後面的舊安裝路徑；已符合時不寫登錄檔。
pub fn ensure_user_path(ctx: &CliCtx<'_>, root: &InstallRoot) -> Result<Option<Vec<String>>, String> {
    if ctx.p.caps.path_flavor != sw_pal::PalPathFlavor::Windows {
        return Ok(None);
    }
    if !ctx.p.fs.exists(&root.bin.join("serialwrap.exe")) {
        return Ok(None);
    }
    let original = ctx
        .p
        .registry
        .user_path()
        .map_err(|error| format!("讀取 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
    let original_text = original.as_ref().map(|value| value.value.as_str());
    let probes = original_text
        .map(|value| {
            value
                .split(';')
                .map(|entry| {
                    let expanded = expand_environment(entry, &ctx.env);
                    let directory = expanded.trim().trim_matches('"');
                    !directory.is_empty()
                        && ctx
                            .p
                            .fs
                            .exists(&PathBuf::from(directory).join("serialwrap.exe"))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let bin = root.bin.to_string_lossy().into_owned();
    let plan = reorder_user_path(original_text, &bin, &probes);
    if !plan.changed {
        return Ok(None);
    }

    let backup_path = root.root.join(PATH_BACKUP_NAME);
    if !ctx.p.fs.exists(&backup_path) {
        let backup = original.as_ref().map(|value| UserPathValue {
            value: value.value.clone(),
            expandable: value.expandable,
        });
        let encoded = encode_path_backup(backup.as_ref());
        ctx.p
            .fs
            .atomic_write(&backup_path, encoded.as_bytes(), None)
            .map_err(|error| format!("儲存原 User PATH 失敗：{}", error.py_message))?;
        ctx.p
            .fs
            .sync_dir(&root.root)
            .map_err(|error| format!("同步 User PATH 備份失敗：{}", error.py_message))?;
    }

    let registry_value = RegistryPathValue {
        value: plan.value,
        expandable: original.as_ref().is_some_and(|value| value.expandable),
    };
    ctx.p
        .registry
        .set_user_path(Some(&registry_value))
        .map_err(|error| format!("寫入 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
    ctx.p
        .registry
        .broadcast_environment_change()
        .map_err(|error| format!("廣播 WM_SETTINGCHANGE 失敗：{}", error.py_message))?;
    Ok(Some(plan.shadowed))
}

/// 回滾成功後還原安裝前的 User PATH 與登錄型別，並清除已使用的備份。
pub fn restore_user_path(ctx: &CliCtx<'_>, root: &InstallRoot) -> Result<bool, String> {
    if ctx.p.caps.path_flavor != sw_pal::PalPathFlavor::Windows {
        return Ok(false);
    }
    let backup_path = root.root.join(PATH_BACKUP_NAME);
    if !ctx.p.fs.exists(&backup_path) {
        return Ok(false);
    }
    let bytes = ctx
        .p
        .fs
        .read(&backup_path)
        .map_err(|error| format!("讀取 User PATH 備份失敗：{}", error.py_message))?;
    let encoded = std::str::from_utf8(&bytes).map_err(|error| error.to_string())?;
    let backup = restore_path_backup(encoded)?;
    let restored = backup.as_ref().map(|value| RegistryPathValue {
        value: value.value.clone(),
        expandable: value.expandable,
    });
    let current = ctx
        .p
        .registry
        .user_path()
        .map_err(|error| format!("讀取目前 User PATH 失敗：{}", error.py_message))?;
    if current != restored {
        ctx.p
            .registry
            .set_user_path(restored.as_ref())
            .map_err(|error| format!("還原 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
        ctx.p
            .registry
            .broadcast_environment_change()
            .map_err(|error| format!("廣播 WM_SETTINGCHANGE 失敗：{}", error.py_message))?;
    }
    ctx.p
        .fs
        .remove_file(&backup_path)
        .map_err(|error| format!("移除已還原的 User PATH 備份失敗：{}", error.py_message))?;
    ctx.p
        .fs
        .sync_dir(&root.root)
        .map_err(|error| format!("同步 User PATH 回滾狀態失敗：{}", error.py_message))?;
    Ok(true)
}

fn expand_environment(value: &str, env: &sw_proto::runtime_paths::EnvSnapshot) -> String {
    let mut expanded = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        expanded.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('%') else {
            expanded.push_str(&rest[start..]);
            return expanded;
        };
        let key = &after_start[..end];
        if key.is_empty() {
            expanded.push_str("%%");
        } else if let Some(replacement) = env.get(key) {
            expanded.push_str(replacement);
        } else {
            expanded.push_str(&rest[start..=start + end + 1]);
        }
        rest = &after_start[end + 1..];
    }
    expanded.push_str(rest);
    expanded
}

#[cfg(test)]
mod tests {
    use super::{encode_path_backup, reorder_user_path, restore_path_backup, UserPathValue};

    #[test]
    fn bundle_path_moves_ahead_of_old_install_and_keeps_unrelated_entries() {
        let plan = reorder_user_path(
            Some(r"C:\Users\Paul\serialwrap\bin;C:\Windows\System32;C:\Tools"),
            r"C:\Users\Paul\Programs\serialwrap\bin",
            &[true, false, false],
        );
        assert_eq!(
            plan.value,
            r"C:\Users\Paul\Programs\serialwrap\bin;C:\Users\Paul\serialwrap\bin;C:\Windows\System32;C:\Tools"
        );
        assert!(plan.changed);
        assert_eq!(plan.shadowed, [r"C:\Users\Paul\serialwrap\bin"]);
    }

    #[test]
    fn path_reorder_is_idempotent_and_only_deduplicates_same_directory() {
        let original = r"C:\Windows\System32;C:\Apps\serialwrap\bin;C:\Old\serialwrap\bin;C:\Old\SERIALWRAP\BIN\";
        let plan = reorder_user_path(
            Some(original),
            r"C:\Apps\serialwrap\bin",
            &[false, true, true, true],
        );
        assert_eq!(
            plan.value,
            r"C:\Windows\System32;C:\Apps\serialwrap\bin;C:\Old\serialwrap\bin"
        );
        assert!(plan.changed, "同一舊目錄重複時必須移除重複項");
        assert_eq!(plan.shadowed, [r"C:\Old\serialwrap\bin"]);
        let repeated = reorder_user_path(
            Some(&plan.value),
            r"C:\Apps\serialwrap\bin",
            &[false, true, true],
        );
        assert_eq!(repeated.value, plan.value);
        assert!(!repeated.changed, "第二次執行須冪等");
    }

    #[test]
    fn path_backup_round_trip_restores_exact_value_and_registry_kind() {
        let original = UserPathValue {
            value: r"%USERPROFILE%\bin;;C:\Windows".to_string(),
            expandable: true,
        };
        let encoded = encode_path_backup(Some(&original));
        assert_eq!(restore_path_backup(&encoded).expect("backup parse"), Some(original));
    }

    #[test]
    fn path_backup_round_trip_restores_absent_registry_value() {
        let encoded = encode_path_backup(None);
        assert_eq!(restore_path_backup(&encoded).expect("backup parse"), None);
    }
}
