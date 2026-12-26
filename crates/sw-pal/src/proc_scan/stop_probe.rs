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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn w3_default_windows_probe_is_unavailable() {
        use crate::proc_scan::ProcScan;
        let probe = crate::fakes::FakeProcScan::new(Vec::new()).stop_probe(228);
        assert_eq!(probe.status, "unavailable");
        assert_eq!(probe.unavailable, Some("unsupported"));
        assert_eq!(probe.state, None);
    }
}
