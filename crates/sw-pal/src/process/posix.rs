//! POSIX `execve` 委派。

use crate::traits::{posix_io_error, PalError, PalErrorKind, ProcessCtl};
use std::ffi::{CString, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeProcessCtl;

/// 目前環境加上 `added`：依鍵排序，同鍵以後者為準。
fn merged_environment(
    current: impl Iterator<Item = (OsString, OsString)>,
    added: &[(String, String)],
) -> Vec<(OsString, OsString)> {
    let mut rows: Vec<(OsString, OsString)> = current
        .chain(added.iter().map(|(key, value)| (OsString::from(key), OsString::from(value))))
        .collect();
    crate::ordered::stable_sort_by(&mut rows, |a, b| a.0.cmp(&b.0));
    // `later` 緊接在 `kept` 之後：同鍵時先換成後者的值，再移除這一列。
    rows.dedup_by(|later, kept| {
        let same = later.0 == kept.0;
        if same {
            std::mem::swap(later, kept);
        }
        same
    });
    rows
}

impl ProcessCtl for NativeProcessCtl {
    fn spawn_elevated(
        &self,
        _exe: &std::path::Path,
        _args: &[String],
    ) -> crate::traits::PalResult<crate::traits::ElevatedOutcome> {
        Err(crate::traits::PalError::plain(
            PalErrorKind::Unsupported,
            "POSIX 不支援提權啟動",
        ))
    }

    fn exec_or_wait(&self, argv: &[OsString], env_add: &[(String, String)]) -> PalError {
        if argv.is_empty() {
            return crate::traits::posix_errno(libc::EINVAL);
        }
        let c_argv: Result<Vec<CString>, _> = argv
            .iter()
            .map(|value| CString::new(value.as_os_str().as_bytes()))
            .collect();
        let c_argv = match c_argv {
            Ok(values) => values,
            Err(_) => return PalError::plain(PalErrorKind::InvalidInput, "embedded null byte"),
        };

        let environment = merged_environment(std::env::vars_os(), env_add);
        let c_env: Result<Vec<CString>, _> = environment
            .into_iter()
            .map(|(key, value)| {
                let mut bytes = key.as_os_str().as_bytes().to_vec();
                bytes.push(b'=');
                bytes.extend_from_slice(value.as_os_str().as_bytes());
                CString::new(bytes)
            })
            .collect();
        let c_env = match c_env {
            Ok(values) => values,
            Err(_) => return PalError::plain(PalErrorKind::InvalidInput, "embedded null byte"),
        };

        let mut argv_ptrs: Vec<*const libc::c_char> =
            c_argv.iter().map(|value| value.as_ptr()).collect();
        argv_ptrs.push(std::ptr::null());
        let mut env_ptrs: Vec<*const libc::c_char> =
            c_env.iter().map(|value| value.as_ptr()).collect();
        env_ptrs.push(std::ptr::null());
        // SAFETY: 所有 CString 與指標陣列在 execve 呼叫期間仍存活且以 NUL 結尾；成功時不返回。
        unsafe {
            libc::execve(c_argv[0].as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
        }
        posix_io_error(std::io::Error::last_os_error())
    }

    fn spawn_daemon_in(
        &self,
        argv: &[String],
        env: &[(OsString, OsString)],
        detached: bool,
        cwd: Option<&std::path::Path>,
    ) -> crate::traits::PalResult<crate::traits::ChildHandle> {
        if argv.is_empty() {
            return Err(crate::traits::posix_errno(libc::EINVAL));
        }

        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .env_clear()
            .envs(env.iter().map(|(key, value)| (key, value)));
        let max_fd = max_open_fd().map_err(process_io_error)?;
        if detached {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
        }
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        // SAFETY: 此 closure 僅呼叫 async-signal-safe 的系統呼叫，並於 fork 後、exec 前執行。
        unsafe {
            command.pre_exec(move || {
                if detached && libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                mark_inherited_fds_cloexec(max_fd)
            });
        }

        let child = command.spawn().map_err(process_io_error)?;
        Ok(crate::traits::ChildHandle::new(child.id()))
    }

    fn poll(&self, child: &crate::traits::ChildHandle) -> Option<i64> {
        let mut cached = child
            .exit_code
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(code) = *cached {
            return Some(code);
        }
        if child.pid == 0 || child.pid > libc::pid_t::MAX as u32 {
            return None;
        }
        let mut status = 0;
        loop {
            // SAFETY: status 指向可寫整數，WNOHANG 讓此呼叫不阻塞。
            let result =
                unsafe { libc::waitpid(child.pid as libc::pid_t, &mut status, libc::WNOHANG) };
            if result == 0 {
                return None;
            }
            if result == -1 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                if error.raw_os_error() == Some(libc::ECHILD) {
                    *cached = Some(0);
                    return Some(0);
                }
                return None;
            }
            let code = if libc::WIFEXITED(status) {
                i64::from(libc::WEXITSTATUS(status))
            } else if libc::WIFSIGNALED(status) {
                -i64::from(libc::WTERMSIG(status))
            } else {
                return None;
            };
            *cached = Some(code);
            return Some(code);
        }
    }

    fn call_foreground(
        &self,
        argv: &[String],
        env: &[(OsString, OsString)],
    ) -> crate::traits::PalResult<i64> {
        if argv.is_empty() {
            return Err(crate::traits::posix_errno(libc::EINVAL));
        }
        let status = Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .envs(env.iter().map(|(key, value)| (key, value)))
            .status()
            .map_err(process_io_error)?;
        Ok(status
            .code()
            .map(i64::from)
            .or_else(|| status.signal().map(|signal| -i64::from(signal)))
            .unwrap_or(-1))
    }
}

pub(super) fn max_open_fd() -> io::Result<libc::c_int> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: limit 指向可寫且大小正確的 rlimit 結構。
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(limit.rlim_cur.min(libc::c_int::MAX as libc::rlim_t) as libc::c_int)
}

pub(super) fn mark_inherited_fds_cloexec(max_fd: libc::c_int) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
        // SAFETY: close_range 僅替 fd 3 以上設定 close-on-exec，不關閉標準串流。
        let result =
            unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, CLOSE_RANGE_CLOEXEC) };
        if result == 0 {
            return Ok(());
        }
    }

    for fd in 3..max_fd {
        // SAFETY: fcntl 只查詢目前行程中指定 fd 的 descriptor flags。
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EBADF) {
                continue;
            }
            return Err(error);
        }
        // SAFETY: 保留原有 flags，僅增加 FD_CLOEXEC。
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn process_io_error(error: std::io::Error) -> PalError {
    if error.kind() == std::io::ErrorKind::InvalidInput {
        PalError::plain(PalErrorKind::InvalidInput, error.to_string())
    } else {
        posix_io_error(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::ChildHandle;
    use std::path::Path;

    /// 子行程環境與有序表逐筆插入的結果相同：依鍵排序，重複鍵以最後一筆為準。
    #[test]
    fn merged_environment_matches_ordered_map_with_last_duplicate() {
        let os = |rows: &[(&str, &str)]| -> Vec<(OsString, OsString)> {
            rows.iter().map(|(k, v)| (OsString::from(k), OsString::from(v))).collect()
        };
        for current in [
            os(&[]),
            os(&[("PATH", "/bin")]),
            os(&[("Z", "1"), ("A", "2"), ("M", "3"), ("A", "4"), ("Z", "5"), ("A", "6")]),
        ] {
            for added in [vec![], vec![("A", "新"), ("B", ""), ("A", "再新")]] {
                let added: Vec<(String, String)> =
                    added.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
                let mut expected: std::collections::BTreeMap<OsString, OsString> = current.iter().cloned().collect();
                for (key, value) in &added {
                    expected.insert(OsString::from(key), OsString::from(value));
                }
                assert_eq!(merged_environment(current.clone().into_iter(), &added), expected.into_iter().collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn native_process_ctl_error_paths_signal_exit_and_helpers() {
        let ctl = NativeProcessCtl;

        // 1. spawn_elevated 於 POSIX 回 Unsupported。
        let elev = ctl
            .spawn_elevated(Path::new("/bin/true"), &[])
            .unwrap_err();
        assert_eq!(elev.kind, PalErrorKind::Unsupported);

        // 2. exec_or_wait：空 argv、argv 含 NUL、env 含 NUL、不存在執行檔。
        assert_eq!(ctl.exec_or_wait(&[], &[]).os_code, Some(libc::EINVAL));
        assert_eq!(
            ctl.exec_or_wait(&[OsString::from("bad\0bin")], &[]).kind,
            PalErrorKind::InvalidInput
        );
        assert_eq!(
            ctl.exec_or_wait(
                &[OsString::from("/nonexistent-sw-exec-bin")],
                &[("KEY".into(), "val\0bad".into())],
            )
            .kind,
            PalErrorKind::InvalidInput
        );
        assert_eq!(
            ctl.exec_or_wait(&[OsString::from("/nonexistent-sw-exec-bin")], &[])
                .kind,
            PalErrorKind::NotFound
        );

        // 3. spawn_daemon 空 argv 與不存在執行檔。
        assert_eq!(
            ctl.spawn_daemon(&[], &[], true).unwrap_err().os_code,
            Some(libc::EINVAL)
        );
        assert_eq!(
            ctl.spawn_daemon(&["/nonexistent-sw-daemon-bin".into()], &[], false)
                .unwrap_err()
                .kind,
            PalErrorKind::NotFound
        );

        // 4. call_foreground 空 argv 與被訊號終止的子行程（回傳 -signum）。
        assert_eq!(
            ctl.call_foreground(&[], &[]).unwrap_err().os_code,
            Some(libc::EINVAL)
        );
        let sig_rc = ctl
            .call_foreground(
                &["/bin/sh".into(), "-c".into(), "kill -KILL $$".into()],
                &[],
            )
            .expect("前景子行程遭訊號終止應回負訊號值");
        assert_eq!(sig_rc, -i64::from(libc::SIGKILL));

        // 5. poll 邊界：pid=0、pid>MAX、非子行程（ECHILD 快取 0）、訊號終止的子行程。
        assert_eq!(ctl.poll(&ChildHandle::new(0)), None);
        assert_eq!(ctl.poll(&ChildHandle::new(u32::MAX)), None);
        let non_child = ChildHandle::new(1);
        assert_eq!(ctl.poll(&non_child), Some(0));
        assert_eq!(ctl.poll(&non_child), Some(0));

        let killed = ctl
            .spawn_daemon(
                &["/bin/sh".into(), "-c".into(), "kill -KILL $$".into()],
                &[],
                false,
            )
            .expect("啟動會自送 SIGKILL 的子行程");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let code = loop {
            if let Some(c) = ctl.poll(&killed) {
                break c;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "子行程應於保護期限內結束"
            );
            std::thread::yield_now();
        };
        assert_eq!(code, -i64::from(libc::SIGKILL));

        // 6. process_io_error 與 max_open_fd。
        let inv = process_io_error(io::Error::new(io::ErrorKind::InvalidInput, "bad"));
        assert_eq!(inv.kind, PalErrorKind::InvalidInput);
        let eno = process_io_error(io::Error::from_raw_os_error(libc::ENOENT));
        assert_eq!(eno.kind, PalErrorKind::NotFound);
        assert!(max_open_fd().unwrap() > 3);
    }
}
