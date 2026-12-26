//! issue 228：停止後的唯讀 proc 快照；不送訊號、不等待、不推測 USB 根因。
use std::io;

/// 不可讀與已停止分開，避免把權限不足當成成功停止。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopProbe {
    pub status: &'static str,
    pub state: Option<char>,
    pub wchan: Option<String>,
    /// 只有 pending SIGKILL 是正向證據；沒有 pending 不代表從未送過。
    pub sigkill_sent: Option<bool>,
    pub unavailable: Option<&'static str>,
}

impl StopProbe {
    pub fn unavailable(reason: &'static str) -> Self {
        Self {
            status: "unavailable",
            state: None,
            wchan: None,
            sigkill_sent: None,
            unavailable: Some(reason),
        }
    }

    fn stopped() -> Self {
        Self {
            status: "stopped",
            state: None,
            wchan: None,
            sigkill_sent: None,
            unavailable: None,
        }
    }

    /// 僅用於 doctor 分類：D 本身可能只是暫時等待，不能宣稱停不掉。
    pub fn stuck_after_kill(&self) -> bool {
        self.state == Some('D') && self.sigkill_sent == Some(true)
    }
}

fn state(status: &str) -> Option<char> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("State:"))?
        .split_whitespace()
        .next()?
        .chars()
        .next()
        .filter(|c| "RSDZTtXxKWPIN".contains(*c))
}

/// 讀取器可替換，權限與消失競態測試不依賴執行者是否為 root。
pub fn read_stop_probe(mut read: impl FnMut(&str) -> io::Result<String>) -> StopProbe {
    let status = match read("status") {
        Ok(status) => status,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return StopProbe::stopped(),
        Err(e) => {
            return StopProbe::unavailable(if e.kind() == io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "status_unreadable"
            })
        }
    };
    if matches!(state(&status), Some('Z' | 'X' | 'x')) {
        return StopProbe::stopped();
    }
    let Some(first_state) = state(&status) else {
        return StopProbe::unavailable("status_invalid");
    };
    let mut result = StopProbe {
        status: "observed",
        state: Some(first_state),
        wchan: None,
        sigkill_sent: None,
        unavailable: None,
    };
    for label in ["SigPnd:", "ShdPnd:"] {
        if status
            .lines()
            .find_map(|line| line.strip_prefix(label))
            .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
            .is_some_and(|mask| mask & (1 << 8) != 0)
        {
            result.sigkill_sent = Some(true);
        }
    }
    match read("wchan") {
        Ok(wchan) if !wchan.trim().is_empty() && wchan.trim() != "0" => {
            result.wchan = Some(wchan.trim().to_string())
        }
        Ok(_) => result.unavailable = Some("wchan_hidden"),
        Err(e) => {
            result.unavailable = Some(if e.kind() == io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "wchan_unreadable"
            })
        }
    }
    // status 與 wchan 不是原子快照；結尾再確認，途中消失／成為殭屍一律已停止。
    match read("status") {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return StopProbe::stopped(),
        Err(_) => return StopProbe::unavailable("status_unreadable"),
        Ok(status) => match state(&status) {
            Some('Z' | 'X' | 'x') => return StopProbe::stopped(),
            Some(latest) => result.state = Some(latest),
            None => return StopProbe::unavailable("status_invalid"),
        },
    }
    result
}

/// PID 可能在停止等待或快照中被重用；前後都核對 stat 的 starttime。
/// 世代改變代表原行程已停止，讀不到身分則不回報另一個行程的狀態。
pub fn read_identity_stop_probe(
    expected: Option<u64>,
    mut read: impl FnMut(&str) -> io::Result<String>,
) -> StopProbe {
    fn verify(expected: Option<u64>, stat: io::Result<String>) -> Result<(), StopProbe> {
        let stat = match stat {
            Ok(stat) => stat,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(StopProbe::stopped()),
            Err(_) => return Err(StopProbe::unavailable("identity_unreadable")),
        };
        let actual = stat.rsplit_once(')').and_then(|(_, tail)| {
            let mut fields = tail.split_whitespace();
            let state = fields.next()?.chars().next().filter(|c| "RSDZTtXxKWPIN".contains(*c))?;
            let ticks = fields.nth(18)?.parse::<u64>().ok()?;
            Some((state, ticks))
        });
        match (expected, actual) {
            // 同一筆 stat 的世代與狀態都要核對，不能沿用較早 status 的 D。
            (Some(expected), Some((state, actual))) if expected == actual => {
                if matches!(state, 'Z' | 'X' | 'x') { Err(StopProbe::stopped()) } else { Ok(()) }
            }
            (Some(_), Some(_)) => Err(StopProbe::stopped()),
            _ => Err(StopProbe::unavailable("identity_unavailable")),
        }
    }
    if let Err(probe) = verify(expected, read("stat")) { return probe; }
    let probe = read_stop_probe(&mut read);
    if let Err(probe) = verify(expected, read("stat")) { return probe; }
    probe
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(ticks: u64) -> String {
        let mut fields = vec!["0".to_string(); 20];
        fields[0] = "D".into();
        fields[19] = ticks.to_string();
        format!("228 (serialwrapd) {}", fields.join(" "))
    }

    #[test]
    fn w1_w3_final_stat_dead_state_in_same_generation_is_stopped() {
        // V053-26ae292-1：兩次 status 都是 D，最後一筆 stat 才看到終止狀態。
        for dead in ['Z', 'X', 'x'] {
            let mut reads = Vec::new();
            let mut stat_reads = 0;
            let probe = read_identity_stop_probe(Some(123), |name| {
                reads.push(name.to_string());
                Ok(match name {
                    "stat" => {
                        stat_reads += 1;
                        if stat_reads == 2 {
                            stat(123).replacen(") D", &format!(") {dead}"), 1)
                        } else {
                            stat(123)
                        }
                    }
                    "status" => "State: D (disk sleep)\nSigPnd: 100\n".into(),
                    "wchan" => "usb_kill_urb".into(),
                    _ => panic!("非預期的 proc 欄位"),
                })
            });
            assert_eq!(reads, ["stat", "status", "wchan", "status", "stat"]);
            assert_eq!(probe.status, "stopped", "stat 最後狀態為 {dead}");
            assert_eq!(probe.state, None);
            assert_eq!(probe.wchan, None);
            assert_eq!(probe.sigkill_sent, None);
            assert!(!probe.stuck_after_kill());
        }
    }

    #[test]
    fn w1_w3_identity_change_before_or_during_snapshot_is_stopped() {
        for change_at in [0, 1] {
            let mut stat_reads = 0;
            let probe = read_identity_stop_probe(Some(123), |name| {
                Ok(match name {
                    "stat" => {
                        let ticks = if stat_reads >= change_at { 456 } else { 123 };
                        stat_reads += 1;
                        stat(ticks)
                    }
                    "status" => "State: D (disk sleep)\nSigPnd: 100\n".into(),
                    "wchan" => "usb_kill_urb".into(),
                    _ => panic!("非預期的 proc 欄位"),
                })
            });
            assert_eq!(probe.status, "stopped");
            assert_eq!(probe.state, None);
            assert!(!probe.stuck_after_kill());
        }
    }

    #[test]
    fn w3_identity_missing_or_unreadable_never_reports_new_process() {
        for fail_at in [0, 1] {
            for error in [io::ErrorKind::NotFound, io::ErrorKind::PermissionDenied] {
                let mut stat_reads = 0;
                let probe = read_identity_stop_probe(Some(123), |name| {
                    if name == "stat" {
                        let current = stat_reads;
                        stat_reads += 1;
                        return if current >= fail_at { Err(error.into()) } else { Ok(stat(123)) };
                    }
                    Ok(if name == "status" { "State: D (disk sleep)\nSigPnd: 100\n" } else { "usb_kill_urb" }.into())
                });
                let expected = if error == io::ErrorKind::NotFound { "stopped" } else { "unavailable" };
                assert_eq!(probe.status, expected);
                assert_eq!(probe.state, None);
            }
        }
        for (expected, contents) in [(None, stat(123)), (Some(123), "invalid".into())] {
            let probe = read_identity_stop_probe(expected, |_| Ok(contents.clone()));
            assert_eq!(probe.status, "unavailable");
            assert_eq!(probe.state, None);
        }
    }

    #[test]
    fn w1_identity_unchanged_retains_full_diagnostic() {
        let probe = read_identity_stop_probe(Some(123), |name| {
            Ok(match name {
                "stat" => stat(123),
                "status" => "State: D (disk sleep)\nShdPnd: 100\n".into(),
                _ => "usb_kill_urb".into(),
            })
        });
        assert!(probe.stuck_after_kill());
        assert_eq!(probe.wchan.as_deref(), Some("usb_kill_urb"));
    }

    #[test]
    fn w3_permission_denied_is_not_stopped() {
        let d = read_stop_probe(|_| Err(io::Error::from(io::ErrorKind::PermissionDenied)));
        assert_eq!(d.status, "unavailable");
        assert_eq!(d.unavailable, Some("permission_denied"));
        assert_eq!(d.state, None);
    }

    #[test]
    fn w3_disappearance_during_each_read_is_stopped() {
        for missing in 0..3 {
            let mut call = 0;
            let d = read_stop_probe(|name| {
                let index = call;
                call += 1;
                if index >= missing {
                    return Err(io::ErrorKind::NotFound.into());
                }
                Ok(if name == "status" {
                    "State: D (disk sleep)\nSigPnd: 100\n"
                } else {
                    "usb_kill_urb"
                }
                .into())
            });
            assert_eq!(d.status, "stopped");
            assert!(!d.stuck_after_kill());
        }
    }

    #[test]
    fn w1_w3_partial_wchan_and_no_pending_are_explicit() {
        let d = read_stop_probe(|name| {
            if name == "status" {
                Ok("State: D (disk sleep)\nSigPnd: 0\nShdPnd: 0\n".into())
            } else {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        });
        assert_eq!(d.state, Some('D'));
        assert_eq!(d.wchan, None);
        assert_eq!(d.sigkill_sent, None);
        assert!(!d.stuck_after_kill());
        assert_eq!(d.unavailable, Some("permission_denied"));
    }

    #[cfg(feature = "test-fakes")]
    #[test]
    fn w3_default_windows_probe_is_unavailable() {
        use crate::proc_scan::ProcScan;
        let probe = crate::fakes::FakeProcScan::new(Vec::new()).stop_probe(228);
        assert_eq!(probe.status, "unavailable");
        assert_eq!(probe.unavailable, Some("unsupported"));
        assert_eq!(probe.state, None);
    }

    #[cfg(windows)]
    #[test]
    fn w3_native_windows_stop_probe_is_explicitly_unsupported() {
        use crate::proc_scan::{ProcIdentity, ProcScan, WindowsProcScan};
        let scan = WindowsProcScan::new();
        for probe in [
            scan.stop_probe(228),
            scan.stop_probe_identity(&ProcIdentity { pid: 228, start_ticks: Some(123) }),
        ] {
            assert_eq!(probe.status, "unavailable");
            assert_eq!(probe.unavailable, Some("unsupported"));
            assert_eq!(probe.state, None);
            assert!(!probe.stuck_after_kill());
        }
    }
}
