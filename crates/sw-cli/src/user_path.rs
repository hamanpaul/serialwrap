//! Windows 使用者 PATH 重排與回復資料；演算法本身不依賴 Windows，可在 Linux 測試。

use std::path::{Path, PathBuf};

use crate::ctx::CliCtx;
use crate::install_layout::InstallRoot;
use sw_proto::pyjson::{PyDict, PyValue};
use sw_pal::device_source::windows_model::UserPathValue as RegistryPathValue;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathPlan {
    pub value: String,
    pub changed: bool,
    pub shadowed: Vec<String>,
}

pub type UserPathValue = RegistryPathValue;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathProbe {
    /// 已展開環境變數、去除外層引號並正規化分隔符後的目錄身分。
    pub normalized_directory: String,
    pub contains_serialwrap_exe: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PathBackup {
    original: Option<UserPathValue>,
    applied: Option<UserPathValue>,
    bundle_version: Option<String>,
    transaction_id: Option<String>,
    bundle_bin: String,
    bundle_was_present: bool,
    external_edits: bool,
    broadcast_pending: bool,
    restore_pending: bool,
    restore_to_defined: bool,
    restore_broadcast_pending: bool,
    restore_to: Option<UserPathValue>,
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
        if let Some(first_old) = entries
            .iter()
            .position(|entry| entry.has_exe && !entry.is_bundle)
            .filter(|first_old| *first_old < position)
        {
            let entry = entries.remove(position);
            entries.insert(first_old, entry);
        }
    } else {
        let insert_at = entries
            .iter()
            .position(|entry| entry.has_exe && !entry.is_bundle)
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

const PATH_BACKUP_NAME: &str = "user-path-backup.json";

fn optional_path_value(value: Option<&PyValue>, field: &str) -> Result<Option<UserPathValue>, String> {
    match value {
        None | Some(PyValue::Null) => Ok(None),
        Some(PyValue::Dict(value)) => {
            let Some(PyValue::Str(path)) = value.get("value") else {
                return Err(format!("PATH 備份缺少 {field}.value"));
            };
            let Some(PyValue::Bool(expandable)) = value.get("expandable") else {
                return Err(format!("PATH 備份缺少 {field}.expandable"));
            };
            Ok(Some(UserPathValue {
                value: path.clone(),
                expandable: *expandable,
            }))
        }
        Some(_) => Err(format!("PATH 備份欄位 {field} 格式錯誤")),
    }
}

fn path_value(value: Option<&UserPathValue>) -> PyValue {
    let Some(value) = value else {
        return PyValue::Null;
    };
    let mut result = PyDict::new();
    result.insert("expandable", PyValue::Bool(value.expandable));
    result.insert("value", PyValue::Str(value.value.clone()));
    PyValue::Dict(result)
}

fn encode_path_receipt(receipt: &PathBackup) -> String {
    use sw_proto::pyjson::{dumps, PyValue, CLI_STDOUT};

    let mut value = PyDict::new();
    match &receipt.original {
        Some(original) => {
            value.insert("present", PyValue::Bool(true));
            value.insert("value", PyValue::Str(original.value.clone()));
            value.insert("expandable", PyValue::Bool(original.expandable));
        }
        None => value.insert("present", PyValue::Bool(false)),
    }
    value.insert("applied", path_value(receipt.applied.as_ref()));
    value.insert(
        "bundle_bin",
        PyValue::Str(receipt.bundle_bin.clone()),
    );
    value.insert(
        "bundle_version",
        receipt
            .bundle_version
            .as_ref()
            .map_or(PyValue::Null, |version| PyValue::Str(version.clone())),
    );
    value.insert(
        "bundle_was_present",
        PyValue::Bool(receipt.bundle_was_present),
    );
    value.insert(
        "broadcast_pending",
        PyValue::Bool(receipt.broadcast_pending),
    );
    value.insert(
        "external_edits",
        PyValue::Bool(receipt.external_edits),
    );
    value.insert(
        "receipt_version",
        PyValue::Str("2".to_string()),
    );
    value.insert(
        "restore_broadcast_pending",
        PyValue::Bool(receipt.restore_broadcast_pending),
    );
    value.insert(
        "restore_pending",
        PyValue::Bool(receipt.restore_pending),
    );
    value.insert(
        "restore_to_defined",
        PyValue::Bool(receipt.restore_to_defined),
    );
    value.insert(
        "restore_to",
        path_value(receipt.restore_to.as_ref()),
    );
    value.insert(
        "transaction_id",
        receipt
            .transaction_id
            .as_ref()
            .map_or(PyValue::Null, |id| PyValue::Str(id.clone())),
    );
    dumps(&PyValue::Dict(value), &CLI_STDOUT)
}

fn decode_path_receipt(encoded: &str) -> Result<PathBackup, String> {
    use sw_proto::pyjson::{loads, PyValue};

    let original = restore_path_backup(encoded)?;
    let PyValue::Dict(value) = loads(encoded).map_err(|error| error.to_string())? else {
        return Err("PATH 備份不是 JSON 物件".into());
    };
    if value.get("receipt_version").is_none() {
        return Ok(PathBackup {
            original,
            applied: None,
            bundle_version: None,
            transaction_id: None,
            bundle_bin: String::new(),
            bundle_was_present: false,
            external_edits: false,
            broadcast_pending: false,
            restore_pending: false,
            restore_to_defined: false,
            restore_broadcast_pending: false,
            restore_to: None,
        });
    }
    let string = |name: &str| -> Result<Option<String>, String> {
        match value.get(name) {
            None | Some(PyValue::Null) => Ok(None),
            Some(PyValue::Str(text)) => Ok(Some(text.clone())),
            Some(_) => Err(format!("PATH 備份欄位 {name} 格式錯誤")),
        }
    };
    let boolean = |name: &str| -> Result<bool, String> {
        match value.get(name) {
            Some(PyValue::Bool(flag)) => Ok(*flag),
            _ => Err(format!("PATH 備份缺少布林欄位 {name}")),
        }
    };
    Ok(PathBackup {
        original,
        applied: optional_path_value(value.get("applied"), "applied")?,
        bundle_version: string("bundle_version")?,
        transaction_id: string("transaction_id")?,
        bundle_bin: string("bundle_bin")?.unwrap_or_default(),
        bundle_was_present: boolean("bundle_was_present")?,
        external_edits: boolean("external_edits")?,
        broadcast_pending: boolean("broadcast_pending")?,
        restore_pending: boolean("restore_pending")?,
        restore_to_defined: boolean("restore_to_defined")?,
        restore_broadcast_pending: boolean("restore_broadcast_pending")?,
        restore_to: optional_path_value(value.get("restore_to"), "restore_to")?,
    })
}

fn read_path_receipt(ctx: &CliCtx<'_>, path: &Path) -> Result<Option<PathBackup>, String> {
    if !ctx.p.fs.exists(path) {
        return Ok(None);
    }
    let bytes = ctx
        .p
        .fs
        .read(path)
        .map_err(|error| format!("讀取 User PATH 備份失敗：{}", error.py_message))?;
    let encoded = std::str::from_utf8(&bytes).map_err(|error| error.to_string())?;
    decode_path_receipt(encoded).map(Some)
}

fn write_path_receipt(
    ctx: &CliCtx<'_>,
    root: &InstallRoot,
    receipt: &PathBackup,
) -> Result<(), String> {
    let path = root.root.join(PATH_BACKUP_NAME);
    let encoded = encode_path_receipt(receipt);
    ctx.p
        .fs
        .atomic_write(&path, encoded.as_bytes(), None)
        .map_err(|error| format!("儲存原 User PATH 失敗：{}", error.py_message))?;
    ctx.p
        .fs
        .sync_dir(&root.root)
        .map_err(|error| format!("同步 User PATH 備份失敗：{}", error.py_message))
}

fn remove_path_receipt(ctx: &CliCtx<'_>, root: &InstallRoot) -> Result<(), String> {
    let path = root.root.join(PATH_BACKUP_NAME);
    ctx.p
        .fs
        .remove_file(&path)
        .map_err(|error| format!("移除已使用的 User PATH 備份失敗：{}", error.py_message))?;
    ctx.p
        .fs
        .sync_dir(&root.root)
        .map_err(|error| format!("同步 User PATH 回滾狀態失敗：{}", error.py_message))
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

fn current_bundle_version(root: &InstallRoot) -> Result<Option<String>, String> {
    crate::install_layout::read_current(root)
        .map(|current| current.map(|current| current.bundle_version))
        .map_err(|error| error.to_string())
}

fn hydrate_legacy_receipt(
    ctx: &CliCtx<'_>,
    receipt: &mut PathBackup,
    bundle_bin: &str,
    current: Option<&UserPathValue>,
    bundle_version: Option<String>,
) {
    let probes = path_probes(ctx, receipt.original.as_ref().map(|value| value.value.as_str()));
    let plan = reorder_user_path(
        receipt.original.as_ref().map(|value| value.value.as_str()),
        bundle_bin,
        &probes,
    );
    receipt.bundle_bin = bundle_bin.to_string();
    receipt.bundle_was_present = probes
        .iter()
        .any(|probe| probe.normalized_directory == normalize_windows_path(bundle_bin));
    receipt.applied = Some(UserPathValue {
        value: plan.value,
        expandable: receipt
            .original
            .as_ref()
            .is_some_and(|value| value.expandable),
    });
    receipt.external_edits = current != receipt.applied.as_ref();
    receipt.bundle_version = bundle_version;
}

fn resume_pending_apply(
    ctx: &CliCtx<'_>,
    root: &InstallRoot,
    receipt: &mut PathBackup,
) -> Result<Vec<String>, String> {
    let original_text = receipt.original.as_ref().map(|value| value.value.as_str());
    let shadowed = reorder_user_path(
        original_text,
        &receipt.bundle_bin,
        &path_probes(ctx, original_text),
    )
    .shadowed;
    let current = ctx
        .p
        .registry
        .user_path()
        .map_err(|error| format!("讀取目前 User PATH 失敗：{}", error.py_message))?;
    let target = receipt
        .applied
        .as_ref()
        .ok_or_else(|| "PATH 備份缺少待套用值".to_string())?;
    if current != Some(target.clone()) {
        if current != receipt.original {
            return Err("上次 PATH 變更後又有外部修改；保留目前值，未覆寫使用者變更".into());
        }
        ctx.p
            .registry
            .set_user_path(Some(target))
            .map_err(|error| format!("重試寫入 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
    }
    ctx.p
        .registry
        .broadcast_environment_change()
        .map_err(|error| format!("重試廣播 WM_SETTINGCHANGE 失敗：{}", error.py_message))?;
    receipt.broadcast_pending = false;
    write_path_receipt(ctx, root, receipt)?;
    Ok(shadowed)
}

fn remove_inserted_bundle_path(
    ctx: &CliCtx<'_>,
    current: Option<&UserPathValue>,
    receipt: &PathBackup,
) -> Option<UserPathValue> {
    let current = current?;
    if receipt.bundle_was_present {
        return Some(current.clone());
    }
    let bundle_key = normalize_windows_path(&expand_environment(&receipt.bundle_bin, &ctx.env));
    let mut removed = false;
    let entries = current
        .value
        .split(';')
        .filter_map(|entry| {
            let expanded = expand_environment(entry, &ctx.env);
            if !removed && normalize_windows_path(&expanded) == bundle_key {
                removed = true;
                None
            } else {
                Some(entry.to_string())
            }
        })
        .collect::<Vec<_>>();
    if !removed {
        return Some(current.clone());
    }
    let value = entries.join(";");
    if value.is_empty() && receipt.original.is_none() {
        None
    } else {
        Some(UserPathValue {
            value,
            expandable: current.expandable,
        })
    }
}

/// 將目前 bundle 的 `bin` 放到 HKCU User PATH 中所有舊 serialwrap 安裝之前。
/// 回傳被排到後面的舊安裝路徑；已符合時不寫登錄檔。
pub fn ensure_user_path(ctx: &CliCtx<'_>, root: &InstallRoot) -> Result<Option<Vec<String>>, String> {
    ensure_user_path_for_transaction(ctx, root, None)
}

pub(crate) fn ensure_user_path_for_transaction(
    ctx: &CliCtx<'_>,
    root: &InstallRoot,
    transaction_id: Option<&str>,
) -> Result<Option<Vec<String>>, String> {
    if ctx.p.caps.path_flavor != sw_pal::PalPathFlavor::Windows {
        return Ok(None);
    }
    if !ctx.p.fs.exists(&root.bin.join("serialwrap.exe")) {
        return Ok(None);
    }
    let bundle_bin = root.bin.to_string_lossy().into_owned();
    let backup_path = root.root.join(PATH_BACKUP_NAME);
    let bundle_version = current_bundle_version(root)?;
    let mut receipt = read_path_receipt(ctx, &backup_path)?;
    let current = ctx
        .p
        .registry
        .user_path()
        .map_err(|error| format!("讀取 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
    let mut resumed_shadowed = None;
    if let Some(receipt) = receipt.as_mut() {
        if receipt.bundle_bin.is_empty() {
            hydrate_legacy_receipt(
                ctx,
                receipt,
                &bundle_bin,
                current.as_ref(),
                bundle_version.clone(),
            );
        }
        if receipt.restore_pending {
            resume_pending_restore(ctx, root, receipt)?;
            finalize_user_path_restore(ctx, root)?;
            return Ok(None);
        }
        if receipt.broadcast_pending {
            resumed_shadowed = Some(resume_pending_apply(ctx, root, receipt)?);
            if bundle_version.is_some() && receipt.bundle_version == bundle_version {
                return Ok(resumed_shadowed);
            }
        }
    }
    let original_text = current.as_ref().map(|value| value.value.as_str());
    let probes = path_probes(ctx, original_text);
    let plan = reorder_user_path(original_text, &bundle_bin, &probes);
    let desired = Some(UserPathValue {
        value: plan.value.clone(),
        expandable: current.as_ref().is_some_and(|value| value.expandable),
    });
    let same_version = receipt
        .as_ref()
        .zip(bundle_version.as_ref())
        .is_some_and(|(previous, version)| previous.bundle_version.as_ref() == Some(version));
    let (original, bundle_was_present, external_edits, previous_applied, previous_transaction) =
        if same_version {
            let previous = receipt.as_ref().expect("same-version PATH receipt");
            (
                previous.original.clone(),
                previous.bundle_was_present,
                previous.external_edits || previous.applied.as_ref() != current.as_ref(),
                previous.applied.clone(),
                previous.transaction_id.clone(),
            )
        } else {
            (
                current.clone(),
                probes
                    .iter()
                    .any(|probe| probe.normalized_directory == normalize_windows_path(&bundle_bin)),
                false,
                current.clone(),
                None,
            )
        };
    let applied = if plan.changed {
        desired.clone()
    } else if same_version {
        previous_applied.or_else(|| current.clone())
    } else {
        current.clone()
    };
    let mut receipt = PathBackup {
        original,
        applied,
        bundle_version: bundle_version.clone(),
        transaction_id: transaction_id.map(str::to_string).or(previous_transaction),
        bundle_bin,
        bundle_was_present,
        external_edits,
        broadcast_pending: plan.changed,
        restore_pending: false,
        restore_to_defined: false,
        restore_broadcast_pending: false,
        restore_to: None,
    };
    write_path_receipt(ctx, root, &receipt)?;
    if !plan.changed {
        return Ok(resumed_shadowed);
    }
    ctx.p
        .registry
        .set_user_path(desired.as_ref())
        .map_err(|error| format!("寫入 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
    ctx.p
        .registry
        .broadcast_environment_change()
        .map_err(|error| format!("廣播 WM_SETTINGCHANGE 失敗：{}", error.py_message))?;
    receipt.broadcast_pending = false;
    write_path_receipt(ctx, root, &receipt)?;
    Ok(Some(plan.shadowed))
}

/// 回滾成功後還原安裝前的 User PATH 與登錄型別，並清除已使用的備份。
pub fn restore_user_path(ctx: &CliCtx<'_>, root: &InstallRoot) -> Result<bool, String> {
    if ctx.p.caps.path_flavor != sw_pal::PalPathFlavor::Windows {
        return Ok(false);
    }
    let backup_path = root.root.join(PATH_BACKUP_NAME);
    let Some(mut receipt) = read_path_receipt(ctx, &backup_path)? else {
        return Ok(false);
    };
    let current = ctx
        .p
        .registry
        .user_path()
        .map_err(|error| format!("讀取目前 User PATH 失敗：{}", error.py_message))?;
    if receipt.bundle_bin.is_empty() {
        hydrate_legacy_receipt(
            ctx,
            &mut receipt,
            &root.bin.to_string_lossy(),
            current.as_ref(),
            current_bundle_version(root)?,
        );
    }
    if receipt.restore_pending {
        resume_pending_restore(ctx, root, &mut receipt)?;
        return Ok(true);
    }
    if current == receipt.original && !receipt.broadcast_pending {
        remove_path_receipt(ctx, root)?;
        return Ok(true);
    }
    let target = if !receipt.external_edits && current == receipt.applied {
        receipt.original.clone()
    } else {
        remove_inserted_bundle_path(ctx, current.as_ref(), &receipt)
    };
    if current == target {
        remove_path_receipt(ctx, root)?;
        return Ok(true);
    }
    receipt.broadcast_pending = false;
    receipt.restore_pending = true;
    receipt.restore_to_defined = true;
    receipt.restore_broadcast_pending = true;
    receipt.restore_to = target.clone();
    write_path_receipt(ctx, root, &receipt)?;
    let registry_target = target.as_ref().map(|value| RegistryPathValue {
        value: value.value.clone(),
        expandable: value.expandable,
    });
    ctx.p
        .registry
        .set_user_path(registry_target.as_ref())
        .map_err(|error| format!("還原 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
    ctx.p
        .registry
        .broadcast_environment_change()
        .map_err(|error| format!("廣播 WM_SETTINGCHANGE 失敗：{}", error.py_message))?;
    receipt.restore_broadcast_pending = false;
    write_path_receipt(ctx, root, &receipt)?;
    Ok(true)
}

fn resume_pending_restore(
    ctx: &CliCtx<'_>,
    root: &InstallRoot,
    receipt: &mut PathBackup,
) -> Result<(), String> {
    if !receipt.restore_to_defined {
        return Err("PATH 備份缺少待還原值".into());
    }
    let target = receipt.restore_to.clone();
    let current = ctx
        .p
        .registry
        .user_path()
        .map_err(|error| format!("讀取目前 User PATH 失敗：{}", error.py_message))?;
    if current != target {
        if current != receipt.applied && current != receipt.original {
            return Err("PATH 回滾期間出現外部修改；保留目前值，未覆寫使用者變更".into());
        }
        let registry_target = target.as_ref().map(|value| RegistryPathValue {
            value: value.value.clone(),
            expandable: value.expandable,
        });
        ctx.p
            .registry
            .set_user_path(registry_target.as_ref())
            .map_err(|error| format!("重試還原 HKCU\\Environment\\Path 失敗：{}", error.py_message))?;
    }
    if receipt.restore_broadcast_pending {
        ctx.p
            .registry
            .broadcast_environment_change()
            .map_err(|error| format!("重試廣播 WM_SETTINGCHANGE 失敗：{}", error.py_message))?;
        receipt.restore_broadcast_pending = false;
        write_path_receipt(ctx, root, receipt)?;
    }
    Ok(())
}

pub(crate) fn finalize_user_path_restore(
    ctx: &CliCtx<'_>,
    root: &InstallRoot,
) -> Result<(), String> {
    let path = root.root.join(PATH_BACKUP_NAME);
    let Some(receipt) = read_path_receipt(ctx, &path)? else {
        return Ok(());
    };
    if receipt.restore_pending && !receipt.restore_broadcast_pending {
        remove_path_receipt(ctx, root)?;
    }
    Ok(())
}

pub(crate) fn recover_install_transaction_path(
    ctx: &CliCtx<'_>,
    root: &InstallRoot,
    op: &str,
    from: Option<&str>,
    to: &str,
    transaction_id: Option<&str>,
) -> Result<(), String> {
    let path = root.root.join(PATH_BACKUP_NAME);
    let Some(mut receipt) = read_path_receipt(ctx, &path)? else {
        return Ok(());
    };
    if matches!(op, "install" | "update")
        && transaction_id.is_some()
        && receipt.transaction_id.as_deref() == transaction_id
        && receipt.bundle_version.as_deref() == Some(to)
    {
        if restore_user_path(ctx, root)? {
            finalize_user_path_restore(ctx, root)?;
        }
        return Ok(());
    }
    if op == "rollback"
        && receipt.restore_pending
        && receipt.bundle_version.as_deref() == from
    {
        if !receipt.restore_to_defined {
            return Err("PATH 回滾復原缺少待還原值".into());
        }
        let current = ctx
            .p
            .registry
            .user_path()
            .map_err(|error| format!("讀取目前 User PATH 失敗：{}", error.py_message))?;
        if current == receipt.restore_to {
            let registry_target = receipt.applied.as_ref().map(|target| RegistryPathValue {
                value: target.value.clone(),
                expandable: target.expandable,
            });
            ctx.p
                .registry
                .set_user_path(registry_target.as_ref())
                .map_err(|error| format!("復原 PATH 回滾失敗：{}", error.py_message))?;
            ctx.p
                .registry
                .broadcast_environment_change()
                .map_err(|error| format!("復原 PATH 廣播失敗：{}", error.py_message))?;
        } else if current != receipt.applied {
            // 交易中斷後 PATH 已再次被使用者改動；保留新值，避免復原覆蓋外部修改。
            receipt.external_edits = true;
        }
        receipt.restore_pending = false;
        receipt.restore_to_defined = false;
        receipt.restore_broadcast_pending = false;
        receipt.restore_to = None;
        write_path_receipt(ctx, root, &receipt)?;
    }
    Ok(())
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
            r"C:\Windows\System32;C:\Apps\serialwrap\bin;C:\Old\serialwrap\bin"
        );
        assert!(plan.changed, "同一舊目錄重複時必須移除重複項");
        assert_eq!(plan.shadowed, [r"C:\Old\serialwrap\bin"]);
        let repeated = reorder_user_path(
            Some(&plan.value),
            r"C:\Apps\serialwrap\bin",
            &[
                probe(r"C:\Windows\System32", false),
                probe(r"C:\Apps\serialwrap\bin", true),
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
