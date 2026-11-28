//! Windows 使用者 PATH 重排與人工還原紀錄；演算法本身不依賴 Windows，可在 Linux 測試。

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

pub type UserPathValue = RegistryPathValue;

/// PowerShell 單引號字面值中會終止字串的五種字元。
pub const POWERSHELL_SINGLE_QUOTE_CHARS: [char; 5] = ['\'', '‘', '’', '‚', '‛'];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathProbe {
    /// 已展開環境變數、去除外層引號並正規化分隔符後的目錄身分。
    pub normalized_directory: String,
    pub contains_serialwrap_exe: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPathUpdate {
    pub changed: bool,
    pub shadowed: Vec<String>,
    pub record_path: PathBuf,
}

pub fn reorder_user_path(
    original: Option<&str>,
    bundle_bin: &str,
    probes: &[PathProbe],
) -> PathPlan {
    #[derive(Clone)]
    struct Entry {
        value: String,
        has_exe: bool,
        is_bundle: bool,
    }

    let raw_entries: Vec<&str> = original.map(|value| value.split(';').collect()).unwrap_or_default();
    let mut entries = Vec::with_capacity(raw_entries.len() + 1);
    let mut seen = std::collections::HashSet::new();
    let bundle_key = normalize_windows_path(bundle_bin);
    for (index, value) in raw_entries.into_iter().enumerate() {
        let normalized = probes
            .get(index)
            .map(|probe| normalize_windows_path(&probe.normalized_directory))
            .unwrap_or_else(|| normalize_windows_path(value));
        if !normalized.is_empty() && !seen.insert(normalized) {
            continue;
        }
        let normalized_directory = probes
            .get(index)
            .map(|probe| normalize_windows_path(&probe.normalized_directory))
            .unwrap_or_else(|| normalize_windows_path(value));
        entries.push(Entry {
            value: value.to_string(),
            is_bundle: normalized_directory == bundle_key,
            has_exe: probes
                .get(index)
                .is_some_and(|probe| probe.contains_serialwrap_exe),
        });
    }

    let bundle_position = entries
        .iter()
        .position(|entry| entry.is_bundle);
    let bundle_entry = Entry {
        value: bundle_bin.to_string(),
        has_exe: true,
        is_bundle: true,
    };
    let old_install_positions: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| (entry.has_exe && !entry.is_bundle).then_some(index))
        .collect();
    let shadowed = old_install_positions
        .iter()
        .map(|index| entries[*index].value.clone())
        .collect();

    if let Some(position) = bundle_position {
        let entry = entries.remove(position);
        entries.insert(0, entry);
    } else {
        entries.insert(0, bundle_entry);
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
    let mut normalized = path.trim().trim_matches('"').replace('/', "\\");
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

const PATH_RECORD_NAME: &str = "user-path-original.json";

pub fn user_path_record_path(root: &InstallRoot) -> PathBuf {
    root.root.join(PATH_RECORD_NAME)
}

fn escape_powershell_single_quoted_literal(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if POWERSHELL_SINGLE_QUOTE_CHARS.contains(&character) {
            escaped.push(character);
        }
        escaped.push(character);
    }
    escaped
}

/// 產生不依賴目前 PATH 的 Windows setup 重試命令。
pub fn setup_retry_commands(root: &InstallRoot) -> String {
    let executable_path = root.bin.join("serialwrap.exe");
    let executable = std::path::absolute(&executable_path)
        .unwrap_or(executable_path)
        .display()
        .to_string();
    let powershell_literal = escape_powershell_single_quoted_literal(&executable);
    format!("PowerShell：\n& '{powershell_literal}' setup\n{executable}")
}

fn path_probes(ctx: &CliCtx<'_>, original: Option<&str>) -> Vec<PathProbe> {
    original
        .map(|value| {
            value
                .split(';')
                .map(|entry| {
                    let expanded = expand_environment(entry, &ctx.env);
                    let directory = expanded.trim().trim_matches('"');
                    PathProbe {
                        normalized_directory: normalize_windows_path(directory),
                        contains_serialwrap_exe: !directory.is_empty()
                            && ctx
                                .p
                                .fs
                                .exists(&PathBuf::from(directory).join("serialwrap.exe")),
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

fn record_original_user_path_once(
    ctx: &CliCtx<'_>,
    root: &InstallRoot,
    original: Option<&UserPathValue>,
) -> Result<(), String> {
    let path = user_path_record_path(root);
    if ctx.p.fs.exists(&path) {
        return Ok(());
    }
    let encoded = encode_path_backup(original);
    ctx.p
        .fs
        .atomic_write(&path, encoded.as_bytes(), None)
        .map_err(|error| format!("儲存首次調整前的 User PATH 失敗：{}", error.py_message))?;
    ctx.p
        .fs
        .sync_dir(&root.root)
        .map_err(|error| format!("同步首次 User PATH 紀錄失敗：{}", error.py_message))
}

/// 從目前的 User PATH 重算調整；第一次實際變更前只記錄一次原始值與登錄型別。
pub fn ensure_user_path(
    ctx: &CliCtx<'_>,
    root: &InstallRoot,
) -> Result<Option<UserPathUpdate>, String> {
    if ctx.p.caps.path_flavor != sw_pal::PalPathFlavor::Windows {
        return Ok(None);
    }
    if !ctx.p.fs.exists(&root.bin.join("serialwrap.exe")) {
        return Ok(None);
    }

    let bundle_bin = root.bin.to_string_lossy().into_owned();
    let current = ctx
        .p
        .registry
        .user_path()
        .map_err(|error| format!("讀取 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
    let original_text = current.as_ref().map(|value| value.value.as_str());
    let plan = reorder_user_path(
        original_text,
        &bundle_bin,
        &path_probes(ctx, original_text),
    );
    let record_path = user_path_record_path(root);

    if plan.changed {
        record_original_user_path_once(ctx, root, current.as_ref())?;
        let desired = UserPathValue {
            value: plan.value,
            expandable: current.as_ref().is_some_and(|value| value.expandable),
        };
        ctx.p
            .registry
            .set_user_path(Some(&desired))
            .map_err(|error| format!("寫入 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
    }

    // 無 pending 狀態：每次 setup 都廣播一次，讓廣播失敗後的重跑可以補足通知。
    ctx.p
        .registry
        .broadcast_environment_change()
        .map_err(|error| format!("廣播 WM_SETTINGCHANGE 失敗：{}", error.py_message))?;

    let record_exists = ctx.p.fs.exists(&record_path);
    if plan.changed || record_exists {
        Ok(Some(UserPathUpdate {
            changed: plan.changed,
            shadowed: plan.shadowed,
            record_path,
        }))
    } else {
        Ok(None)
    }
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
    use super::{
        encode_path_backup, normalize_windows_path, reorder_user_path, restore_path_backup,
        PathProbe, UserPathValue,
    };

    fn probe(path: &str, contains_serialwrap_exe: bool) -> PathProbe {
        PathProbe {
            normalized_directory: normalize_windows_path(path),
            contains_serialwrap_exe,
        }
    }

    #[test]
    fn bundle_path_moves_ahead_of_old_install_and_keeps_unrelated_entries() {
        let plan = reorder_user_path(
            Some(r"C:\Users\Paul\serialwrap\bin;C:\Windows\System32;C:\Tools"),
            r"C:\Users\Paul\Programs\serialwrap\bin",
            &[
                probe(r"C:\Users\Paul\serialwrap\bin", true),
                probe(r"C:\Windows\System32", false),
                probe(r"C:\Tools", false),
            ],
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
            &[
                probe(r"C:\Windows\System32", false),
                probe(r"C:\Apps\serialwrap\bin", true),
                probe(r"C:\Old\serialwrap\bin", true),
                probe(r"C:\Old\SERIALWRAP\BIN\", true),
            ],
        );
        assert_eq!(
            plan.value,
            r"C:\Apps\serialwrap\bin;C:\Windows\System32;C:\Old\serialwrap\bin"
        );
        assert!(plan.changed, "受管目錄須排第一，且同一目錄重複項必須移除");
        assert_eq!(plan.shadowed, [r"C:\Old\serialwrap\bin"]);
        let repeated = reorder_user_path(
            Some(&plan.value),
            r"C:\Apps\serialwrap\bin",
            &[
                probe(r"C:\Apps\serialwrap\bin", true),
                probe(r"C:\Windows\System32", false),
                probe(r"C:\Old\serialwrap\bin", true),
            ],
        );
        assert_eq!(repeated.value, plan.value);
        assert!(!repeated.changed, "第二次執行須冪等");
    }

    #[test]
    fn already_first_bundle_path_stays_ahead_of_old_install() {
        let original = r"C:\Apps\serialwrap\bin;C:\Tools;C:\Old\serialwrap\bin";
        let plan = reorder_user_path(
            Some(original),
            r"C:\Apps\serialwrap\bin",
            &[
                probe(r"C:\Apps\serialwrap\bin", true),
                probe(r"C:\Tools", false),
                probe(r"C:\Old\serialwrap\bin", true),
            ],
        );
        assert_eq!(plan.value, original);
        assert!(!plan.changed, "已在所有舊安裝前時不得改寫 PATH");
        assert_eq!(plan.shadowed, [r"C:\Old\serialwrap\bin"]);
    }

    #[test]
    fn expanded_and_quoted_bundle_path_is_not_added_twice() {
        let original = r#""%LOCALAPPDATA%\Programs\serialwrap\bin";C:\Tools"#;
        let plan = reorder_user_path(
            Some(original),
            r"C:\Users\Paul\AppData\Local\Programs\serialwrap\bin",
            &[
                probe(
                    r"C:\Users\Paul\AppData\Local\Programs\serialwrap\bin",
                    true,
                ),
                probe(r"C:\Tools", false),
            ],
        );
        assert_eq!(plan.value, original);
        assert!(!plan.changed);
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
