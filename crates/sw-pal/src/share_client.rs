//! W4 的 owner-only Unix socket 與終端邊界；不開裝置、不查 daemon。
use std::{
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};

#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;
#[cfg(unix)]
type Listener = std::os::unix::net::UnixListener;
#[cfg(not(unix))]
type Stream = std::net::TcpStream;
#[cfg(not(unix))]
type Listener = std::net::TcpListener;
pub struct LocalStream(Stream);
pub struct LocalListener(Listener);
pub fn supported() -> bool {
    cfg!(target_os = "linux")
}
pub fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        if !path.is_absolute() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        for parent in path.ancestors().skip(1) {
            if std::fs::symlink_metadata(parent)?.file_type().is_symlink() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        let m = std::fs::symlink_metadata(path)?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o777 != 0o700 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(io::ErrorKind::Unsupported.into())
    }
}
impl LocalListener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let listener = Listener::bind(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            listener.set_nonblocking(true)?;
            Ok(Self(listener))
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    pub fn accept(&self) -> io::Result<LocalStream> {
        let (socket, _) = self.0.accept()?;
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
            // SAFETY: 有效 socket 與完整可寫緩衝區；驗證實際 peer uid。
            if unsafe {
                libc::getsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut cred as *mut libc::ucred).cast(),
                    &mut len,
                )
            } != 0
                || cred.uid != unsafe { libc::geteuid() }
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        Ok(LocalStream(socket))
    }
}
impl LocalStream {
    pub fn connect(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self(Stream::connect(path)?))
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    pub fn timeout(&self, time: Duration) -> io::Result<()> {
        self.0.set_read_timeout(Some(time))?;
        self.0.set_write_timeout(Some(time))
    }
}
impl Read for LocalStream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl Write for LocalStream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
/// 只讓本次 helper 離開父終端；沒有 PID 搜尋或 kill。
pub fn detach() -> io::Result<()> {
    #[cfg(unix)]
    {
        if unsafe { libc::setsid() } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
/// 讀 stdin，TTY 時暫停回顯；錯誤、EOF、Ctrl+C 均經 guard 還原。
#[inline(never)]
pub fn read_code() -> io::Result<String> {
    #[cfg(unix)]
    struct Guard(Option<libc::termios>);
    #[cfg(unix)]
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(t) = &self.0 {
                unsafe {
                    libc::tcsetattr(0, libc::TCSANOW, t);
                }
            }
        }
    }
    #[cfg(unix)]
    let _guard = {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::isatty(0) } == 1 {
            if unsafe { libc::tcgetattr(0, &mut t) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut quiet = t;
            quiet.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG);
            quiet.c_cc[libc::VMIN] = 1;
            quiet.c_cc[libc::VTIME] = 0;
            if unsafe { libc::tcsetattr(0, libc::TCSANOW, &quiet) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Guard(Some(t))
        } else {
            Guard(None)
        }
    };
    let mut raw = Vec::new();
    loop {
        let mut byte = [0u8];
        #[cfg(unix)]
        let count = {
            // SAFETY: stdin 的既有 fd 與一個位元組的可寫緩衝區；不開任何 tty。
            let n = unsafe { libc::read(0, byte.as_mut_ptr().cast(), 1) };
            if n < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            n as usize
        };
        #[cfg(not(unix))]
        let count = io::stdin().read(&mut byte)?;
        if count == 0 {
            break;
        }
        let b = byte[0];
        if b == 3 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if b == b'\n' || b == b'\r' {
            break;
        }
        // 超長輸入仍讀到行尾才還原回顯，不把尚未輸完的秘密留給終端回顯。
        if raw.len() <= 2048 {
            raw.push(b);
        }
    }
    if raw.len() > 2048 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    String::from_utf8(raw).map_err(|_| io::ErrorKind::InvalidInput.into())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn private_socket_and_directory_reject_shared_mode_and_symlink() {
        let root = tempfile::tempdir().unwrap();
        let private = root.path().join("share");
        private_dir(&private).unwrap();
        let socket = private.join("rpc.sock");
        let listener = LocalListener::bind(&socket).unwrap();
        assert_eq!(
            std::fs::metadata(&private).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _peer = LocalStream::connect(&socket).unwrap();
        listener.accept().unwrap();
        let link = root.path().join("linked");
        symlink(&private, &link).unwrap();
        assert_eq!(
            private_dir(&link).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            private_dir(&link.join("child")).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            private_dir(&private).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
