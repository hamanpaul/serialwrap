//! Windows 正式實作：限使用者 DACL、kill-on-close Job Object、named pipe 控制通道。
use crate::fs_ops::windows as acl;
use std::{
    fs::File,
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, SetHandleInformation, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE,
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    },
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_FIRST_PIPE_INSTANCE,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
    },
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, CreatePipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            PIPE_WAIT,
        },
        Threading::{GetCurrentProcess, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW},
    },
};

pub type Stream = File;

fn plain(error: crate::PalError) -> io::Error {
    error.winerror.map_or_else(|| io::Error::other(error.py_message), io::Error::from_raw_os_error)
}
pub fn base_dir() -> io::Result<PathBuf> {
    let sid = acl::current_user_sid_text().map_err(plain)?;
    Ok(std::env::temp_dir().join(format!("serialwrap-share-{sid}")))
}
pub fn owner_dir(path: &Path) -> io::Result<()> {
    acl::owner_dir(path).map_err(plain)
}
pub fn identity(path: &Path) -> io::Result<(u64, u64)> {
    let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: handle 由 file 持有，info 可寫。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.dwVolumeSerialNumber.into(), (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)))
}
pub fn bind_lifetime() -> io::Result<()> {
    // SAFETY: 建立匿名、不可繼承的 Job Object。
    let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: limits 為完整初始化且大小正確的結構；GetCurrentProcess 為虛擬 handle。
    let bound = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) != 0
            && AssignProcessToJobObject(job, GetCurrentProcess()) != 0
    };
    if !bound {
        let error = io::Error::last_os_error();
        // SAFETY: 尚未成功指派，關閉不影響本行程。
        unsafe { CloseHandle(job) };
        return Err(error);
    }
    // job handle 刻意保留到行程結束：由作業系統關閉時，Job 內所有子孫一併結束。
    Ok(())
}
pub fn isolate(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
}
pub fn open_pinned(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)
}
pub fn report_pipe() -> io::Result<(File, File)> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: 1,
    };
    let (mut read, mut write): (HANDLE, HANDLE) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: 兩個輸出欄位與 attributes 在呼叫期間有效。
    if unsafe { CreatePipe(&mut read, &mut write, &attributes, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 兩個 handle 剛建立，各由一個 File 唯一持有。
    let (reader, writer) = unsafe { (File::from_raw_handle(read), File::from_raw_handle(write)) };
    // SAFETY: 只取消讀端的繼承旗標。
    if unsafe { SetHandleInformation(reader.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((reader, writer))
}
pub fn raw(file: &File) -> u64 {
    file.as_raw_handle() as usize as u64
}
fn pipe_name(generation: &str) -> String {
    format!(r"\\.\pipe\serialwrap-share-{generation}")
}
fn instance(generation: &str, first: bool) -> io::Result<File> {
    let name: Vec<u16> = pipe_name(generation).encode_utf16().chain([0]).collect();
    let mut security = acl::OwnerSecurity::new().map_err(plain)?;
    let attributes = security.attributes().map_err(plain)?;
    // SAFETY: name 以 NUL 結尾；attributes 指向的 DACL 在呼叫期間由 security 持有。
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 },
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            8,
            4096,
            4096,
            0,
            attributes,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 剛建立的 handle 由 File 唯一持有。
    Ok(unsafe { File::from_raw_handle(handle) })
}
pub struct Listener {
    generation: String,
    waiting: File,
}
impl Listener {
    pub fn bind(_dir: &Path, generation: &str) -> io::Result<Self> {
        Ok(Self { generation: generation.into(), waiting: instance(generation, true)? })
    }
    pub fn accept(&mut self) -> io::Result<Stream> {
        // SAFETY: waiting 為有效的同步 pipe 執行個體，不使用 overlapped。
        if unsafe { ConnectNamedPipe(self.waiting.as_raw_handle(), ptr::null_mut()) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                self.waiting = instance(&self.generation, false)?;
                return Err(error);
            }
        }
        // 先備妥下一個執行個體，名稱在整場分享期間都不會空出來。
        let next = instance(&self.generation, false)?;
        Ok(std::mem::replace(&mut self.waiting, next))
    }
}
pub fn connect(_dir: &Path, generation: &str, limit: Duration) -> io::Result<Stream> {
    let deadline = Instant::now() + limit;
    loop {
        let opened = std::fs::OpenOptions::new().read(true).write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION).open(pipe_name(generation));
        match opened {
            Err(e) if [ERROR_PIPE_BUSY, ERROR_FILE_NOT_FOUND].iter().any(|c| e.raw_os_error() == Some(*c as i32))
                && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            result => return result,
        }
    }
}
/// 等對端讀完再返回，關閉 pipe 時才不會丟掉回覆。
pub fn flush(stream: &mut Stream) -> io::Result<()> {
    stream.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        process::Stdio,
    };
    use crate::share_host::on_stop_signal;
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT},
            Threading::{OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE},
        },
    };
    const ROLE: &str = "SW_TEST_SHARE_HOST_ROLE";
    fn role(name: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "share_host::windows::tests::supervisor_role_process", "--nocapture"])
            .env(ROLE, name).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        command
    }
    fn worker() -> std::process::Child {
        let mut command = role("worker");
        isolate(&mut command);
        command.spawn().unwrap()
    }
    /// 只由下方測試以子程序執行；直接跑整套時沒有角色，立即返回。
    #[test]
    fn supervisor_role_process() {
        match std::env::var(ROLE).as_deref() {
            Ok("supervisor") => {
                bind_lifetime().unwrap();
                let child = worker();
                println!("\nWORKER={}", child.id());
                io::stdout().flush().unwrap();
                std::thread::sleep(Duration::from_secs(120));
            }
            Ok("signal") => {
                on_stop_signal(|| {
                    println!("STOP");
                    io::stdout().flush().unwrap();
                }).unwrap();
                let child = worker();
                println!("\nWORKER={}", child.id());
                io::stdout().flush().unwrap();
                std::thread::sleep(Duration::from_secs(120));
            }
            Ok("worker") => std::thread::sleep(Duration::from_secs(120)),
            _ => {}
        }
    }
    #[test]
    fn killed_supervisor_takes_its_children_down() {
        let mut supervisor = role("supervisor").stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(supervisor.stdout.take().unwrap()).lines();
        let pid: u32 = lines.by_ref().find_map(|l| l.unwrap().strip_prefix("WORKER=").map(|p| p.trim().parse().unwrap())).unwrap();
        // SAFETY: 只取得等待權限；handle 於測試結束前關閉。
        let worker = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(!worker.is_null());
        supervisor.kill().unwrap();
        supervisor.wait().unwrap();
        // SAFETY: worker 為上方取得的有效 handle。
        let ended = unsafe { WaitForSingleObject(worker, 30_000) };
        unsafe { CloseHandle(worker) };
        assert_eq!(ended, WAIT_OBJECT_0, "supervisor 被終止後，子程序必須一併結束");
    }
    /// 原生執行（需與測試共用同一個 console）：`sw_pal-<hash>.exe --ignored --test-threads=1 cap_interactive_desktop__`。
    #[test]
    #[ignore = "cap:interactive_desktop"]
    #[allow(non_snake_case)]
    fn cap_interactive_desktop__every_break_reaches_supervisor_but_never_its_children() {
        let mut supervisor = role("signal").stdout(Stdio::piped()).creation_flags(CREATE_NEW_PROCESS_GROUP).spawn().unwrap();
        let mut lines = BufReader::new(supervisor.stdout.take().unwrap()).lines().map_while(Result::ok);
        let pid: u32 = lines.by_ref().find_map(|l| l.strip_prefix("WORKER=").map(|p| p.trim().parse().unwrap())).unwrap();
        // SAFETY: 只取得等待與終止權限；handle 於測試結束前關閉。
        let worker = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
        assert!(!worker.is_null());
        for _ in 0..2 {
            // SAFETY: 群組 ID 為剛建立且仍存活的 supervisor。
            assert_ne!(unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, supervisor.id()) }, 0);
            assert!(lines.by_ref().any(|l| l.contains("STOP")), "每次中斷都要通知 supervisor");
        }
        // SAFETY: worker 為上方取得的有效 handle。
        let alive = unsafe { WaitForSingleObject(worker, 1_000) };
        supervisor.kill().unwrap();
        supervisor.wait().unwrap();
        // 這個角色沒有綁定 Job，由測試自行結束 worker。
        unsafe {
            TerminateProcess(worker, 1);
            CloseHandle(worker);
        }
        assert_eq!(alive, WAIT_TIMEOUT, "子程序不得直接收到中斷，否則會搶在撤權前釋放 COM");
    }
    #[test]
    fn owner_directory_is_inherited_by_new_files() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("share");
        owner_dir(&base).unwrap();
        std::fs::create_dir(base.join("inner")).unwrap();
        let file = base.join("inner").join("secret.txt");
        std::fs::write(&file, "x").unwrap();
        let mut text = String::new();
        File::open(&file).unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "x");
        for path in [base.as_path(), file.as_path()] {
            assert!(acl::only_owner_entries(path).unwrap(), "{path:?} 不得允許其他帳戶存取");
        }
    }
}
