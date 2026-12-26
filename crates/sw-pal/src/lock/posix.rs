//! POSIX `flock` 實例鎖與 Unix socket 存活探測。

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::ffi::OsStrExt,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};

use crate::{
    lock::{InstanceLockError, InstanceLockFactory, InstanceLockGuard},
    path_norm::endpoint_path_for_io,
    traits::{posix_io_error, EndpointSpec},
};

const SOCKET_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// POSIX Tier 1 實例鎖。
pub struct PosixInstanceLock;

impl InstanceLockFactory for PosixInstanceLock {
    fn acquire(
        &self,
        lock_path: &Path,
        endpoint: &EndpointSpec,
    ) -> Result<Box<dyn InstanceLockGuard>, InstanceLockError> {
        let lock_path = endpoint_path_for_io(lock_path)
            .map_err(|error| InstanceLockError::Io(posix_io_error(error)))?;
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| InstanceLockError::Io(posix_io_error(error)))?;
        }

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC)
            .open(&lock_path)
            .map_err(|error| InstanceLockError::Io(posix_io_error(error)))?;

        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let error = io::Error::last_os_error();
            if error
                .raw_os_error()
                .is_some_and(|code| code == libc::EWOULDBLOCK || code == libc::EAGAIN)
            {
                return Err(InstanceLockError::AlreadyRunning);
            }
            return Err(InstanceLockError::Io(posix_io_error(error)));
        }

        if let EndpointSpec::Unix(socket_path) = endpoint {
            let socket_path = endpoint_path_for_io(Path::new(socket_path))
                .map_err(|error| InstanceLockError::Io(posix_io_error(error)))?;
            match fs::metadata(&socket_path) {
                Ok(_) => match probe_unix_socket(&socket_path) {
                    Ok(true) => return Err(InstanceLockError::AlreadyRunning),
                    Ok(false) => {}
                    Err(error)
                        if error.raw_os_error().is_some_and(|code| {
                            code == libc::ENOENT || code == libc::ECONNREFUSED
                        }) =>
                    {
                        let _ = fs::remove_file(&socket_path);
                    }
                    Err(_) => return Err(InstanceLockError::SocketUnavailable),
                },
                Err(error)
                    if error
                        .raw_os_error()
                        .is_some_and(|code| code == libc::EACCES) =>
                {
                    return Err(InstanceLockError::SocketUnavailable);
                }
                Err(_) => {}
            }
        }

        file.set_len(0)
            .map_err(|error| InstanceLockError::Io(posix_io_error(error)))?;
        file.write_all(format!("{}\n", std::process::id()).as_bytes())
            .map_err(|error| InstanceLockError::Io(posix_io_error(error)))?;
        file.sync_all()
            .map_err(|error| InstanceLockError::Io(posix_io_error(error)))?;

        Ok(Box::new(PosixInstanceLockGuard { file: Some(file) }))
    }
}

struct PosixInstanceLockGuard {
    file: Option<File>,
}

impl InstanceLockGuard for PosixInstanceLockGuard {
    fn release(mut self: Box<Self>) {
        if let Some(file) = self.file.take() {
            unsafe {
                libc::flock(file.as_raw_fd(), libc::LOCK_UN);
            }
            drop(file);
        }
    }
}

fn probe_unix_socket(path: &Path) -> io::Result<bool> {
    let path_bytes = path.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if path_bytes.len() >= address.sun_path.len() {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    if path_bytes.contains(&0) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }

    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (destination, source) in address.sun_path.iter_mut().zip(path_bytes.iter().copied()) {
        *destination = source as libc::c_char;
    }
    let address_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1)
        as libc::socklen_t;

    let raw_fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if raw_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let socket = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let rc = unsafe {
        libc::connect(
            socket.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            address_len,
        )
    };
    if rc == 0 {
        return Ok(true);
    }

    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code)
            if code == libc::EINPROGRESS
                || code == libc::EALREADY
                || code == libc::EAGAIN
                || code == libc::EWOULDBLOCK =>
        {
            wait_for_connect(socket.as_raw_fd(), SOCKET_PROBE_TIMEOUT)
        }
        _ => Err(error),
    }
}

fn wait_for_connect(fd: libc::c_int, timeout: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let millis = remaining.as_millis().min(i32::MAX as u128) as i32;
        let mut descriptor = libc::pollfd {
            fd,
            events: libc::POLLOUT | libc::POLLERR | libc::POLLHUP,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut descriptor, 1, millis) };
        if rc == 0 {
            return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT));
        }
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                if Instant::now() < deadline {
                    continue;
                }
                return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT));
            }
            return Err(error);
        }

        let mut socket_error: libc::c_int = 0;
        let mut error_len = std::mem::size_of_val(&socket_error) as libc::socklen_t;
        let getsockopt_rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut socket_error as *mut libc::c_int).cast(),
                &mut error_len,
            )
        };
        if getsockopt_rc != 0 {
            return Err(io::Error::last_os_error());
        }
        return if socket_error == 0 {
            Ok(true)
        } else {
            Err(io::Error::from_raw_os_error(socket_error))
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    #[test]
    fn acquire_and_probe_cover_stale_live_long_and_permission_paths() {
        let dir = tempfile::tempdir().unwrap();
        let lock = PosixInstanceLock;

        // 1. 鎖檔父路徑為一般檔案 -> InstanceLockError::Io。
        let blocker = dir.path().join("not-a-dir");
        fs::write(&blocker, b"x").unwrap();
        let err_io = lock
            .acquire(
                &blocker.join("sw.lock"),
                &EndpointSpec::Tcp {
                    host: "127.0.0.1".into(),
                    port: 0,
                },
            )
            .err()
            .expect("父路徑為檔案時應回 Io 錯誤");
        assert!(matches!(err_io, InstanceLockError::Io(_)));

        // 2. 過期 Unix socket（監聽已關閉）-> 自動移除後成功取得鎖。
        let stale_sock = dir.path().join("stale.sock");
        {
            let _listener = UnixListener::bind(&stale_sock).unwrap();
        }
        assert!(stale_sock.exists());
        let lock_path = dir.path().join("ok.lock");
        let guard = lock
            .acquire(&lock_path, &EndpointSpec::Unix(OsString::from(&stale_sock)))
            .expect("過期 socket 應清除並取得鎖");
        assert!(!stale_sock.exists());
        assert_eq!(
            fs::read_to_string(&lock_path).unwrap().trim(),
            std::process::id().to_string()
        );
        guard.release();

        // 3. 存活中的 Unix socket -> AlreadyRunning。
        let live_sock = dir.path().join("live.sock");
        let _live = UnixListener::bind(&live_sock).unwrap();
        assert!(probe_unix_socket(&live_sock).unwrap());
        let err_running = lock
            .acquire(
                &dir.path().join("live.lock"),
                &EndpointSpec::Unix(OsString::from(&live_sock)),
            )
            .err()
            .expect("存活 socket 應回 AlreadyRunning");
        assert!(matches!(err_running, InstanceLockError::AlreadyRunning));

        // 4. 過長 socket 路徑（檔案存在但 >= sun_path.len()）-> ENAMETOOLONG -> SocketUnavailable。
        let deep = dir.path().join("a".repeat(60)).join("b".repeat(60));
        fs::create_dir_all(&deep).unwrap();
        let long_sock = deep.join("sock");
        fs::write(&long_sock, b"").unwrap();
        assert_eq!(
            probe_unix_socket(&long_sock).unwrap_err().raw_os_error(),
            Some(libc::ENAMETOOLONG)
        );
        let err_unavail = lock
            .acquire(
                &dir.path().join("long.lock"),
                &EndpointSpec::Unix(OsString::from(&long_sock)),
            )
            .err()
            .expect("過長路徑探測失敗應回 SocketUnavailable");
        assert!(matches!(err_unavail, InstanceLockError::SocketUnavailable));

        // 5. 內嵌 NUL 路徑 -> EINVAL。
        assert_eq!(
            probe_unix_socket(Path::new("bad\0sock"))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EINVAL)
        );

        // 6. 不可讀目錄中的 socket 路徑 -> metadata EACCES -> SocketUnavailable（非 root）。
        if unsafe { libc::geteuid() } != 0 {
            let locked_dir = dir.path().join("noaccess");
            fs::create_dir_all(&locked_dir).unwrap();
            let hidden_sock = locked_dir.join("s.sock");
            fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();
            let res = lock.acquire(
                &dir.path().join("eacces.lock"),
                &EndpointSpec::Unix(OsString::from(&hidden_sock)),
            );
            fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(matches!(res.err(), Some(InstanceLockError::SocketUnavailable)));
        }
    }

    #[test]
    fn wait_for_connect_covers_success_timeout_refused_and_getsockopt_error() {
        // 1. 連到存活 TCP listener -> wait_for_connect 回 Ok(true)。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let raw_fd = unsafe {
            libc::socket(
                libc::AF_INET,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
            )
        };
        assert!(raw_fd >= 0);
        let sock = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let sa = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: addr.port().to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            },
            sin_zero: [0; 8],
        };
        let rc1 = unsafe {
            libc::connect(
                sock.as_raw_fd(),
                (&sa as *const libc::sockaddr_in).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        assert!(
            rc1 == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EINPROGRESS),
            "非阻塞 connect 應立即成功或回 EINPROGRESS"
        );
        assert!(wait_for_connect(sock.as_raw_fd(), Duration::from_secs(30)).unwrap());

        // 2. 連到已 bind 但未 listen 的 loopback 埠 -> SO_ERROR 非零（ECONNREFUSED），避免埠重用競態。
        drop(listener);
        let unlistening_fd = unsafe {
            libc::socket(
                libc::AF_INET,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
                0,
            )
        };
        assert!(unlistening_fd >= 0);
        let _unlistening = unsafe { OwnedFd::from_raw_fd(unlistening_fd) };
        let bind_sa = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: 0,
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            },
            sin_zero: [0; 8],
        };
        assert_eq!(
            unsafe {
                libc::bind(
                    unlistening_fd,
                    (&bind_sa as *const libc::sockaddr_in).cast(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                )
            },
            0
        );
        let mut closed_sa = unsafe { std::mem::zeroed::<libc::sockaddr_in>() };
        let mut closed_len = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        assert_eq!(
            unsafe {
                libc::getsockname(
                    unlistening_fd,
                    (&mut closed_sa as *mut libc::sockaddr_in).cast(),
                    &mut closed_len,
                )
            },
            0
        );
        let raw_fd2 = unsafe {
            libc::socket(
                libc::AF_INET,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
            )
        };
        assert!(raw_fd2 >= 0);
        let sock2 = unsafe { OwnedFd::from_raw_fd(raw_fd2) };
        let rc2 = unsafe {
            libc::connect(
                sock2.as_raw_fd(),
                (&closed_sa as *const libc::sockaddr_in).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        assert!(
            rc2 == -1
                && matches!(
                    io::Error::last_os_error().raw_os_error(),
                    Some(libc::EINPROGRESS) | Some(libc::ECONNREFUSED)
                ),
            "非阻塞 connect 到未監聽埠應回 EINPROGRESS 或 ECONNREFUSED"
        );
        let refused = wait_for_connect(sock2.as_raw_fd(), Duration::from_secs(30)).unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(libc::ECONNREFUSED));

        // 3. pipe 讀端不具 POLLOUT -> timeout=0 立即回 ETIMEDOUT；pipe 寫端具 POLLOUT 但 getsockopt 回 ENOTSOCK。
        let mut fds = [-1 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        let timed = wait_for_connect(read_fd.as_raw_fd(), Duration::ZERO).unwrap_err();
        assert_eq!(timed.raw_os_error(), Some(libc::ETIMEDOUT));
        let not_sock = wait_for_connect(write_fd.as_raw_fd(), Duration::from_secs(30)).unwrap_err();
        assert_eq!(not_sock.raw_os_error(), Some(libc::ENOTSOCK));
    }
}
