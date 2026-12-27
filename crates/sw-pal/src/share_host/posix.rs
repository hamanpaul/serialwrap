//! 測試用 POSIX 實作；正式分享端不在此平台提供。
use crate::share_client::{LocalListener, LocalStream};
use std::{
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub type Stream = LocalStream;

pub fn base_dir() -> io::Result<PathBuf> {
    Err(io::ErrorKind::Unsupported.into())
}
pub fn owner_dir(path: &Path) -> io::Result<()> {
    crate::share_client::private_dir(path)
}
pub fn identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).map(|m| (m.dev(), m.ino()))
}
/// Linux 以 [`isolate`] 的 parent-death signal 取代 Job Object，這裡不需要動作。
pub fn bind_lifetime() -> io::Result<()> {
    Ok(())
}
pub fn isolate(command: &mut Command) {
    command.process_group(0);
    #[cfg(target_os = "linux")]
    // SAFETY: fork 之後只呼叫 async-signal-safe 的 prctl。
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
pub fn report_pipe() -> io::Result<(File, File)> {
    let mut fds = [-1; 2];
    // SAFETY: fds 有兩個可寫入的欄位。
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 兩個 fd 剛建立，各由一個 File 唯一持有。
    let (reader, writer) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
    // SAFETY: 只設定本行程讀端的 close-on-exec，寫端刻意保持可繼承。
    if unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((reader, writer))
}
pub fn raw(file: &File) -> u64 {
    file.as_raw_fd() as u64
}
pub fn open_pinned(path: &Path) -> io::Result<File> {
    File::open(path)
}
fn socket(dir: &Path) -> PathBuf {
    dir.join("control.sock")
}
/// socket 位於本次分享目錄內，隨該目錄一起移除。
pub struct Listener(LocalListener);
impl Listener {
    pub fn bind(dir: &Path, _generation: &str) -> io::Result<Self> {
        LocalListener::bind(&socket(dir)).map(Self)
    }
    pub fn accept(&mut self) -> io::Result<Stream> {
        loop {
            match self.0.accept() {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(20)),
                result => return result,
            }
        }
    }
}
pub fn connect(dir: &Path, _generation: &str, limit: Duration) -> io::Result<Stream> {
    let deadline = Instant::now() + limit;
    loop {
        match LocalStream::connect(&socket(dir)) {
            Ok(stream) => {
                stream.timeout(limit)?;
                return Ok(stream);
            }
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}
pub fn flush(stream: &mut Stream) -> io::Result<()> {
    use std::io::Write;
    stream.flush()
}
