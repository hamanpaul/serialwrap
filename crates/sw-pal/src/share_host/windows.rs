//! Windows 正式實作：限使用者 DACL、kill-on-close Job Object、named pipe 控制通道。
use super::{
    holders::{self, Account, Evidence, Limits},
    listed, Ending, Interest, PortHolder, ProcessMark,
};
use crate::console_mux::windows::{poll_sockets, WinWakePair};
use crate::fs_ops::windows as acl;
use std::{
    fs::File,
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, AsRawSocket, FromRawHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr,
    sync::Arc,
    time::{Duration, Instant},
};
use windows_sys::Wdk::{
    Foundation::{NtQueryObject, OBJECT_NAME_INFORMATION},
    System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation, SYSTEM_INFORMATION_CLASS},
};
use windows_sys::Win32::{
    Networking::WinSock::{POLLRDNORM, POLLWRNORM, SOCKET, WSAPOLLFD},
    Foundation::{
        CloseHandle, DuplicateHandle, SetHandleInformation, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, FILETIME, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, STATUS_INFO_LENGTH_MISMATCH,
        WAIT_OBJECT_0,
    },
    Security::{IsWellKnownSid, TokenGroups, WinServiceSid, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES, TOKEN_GROUPS},
    Storage::FileSystem::{
        GetFileInformationByHandle, QueryDosDeviceW, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_FIRST_PIPE_INSTANCE,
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
        Threading::{
            GetCurrentProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
            CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, PROCESS_DUP_HANDLE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        },
        WindowsProgramming::SYSTEM_PROCESS_INFORMATION,
    },
};

pub type Stream = File;

fn plain(error: crate::PalError) -> io::Error {
    error.winerror.map_or_else(|| io::Error::other(error.py_message), io::Error::from_raw_os_error)
}
pub type Wake = WinWakePair;
pub fn wake() -> io::Result<Arc<Wake>> {
    WinWakePair::new().map_err(plain)
}
pub fn wait<'a>(wake: &Wake, sockets: impl Iterator<Item = &'a Interest<'a>>, limit: Option<Duration>) -> io::Result<bool> {
    let mut fds = vec![WSAPOLLFD { fd: wake.read_socket(), events: POLLRDNORM, revents: 0 }];
    fds.extend(sockets.map(|s| {
        let events = if s.read { POLLRDNORM } else { 0 } | if s.write { POLLWRNORM } else { 0 };
        WSAPOLLFD { fd: s.socket.as_raw_socket() as SOCKET, events, revents: 0 }
    }));
    poll_sockets(&mut fds, limit).map_err(plain)?;
    if fds[0].revents != 0 {
        wake.drain();
    }
    Ok(fds[1..].iter().any(|fd| fd.revents != 0))
}
fn dir_name() -> io::Result<String> {
    Ok(format!("serialwrap-share-{}", acl::current_user_sid_text().map_err(plain)?))
}
pub fn base_dir() -> io::Result<PathBuf> {
    // `bootstrap.ps1` 的 `Get-WorkRoot` 由同一份登錄資料（ProfileList）算出，兩者必須相同。
    Ok(acl::profile_dir().map_err(plain)?.join(r"AppData\Local").join(dir_name()?))
}
pub fn old_base_dir() -> io::Result<PathBuf> {
    Ok(std::env::temp_dir().join(dir_name()?))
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
fn created(process: HANDLE) -> Option<u64> {
    let (mut created, mut other) = (FILETIME::default(), [FILETIME::default(); 3]);
    let [exit, kernel, user] = &mut other;
    // SAFETY: process 為呼叫端持有的有效 handle；四個輸出欄位可寫。
    let known = unsafe { GetProcessTimes(process, &mut created, exit, kernel, user) } != 0;
    known.then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}
fn image(process: HANDLE) -> Option<String> {
    let mut text = vec![0u16; 32_768];
    let mut len = text.len() as u32;
    // SAFETY: text 可寫入 len 個 u16；process 為有效 handle。
    let known = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, text.as_mut_ptr(), &mut len) } != 0;
    known.then(|| String::from_utf16(&text[..len as usize]).ok())?
}
pub fn mark(child: &std::process::Child) -> io::Result<ProcessMark> {
    let process = child.as_raw_handle();
    let (Some(created), Some(image)) = (created(process), image(process)) else { return Err(io::Error::last_os_error()) };
    Ok(ProcessMark { pid: child.id(), created, image })
}
/// 開啟行程；`Ok(None)` 表示這個 pid 目前沒有行程。
fn open_process(pid: u32, access: u32) -> io::Result<Option<File>> {
    // SAFETY: 不繼承；失敗時回 null。
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) { Ok(None) } else { Err(error) };
    }
    // SAFETY: 剛取得的 handle 由此唯一持有；只借用它的關閉行為，不當成檔案讀寫。
    Ok(Some(unsafe { File::from_raw_handle(handle) }))
}
// 公開宣告把建立時間放在保留區段內：工作集大小、缺頁數、執行緒數上限與週期數共 24 位元組之後。
const _: () = assert!(
    listed::CREATED == std::mem::offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved1) + 24
        && listed::PID == std::mem::offset_of!(SYSTEM_PROCESS_INFORMATION, UniqueProcessId)
);
/// 系統目前的行程或 handle 清單。
fn system_list(class: SYSTEM_INFORMATION_CLASS) -> Option<Vec<u64>> {
    // 從 512 KB 開始，每次加倍，最多 64 MB。
    for shift in 0..8 {
        let mut list = vec![0u64; (64 << 10) << shift];
        let size = u32::try_from(list.len() * 8).ok()?;
        // SAFETY: list 對齊 8 位元組，可寫入 size 個位元組；不需要實際長度時最後一個參數可為 null。
        let status = unsafe { NtQuerySystemInformation(class, list.as_mut_ptr().cast(), size, ptr::null_mut()) };
        if status != STATUS_INFO_LENGTH_MISMATCH {
            return (status >= 0).then_some(list);
        }
    }
    None
}
/// 不開啟行程就取得它的建立時間；意義見 [`listed::created`]。
fn created_unopened(pid: u32) -> Option<Option<u64>> {
    let list = system_list(SystemProcessInformation)?;
    // 先以本行程對照兩種來源的建立時間；對不上就不採用，不得把仍在執行的行程當成已結束。
    // SAFETY: GetCurrentProcess 為虛擬 handle，永遠有效。
    let own = created(unsafe { GetCurrentProcess() });
    if own.is_none() || listed::created(&list, std::process::id()) != Some(own) {
        return None;
    }
    listed::created(&list, pid)
}
pub fn end(mark: &ProcessMark, limit: Duration) -> Ending {
    let query = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // 沒有終止權限時仍要分辨「pid 已換人」與「無法處理」。
    let (held, allowed) = match open_process(mark.pid, query | PROCESS_TERMINATE) {
        Ok(None) => return Ending::Gone,
        Ok(Some(held)) => (held, true),
        Err(_) => match open_process(mark.pid, query) {
            Ok(None) => return Ending::Gone,
            Ok(Some(held)) => (held, false),
            // 重開機後 pid 常由系統服務使用，連查詢都不允許；改用不需要權限的來源判斷是不是同一個。
            Err(_) => return listed::verdict(mark, created_unopened(mark.pid)),
        },
    };
    let process = held.as_raw_handle();
    // SAFETY: process 在 held 存活期間有效，且含 SYNCHRONIZE 權限。
    let ended = |limit: Duration| unsafe { WaitForSingleObject(process, limit.as_millis().min(60_000) as u32) } == WAIT_OBJECT_0;
    if ended(Duration::ZERO) {
        return Ending::Gone;
    }
    match created(process) {
        Some(now) if now != mark.created => return Ending::Gone,
        Some(_) if allowed && image(process).as_ref() == Some(&mark.image) => {}
        _ => return if ended(Duration::ZERO) { Ending::Gone } else { Ending::Unproven },
    }
    // SAFETY: 同一個 handle 剛核對過建立時間與映像路徑；失敗時由下方等待結果判斷。
    unsafe { TerminateProcess(process, 1) };
    if ended(limit) { Ending::Ended } else { Ending::Unproven }
}
pub fn open_pinned(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)
}
/// SystemExtendedHandleInformation；windows-sys 沒有收錄。一般使用者即可查詢。
const HANDLE_LIST: SYSTEM_INFORMATION_CLASS = 64;
/// ObjectNameInformation；windows-sys 沒有收錄。
const OBJECT_NAME: i32 = 1;
/// 很多行程都有正在等候讀取的 pipe，每一個都可能卡住一條執行緒；上限要夠大才問得到後面的占用者。
const LIMITS: Limits =
    Limits { stuck: Duration::from_millis(50), last: Duration::from_millis(300), total: Duration::from_secs(3), threads: 256 };
/// COM 名稱目前對應的裝置物件，例如 `\Device\VCP0`。
fn device_of(name: &str) -> io::Result<String> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut target = vec![0u16; 4096];
    // SAFETY: name 以 NUL 結尾；target 可寫入所給的長度。
    if unsafe { QueryDosDeviceW(name.as_ptr(), target.as_mut_ptr(), target.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // 可能有多個對應，第一個是目前生效的。
    let first = target.split(|c| *c == 0).next().unwrap_or_default();
    String::from_utf16(first).map_err(|_| io::ErrorKind::InvalidData.into())
}
/// 對方以同步方式開啟而且正在等候 I/O 時，這個呼叫會等到那次 I/O 結束，可能永遠不返回。
fn object_name(object: HANDLE) -> Option<String> {
    // 名稱最多 65,535 位元組，前面是描述它的結構。
    let mut data = vec![0u64; (64 << 10) / 8 + 2];
    let size = (data.len() * 8) as u32;
    // SAFETY: data 對齊 8 位元組，可寫入 size 個位元組。
    if unsafe { NtQueryObject(object, OBJECT_NAME, data.as_mut_ptr().cast(), size, ptr::null_mut()) } < 0 {
        return None;
    }
    // SAFETY: 成功時 data 開頭就是這個結構，Buffer 指向 data 內長 Length 位元組的 UTF-16 文字；沒有名稱時為 null。
    let wide = unsafe {
        let name = &(*data.as_ptr().cast::<OBJECT_NAME_INFORMATION>()).Name;
        if name.Buffer.is_null() {
            return None;
        }
        std::slice::from_raw_parts(name.Buffer, usize::from(name.Length) / 2)
    };
    String::from_utf16(wide).ok()
}
/// 行程的帳戶；`process` 須含 `PROCESS_QUERY_LIMITED_INFORMATION`。
fn account(process: HANDLE) -> Option<Account> {
    let user = acl::user_sid_text(process).ok()?;
    let groups = acl::process_token(process, TokenGroups).ok()?;
    // SAFETY: 成功時 groups 開頭是 TOKEN_GROUPS，Groups 起連續 GroupCount 筆；各 SID 都在同一個仍存活的緩衝內。
    let service = unsafe {
        let list = groups.as_ptr().cast::<TOKEN_GROUPS>();
        let rows = ptr::addr_of!((*list).Groups).cast::<SID_AND_ATTRIBUTES>();
        std::slice::from_raw_parts(rows, (*list).GroupCount as usize).iter().any(|g| IsWellKnownSid(g.Sid, WinServiceSid) != 0)
    };
    Some(Account { user, service })
}
/// 開啟的行程，以及從它複製出來的一個 handle；帳戶、名稱與 handle 取自同一個行程物件，pid 換人也不會張冠李戴。
struct Held {
    process: File,
    copy: File,
}
impl Evidence for Held {
    fn object(&self) -> Option<String> {
        object_name(self.copy.as_raw_handle())
    }
    fn account(&self) -> Option<Account> {
        account(self.process.as_raw_handle())
    }
    fn program(&self) -> Option<String> {
        Some(Path::new(&image(self.process.as_raw_handle())?).file_name()?.to_str()?.into())
    }
}
fn holder(device: &str, me: &Account, pid: u32, handle: u64) -> Option<PortHolder> {
    let process = open_process(pid, PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION).ok()??;
    let mut copy: HANDLE = ptr::null_mut();
    // SAFETY: 不要求任何權限也不繼承的複本；來源行程由 process 持有，輸出欄位可寫。
    if unsafe { DuplicateHandle(process.as_raw_handle(), handle as usize as HANDLE, GetCurrentProcess(), &mut copy, 0, 0, 0) } == 0 {
        return None;
    }
    // SAFETY: 剛取得的複本由此唯一持有；只借用它的關閉行為。
    let copy = unsafe { File::from_raw_handle(copy) };
    let name = holders::proven(device, me, &Held { process, copy })?;
    Some(PortHolder { pid, name })
}
pub fn port_holders(com: &str, ours: &[u32]) -> io::Result<Vec<PortHolder>> {
    // SAFETY: GetCurrentProcess 為虛擬 handle，永遠有效。
    let me = account(unsafe { GetCurrentProcess() }).ok_or(io::ErrorKind::InvalidData)?;
    holders_for(me, com, ours)
}
fn holders_for(me: Account, com: &str, ours: &[u32]) -> io::Result<Vec<PortHolder>> {
    let unreadable = || io::Error::from(io::ErrorKind::InvalidData);
    let device = device_of(com)?;
    let own = File::open(std::env::current_exe()?)?;
    let list = system_list(HANDLE_LIST).ok_or_else(unreadable)?;
    let asked = holders::candidates(&list, (std::process::id(), raw(&own)), ours).ok_or_else(unreadable)?;
    let mut found = holders::sweep(asked.len(), &LIMITS, move |i| holder(&device, &me, asked[i].0, asked[i].1));
    found.sort_by_key(|h| h.pid);
    found.dedup_by_key(|h| h.pid);
    Ok(found)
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
        Foundation::{LUID, WAIT_TIMEOUT},
        Security::{
            AdjustTokenPrivileges,
            Authorization::{SetSecurityInfo, SE_KERNEL_OBJECT},
            InitializeAcl, LookupPrivilegeValueW, ACL, ACL_REVISION, DACL_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES,
            SE_DEBUG_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
        },
        System::{
            Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT},
            Threading::OpenProcessToken,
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
            Ok("place") => println!("\nPLACE={}", base_dir().unwrap().display()),
            Ok("holder") => {
                let _held = std::fs::OpenOptions::new().read(true).write(true).open("NUL").unwrap();
                println!("\nHOLDING");
                io::stdout().flush().unwrap();
                // 同步讀取 pipe 會擋住對這個 handle 的名稱查詢；查詢端必須能跳過它。
                let _ = io::stdin().read(&mut [0]);
            }
            _ => {}
        }
    }
    /// 兩個視窗的環境變數不同（例如 TEMP）時，仍要找到同一場分享。
    #[test]
    fn the_work_directory_is_the_same_whatever_the_environment_says() {
        let elsewhere = tempfile::tempdir().unwrap();
        let place = |moved: bool| {
            let mut command = role("place");
            if moved {
                for name in ["TEMP", "TMP", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "HOMEPATH"] {
                    command.env(name, elsewhere.path());
                }
            }
            let done = command.stdout(Stdio::piped()).output().unwrap();
            let text = String::from_utf8(done.stdout).unwrap();
            PathBuf::from(text.lines().find_map(|l| l.strip_prefix("PLACE=")).unwrap_or_else(|| panic!("{text}")))
        };
        let usual = place(false);
        assert_eq!(usual, base_dir().unwrap());
        assert_eq!(place(true), usual);
        assert!(usual.is_absolute() && usual.parent().unwrap().ends_with(r"AppData\Local"), "{usual:?}");
        assert_eq!(usual.file_name().unwrap().to_str().unwrap(), format!("serialwrap-share-{}", acl::current_user_sid_text().unwrap()));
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
    /// 讓目前使用者也無權開啟這個子行程，如同它屬於另一個帳戶：設為空的 DACL（NULL DACL 反而是全開），
    /// 並停用本測試行程可略過 DACL 的除錯權限；以系統管理員執行時才會持有。
    fn lock_out(child: &std::process::Child) {
        let mut acl = [0u64; 1];
        let mut token: HANDLE = ptr::null_mut();
        let mut debug = LUID::default();
        // SAFETY: acl 對齊且恰為一個 ACL 標頭；child 的 handle 由標準程式庫持有，含 WRITE_DAC；token 只在此使用並關閉。
        unsafe {
            assert_ne!(InitializeAcl(acl.as_mut_ptr().cast(), std::mem::size_of::<ACL>() as u32, ACL_REVISION), 0);
            assert_eq!(SetSecurityInfo(child.as_raw_handle(), SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION,
                ptr::null_mut(), ptr::null_mut(), acl.as_ptr().cast(), ptr::null()), 0);
            assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token), 0);
            assert_ne!(LookupPrivilegeValueW(ptr::null(), SE_DEBUG_NAME, &mut debug), 0);
            let off = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: debug, Attributes: 0 }] };
            assert_ne!(AdjustTokenPrivileges(token, 0, &off, 0, ptr::null_mut(), ptr::null_mut()), 0);
            CloseHandle(token);
        }
    }
    #[test]
    fn a_process_that_cannot_be_opened_is_judged_by_its_creation_time() {
        let mut child = worker();
        let mark = mark(&child).unwrap();
        assert_eq!(created_unopened(mark.pid), Some(Some(mark.created)), "兩種來源的建立時間必須完全相同");
        assert_eq!(created_unopened(u32::MAX - 3), Some(None), "沒有這個 pid");
        lock_out(&child);
        assert!(open_process(mark.pid, PROCESS_QUERY_LIMITED_INFORMATION).is_err(), "前提：這個行程確實開不了");
        let limit = Duration::from_secs(5);
        let before = ProcessMark { created: mark.created - 1, ..mark.clone() };
        let (reused, same) = (end(&before, limit), end(&mark, limit));
        let alive = child.try_wait().unwrap().is_none();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(reused, Ending::Gone, "建立時間不同：原本的行程已經結束");
        assert_eq!(same, Ending::Unproven, "同一個行程仍在執行而無法終止：不得當成已結束");
        assert!(alive, "開不了的行程一律不終止");
    }
    /// 不需要 COM 的原生核對：以 NUL 代替所選裝置，占用者是自己的子行程。
    #[test]
    fn a_holder_is_proven_by_the_device_object_it_has_open() {
        let start = || {
            let mut child = role("holder").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok);
            assert!(lines.any(|l| l == "HOLDING"));
            child
        };
        let end = |mut child: std::process::Child| {
            drop(child.stdin.take());
            child.wait().unwrap();
        };
        let (held, hidden) = (start(), start());
        lock_out(&hidden);
        let pids = |ours: &[u32]| port_holders("NUL", ours).unwrap();
        let found = pids(&[]);
        let name = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        // SAFETY: GetCurrentProcess 為虛擬 handle，永遠有效。
        let me = account(unsafe { GetCurrentProcess() }).unwrap();
        // 測試若由服務執行，子行程也是服務；同一個帳戶的服務一樣不指名。
        let named = usize::from(!me.service);
        assert_eq!(found.iter().filter(|h| **h == PortHolder { pid: held.id(), name: name.clone() }).count(), named, "{me:?}：{found:?}");
        assert!(found.iter().all(|h| h.pid != hidden.id()), "開不了的行程無從證明，不得列出：{found:?}");
        assert!(found.iter().all(|h| h.pid != std::process::id()), "{found:?}");
        assert!(pids(&[held.id()]).iter().all(|h| h.pid != held.id()), "本次分享自己的行程不算占用者");
        assert!(port_holders("COM250", &[]).unwrap_or_default().is_empty(), "沒有這個 COM");
        // 同一個開得了、裝置與名稱都相符的子行程，只因帳戶或登入方式與執行分享的不同就不得列出。
        assert_eq!(me.user, acl::current_user_sid_text().unwrap());
        assert_eq!(account(held.as_raw_handle()).as_ref(), Some(&me), "子行程沿用同一個帳戶");
        // 由目前帳戶選出確定不同的 SID：以 LocalSystem 執行時不能再拿 LocalSystem 當作別人。
        let stranger = if me.user == "S-1-5-18" { "S-1-5-19" } else { "S-1-5-18" };
        for other in [Account { user: stranger.into(), ..me.clone() }, Account { service: !me.service, ..me.clone() }] {
            assert_ne!(other, me, "對照組必須真的是另一個帳戶或登入方式");
            let found = holders_for(other.clone(), "NUL", &[]).unwrap();
            assert!(found.iter().all(|h| h.pid != held.id()), "{other:?}：{found:?}");
        }
        let gone = held.id();
        end(held);
        end(hidden);
        assert!(pids(&[]).iter().all(|h| h.pid != gone), "放開之後就不再列出");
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
