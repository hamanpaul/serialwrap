//! issue 414：接管 supervisor 繼承的匿名私有 pipe，回報真正已綁定的 endpoint。
use std::fs::File;
use std::io::{self, Write};

pub struct SharePipe(File);
impl SharePipe {
    /// 呼叫端只可傳入本次子程序專用、已移交所有權的繼承 handle。
    pub fn inherited(raw: u64) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::fd::FromRawFd;
            let fd = i32::try_from(raw).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            if fd < 3 { return Err(io::ErrorKind::InvalidInput.into()); }
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: stat 是有效輸出；檢查不移交所有權。
            if unsafe { libc::fstat(fd, &mut stat) } != 0 { return Err(io::Error::last_os_error()); }
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if stat.st_mode & libc::S_IFMT != libc::S_IFIFO || flags < 0 || flags & libc::O_ACCMODE == libc::O_RDONLY {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            // SAFETY: 已驗證的繼承 fd 在此唯一接管。
            Ok(Self(unsafe { File::from_raw_fd(fd) }))
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::FromRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
            let raw = usize::try_from(raw).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))? as *mut std::ffi::c_void;
            // SAFETY: GetFileType 不解參考 handle；只有有效 pipe 才接管。
            if unsafe { GetFileType(raw) } != FILE_TYPE_PIPE { return Err(io::ErrorKind::InvalidInput.into()); }
            // PUBLIC_OBJECT_BASIC_INFORMATION 的固定前四欄及十個保留欄位。
            // 查詢 GrantedAccess，不以寫零 bytes 探測，避免污染回報協定。
            #[link(name = "ntdll")]
            unsafe extern "system" {
                fn NtQueryObject(handle: *mut std::ffi::c_void, class: i32, info: *mut std::ffi::c_void, len: u32, returned: *mut u32) -> i32;
            }
            let mut info = [0u32; 14];
            // SAFETY: ObjectBasicInformation=0，info 為完整可寫緩衝區；不移交 handle。
            let status = unsafe { NtQueryObject(raw, 0, info.as_mut_ptr().cast(), std::mem::size_of_val(&info) as u32, std::ptr::null_mut()) };
            if status < 0 || info[1] & 2 == 0 { return Err(io::ErrorKind::InvalidInput.into()); } // FILE_WRITE_DATA
            Ok(Self(unsafe { File::from_raw_handle(raw) }))
        }
    }
    pub fn report(&mut self, endpoint: &str, generation: &str) -> io::Result<()> {
        // endpoint 由本機 listener 產生；generation 在 argv 解析時限為 32 個 hex 字元。
        writeln!(self.0, "{{\"endpoint\":\"{endpoint}\",\"generation\":\"{generation}\"}}")?;
        self.0.flush()
    }
}

/// 測試專用匿名 pipe；writer 由 SharePipe::inherited 唯一接管。
#[cfg(feature = "test-fakes")]
pub fn test_pipe() -> io::Result<(File, u64)> {
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        let mut fds = [-1; 2];
        // SAFETY: fds 有兩個可寫入的 fd 欄位。
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 { return Err(io::Error::last_os_error()); }
        Ok((unsafe { File::from_raw_fd(fds[0]) }, fds[1] as u64))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::FromRawHandle;
        let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: 輸出 handle 欄位有效；測試在同一程序中接管，無需可繼承屬性。
        if unsafe { windows_sys::Win32::System::Pipes::CreatePipe(&mut read, &mut write, std::ptr::null(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((unsafe { File::from_raw_handle(read) }, write as usize as u64))
    }
}

/// 測試刻意把讀端當成回報端；僅借用 handle，不移交所有權。
#[cfg(feature = "test-fakes")]
pub fn test_pipe_read_handle(read: &File) -> u64 {
    #[cfg(unix)]
    { use std::os::fd::AsRawFd; read.as_raw_fd() as u64 }
    #[cfg(windows)]
    { use std::os::windows::io::AsRawHandle; read.as_raw_handle() as usize as u64 }
}
