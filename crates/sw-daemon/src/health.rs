//! `health.ping`／`health.status` 回應組裝（arch §6.3、02 §7.1 key 順序；P5-T18）。
//!
//! 對照 Python `SerialwrapService.health()`：
//! `ok, pid, version, code_fingerprint, code_path, running, started_at, sessions, devices, commands, wal_path, mirror_path, wal, limits,
//! [warnings], multi_open, foreign_holders, multi_open_detail, [test_device_allowlist]`。
//! `multi_open` 系列對照 `multi_open.detect_multi_open`（#101）與 `serial_port.unknown_holder_devices()`（#11）。

use std::path::PathBuf;

use sw_pal::traits::HolderScanStatus;
use sw_proto::constants::{CMD_REJECT_BYTES, CMD_WARN_BYTES};
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyValue};

use crate::service::{int, Service};

/// `holders_status` 字串（Python 僅 `ok`／`permission`／`unknown`；`unsupported` 為 Windows PAL 專屬）。
/// `Partial` 只由 OD-48 的 `uart_holders_same_uid` 產生（health 不呼叫），為窮舉起見與 PermissionDenied 同樣回 `permission`。
fn status_str(s: HolderScanStatus) -> &'static str {
    match s {
        HolderScanStatus::Ok => "ok",
        HolderScanStatus::PartialOtherUid | HolderScanStatus::Partial => "permission",
        HolderScanStatus::Permission => "permission",
        HolderScanStatus::Unknown => "unknown",
        HolderScanStatus::Unsupported => "unsupported",
    }
}

/// `detect_multi_open` 等價：`(multi_open, daemons, holders{tty: pid}, holders_status)`。
fn detect_multi_open(
    svc: &Service,
    tty_paths: &[PathBuf],
) -> (bool, Vec<PyValue>, PyDict, &'static str) {
    let Ok(mut daemons) = svc.procs.serialwrapd_instances() else {
        return (false, Vec::new(), PyDict::new(), "unknown");
    };
    sw_proto::sort::stable_sort_by_key(&mut daemons, |d| d.pid);
    let multi_open = daemons.len() > 1;
    let rows: Vec<PyValue> = daemons
        .iter()
        .map(|d| {
            PyValue::Dict(pydict! {
                "pid" => i64::from(d.pid),
                "socket" => d.socket.clone().map(PyValue::from).unwrap_or(PyValue::Null),
            })
        })
        .collect();
    let mut holders = PyDict::new();
    // C8：同一請求共用已列舉的 pid 與 fd 身分；不跨請求沿用掃描。
    let daemon_pids: Vec<u32> = daemons.iter().map(|d| d.pid).collect();
    let mut pids = vec![None; tty_paths.len()];
    let status = svc.procs.visit_multi_open_holders(&daemon_pids, tty_paths, &mut |index, pid| {
        pids[index] = Some(pids[index].unwrap_or(0).max(pid));
    });
    for (tty, pid) in tty_paths.iter().zip(pids) {
        // Python `holders[tty] = pid`：同一 tty 多個持有者時保留最後一個（pid 升冪掃描）。
        if let Some(pid) = pid {
            holders.insert(&tty.to_string_lossy(), int(i128::from(pid)));
        }
    }
    // Python `detect_multi_open` 以固定 `/proc` 路徑掃描；Windows 無 `/proc` 時回 unknown 與空集合。
    // Windows PAL 雖可用 Toolhelp 列出行程，但該集合不是 Python 契約中的 `/proc` 掃描結果。
    if status == HolderScanStatus::Unsupported {
        return (false, Vec::new(), PyDict::new(), "unknown");
    }
    (multi_open, rows, holders, status_str(status))
}

/// `health.status` 回應（key 順序照 02 §7.1；含 OD-11 allowlist 顯示）。
pub fn health(svc: &Service) -> PyDict {
    let wal_health = svc.wal.health();
    let sessions = svc.manager.list_sessions();
    let devices = svc.manager.list_devices();
    let mut warnings: Vec<PyValue> = Vec::new();
    let catalog = svc.manager.profile_catalog();
    if catalog.load.profiles.is_empty() {
        warnings.push(PyValue::from("no_profiles_loaded"));
    }
    if devices.is_empty() {
        warnings.push(PyValue::from("no_devices_found"));
    }
    let mut result = pydict! {
        "ok" => true,
        "pid" => i64::from(svc.pid),
        "version" => svc.version.clone(),
        "code_fingerprint" => svc
            .code_fingerprint
            .clone()
            .map(PyValue::from)
            .unwrap_or(PyValue::Null),
        "code_path" => svc
            .code_path
            .clone()
            .map(PyValue::from)
            .unwrap_or(PyValue::Null),
        "running" => svc.is_running(),
        "started_at" => svc.started_at.clone(),
        "sessions" => int(sessions.len() as i128),
        "devices" => int(devices.len() as i128),
        "commands" => int(svc.registry.len() as i128),
        "wal_path" => svc.wal.wal_path().to_string_lossy().into_owned(),
        "mirror_path" => svc.wal.mirror_path().to_string_lossy().into_owned(),
        "wal" => wal_health.to_pydict(),
        "limits" => pydict! {
            "max_submit_cmd_bytes" => CMD_REJECT_BYTES,
            "warn_submit_cmd_bytes" => CMD_WARN_BYTES,
            "reject_error_code" => "CMD_TOO_LONG",
            "newline_error_code" => "CMD_CONTAINS_NEWLINE",
            "warning_code" => "CMD_LENGTH_WARNING",
            "newline_forbidden" => true,
        },
    };
    for (key, value) in catalog.status().0.iter() {
        result.insert(key, value.clone());
    }
    if !warnings.is_empty() {
        result.insert("warnings", PyValue::List(warnings));
    }

    let tty_paths = Service::attached_paths(&sessions);
    let (multi_open, daemons, mut foreign_holders, holders_status) =
        detect_multi_open(svc, &tty_paths);
    // #11：鎖後 holder 掃描不完整的裝置以物件回報 `{device, holder_unknown, pids?}`，其餘仍為 path→pid。
    for device in sw_pal::serial::unknown_holder_devices() {
        let mut entry = pydict! { "device" => device.clone(), "holder_unknown" => true };
        if let Some(pid) = foreign_holders.get(&device).cloned() {
            entry.insert("pids", PyValue::List(vec![pid]));
        }
        foreign_holders.insert(&device, PyValue::Dict(entry));
    }
    result.insert("multi_open", PyValue::Bool(multi_open));
    result.insert("foreign_holders", PyValue::Dict(foreign_holders));
    result.insert(
        "multi_open_detail",
        PyValue::Dict(pydict! { "daemons" => daemons, "holders_status" => holders_status }),
    );
    if let Some(allow) = &svc.allowlist {
        // SC-19：啟用時必須顯示（OD-11）；未啟用時不輸出此鍵。
        result.insert(
            "test_device_allowlist",
            PyValue::Dict(pydict! {
                "enabled" => true,
                "coms" => allow.coms.iter().cloned().map(PyValue::from).collect::<Vec<_>>(),
                "source" => allow.source,
            }),
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::status_str;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use sw_pal::proc_scan::{DaemonProc, ProcIdentity, ProcScan, ScanFailure};
    use sw_pal::traits::HolderScanStatus;

    /// 只提供逐路徑結果；批次合併必須走正式 trait 預設入口，不在替身重寫排序。
    struct PerPathScan {
        statuses: [HolderScanStatus; 2],
        calls: Mutex<Vec<PathBuf>>,
    }

    impl ProcScan for PerPathScan {
        fn serialwrapd_instances(&self) -> Result<Vec<DaemonProc>, ScanFailure> {
            panic!("同次請求的批次入口不得重新列舉 daemon")
        }

        fn serialwrapd_tty_holders(&self, paths: &[PathBuf]) -> (Vec<u32>, HolderScanStatus) {
            assert_eq!(paths.len(), 1);
            self.calls.lock().unwrap().push(paths[0].clone());
            let index = match paths[0].to_str().unwrap() {
                "/first" => 0,
                "/second" => 1,
                path => panic!("非預期的掃描路徑：{path}"),
            };
            (vec![11 * (index as u32 + 1)], self.statuses[index])
        }

        fn pid_alive(&self, _pid: u32) -> bool {
            panic!("批次入口不得另查 pid 存活")
        }

        fn identity_alive(&self, _id: &ProcIdentity) -> bool {
            panic!("批次入口不得另查行程身分")
        }
    }

    #[test]
    fn holder_scan_status_maps_to_contract_strings_and_priority() {
        assert_eq!(status_str(HolderScanStatus::Ok), "ok");
        assert_eq!(status_str(HolderScanStatus::PartialOtherUid), "permission");
        assert_eq!(status_str(HolderScanStatus::Partial), "permission");
        assert_eq!(status_str(HolderScanStatus::Permission), "permission");
        assert_eq!(status_str(HolderScanStatus::Unknown), "unknown");
        assert_eq!(status_str(HolderScanStatus::Unsupported), "unsupported");

        // 保留鎖定節點，直接驗正式批次入口。Python 權限錯誤優先於其他錯誤；
        // Unsupported 與 Partial 系列為 PAL 擴充，維持既有順位與同順位先到者。
        // 由高至低列出，先驗審查反例 Permission → Unknown。
        let groups: &[&[HolderScanStatus]] = &[
            &[HolderScanStatus::Permission, HolderScanStatus::PartialOtherUid, HolderScanStatus::Partial],
            &[HolderScanStatus::Unsupported],
            &[HolderScanStatus::Unknown],
            &[HolderScanStatus::Ok],
        ];
        let paths = [PathBuf::from("/first"), PathBuf::from("/second")];
        for (first_rank, first_group) in groups.iter().enumerate() {
            for &first in *first_group {
                for (second_rank, second_group) in groups.iter().enumerate() {
                    for &second in *second_group {
                        let scan = PerPathScan { statuses: [first, second], calls: Mutex::new(Vec::new()) };
                        let procs: &dyn ProcScan = &scan;
                        let mut holders = Vec::new();
                        let actual = procs.visit_multi_open_holders(&[11, 22], &paths, &mut |index, pid| {
                            holders.push((index, pid));
                        });
                        let expected = if second_rank < first_rank { second } else { first };
                        assert_eq!(actual, expected, "正式批次合併：{first:?} → {second:?}");
                        assert_eq!(status_str(actual), status_str(expected));
                        assert_eq!(*scan.calls.lock().unwrap(), paths);
                        assert_eq!(holders, [(0, 11), (1, 22)]);
                    }
                }
            }
        }
    }
}
