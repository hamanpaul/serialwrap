//! Windows CreateProcess 與 Job Object 委派。

use crate::process::ExecOpts;
use crate::traits::{windows_win32_error, PalError, PalErrorKind, ProcessCtl};
use std::collections::BTreeMap;
use crate::process_tunnel::windows::{set_inheritable, AttributeList};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::Command;
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{
    CloseHandle, FreeLibrary, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, SetConsoleCtrlHandler, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    STARTUPINFOW,
};
use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeProcessCtl;

impl ProcessCtl for NativeProcessCtl {
    fn spawn_elevated(
        &self,
        exe: &std::path::Path,
        args: &[String],
    ) -> crate::traits::PalResult<crate::traits::ElevatedOutcome> {
        use crate::traits::ElevatedOutcome;
        use std::ffi::OsStr;

        if exe.as_os_str().encode_wide().any(|unit| unit == 0)
            || args
                .iter()
                .any(|arg| arg.encode_utf16().any(|unit| unit == 0))
        {
            return Err(crate::traits::PalError::plain(
                PalErrorKind::InvalidInput,
                "embedded null byte",
            ));
        }

        let mut shell_name: Vec<u16> = OsStr::new("shell32.dll").encode_wide().collect();
        shell_name.push(0);
        let module = unsafe {
            LoadLibraryExW(
                shell_name.as_ptr(),
                ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(windows_win32_error(unsafe { GetLastError() }));
        }

        let procedure = unsafe { GetProcAddress(module, c"ShellExecuteExW".as_ptr().cast()) };
        let Some(procedure) = procedure else {
            let code = unsafe { GetLastError() };
            unsafe { FreeLibrary(module) };
            return Err(windows_win32_error(code));
        };
        // Shell32 只在明確選用提權時動態載入，避免產品匯入表新增 ShellExecuteExW。
        let shell_execute: unsafe extern "system" fn(*mut SHELLEXECUTEINFOW) -> i32 =
            unsafe { std::mem::transmute(procedure) };

        let mut verb: Vec<u16> = OsStr::new("runas").encode_wide().collect();
        verb.push(0);
        let mut file: Vec<u16> = exe.as_os_str().encode_wide().collect();
        file.push(0);
        let mut parameters =
            quote_command_line(&args.iter().map(OsString::from).collect::<Vec<_>>());
        parameters.push(0);
        let mut info = SHELLEXECUTEINFOW::default();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = if args.is_empty() {
            ptr::null()
        } else {
            parameters.as_ptr()
        };
        info.nShow = 0;

        let result = unsafe { shell_execute(&mut info) };
        if result == 0 {
            let code = unsafe { GetLastError() };
            unsafe { FreeLibrary(module) };
            if code == 1223 {
                return Ok(ElevatedOutcome::Declined);
            }
            return Err(windows_win32_error(code));
        }
        if info.hProcess.is_null() {
            unsafe { FreeLibrary(module) };
            return Err(crate::traits::PalError::plain(
                PalErrorKind::Io,
                "ShellExecuteExW 未回傳提權行程 handle",
            ));
        }

        let wait = unsafe { WaitForSingleObject(info.hProcess, INFINITE) };
        let mut exit_code = 0u32;
        let got_exit_code = wait == WAIT_OBJECT_0
            && unsafe { GetExitCodeProcess(info.hProcess, &mut exit_code) } != 0;
        let wait_error = if got_exit_code {
            None
        } else {
            Some(unsafe { GetLastError() })
        };
        unsafe {
            CloseHandle(info.hProcess);
            FreeLibrary(module);
        }
        if let Some(code) = wait_error {
            return Err(windows_win32_error(code));
        }
        Ok(ElevatedOutcome::Exited(exit_code as i32))
    }

    fn exec_or_wait(&self, argv: &[OsString], env_add: &[(String, String)]) -> PalError {
        self.exec_or_wait_opts(
            argv,
            env_add,
            ExecOpts {
                no_window: false,
                kill_on_close: true,
            },
        )
    }

    fn exec_or_wait_opts(
        &self,
        argv: &[OsString],
        env_add: &[(String, String)],
        opts: ExecOpts,
    ) -> PalError {
        if argv.is_empty() {
            return windows_win32_error(87);
        }
        let mut application: Vec<u16> = argv[0].encode_wide().collect();
        if application.contains(&0)
            || argv
                .iter()
                .any(|arg| arg.encode_wide().any(|unit| unit == 0))
        {
            return PalError::plain(PalErrorKind::InvalidInput, "embedded null byte");
        }
        application.push(0);
        let application_name = if Path::new(&argv[0]).is_absolute() {
            application.as_ptr()
        } else {
            ptr::null()
        };
        let mut command_line = quote_command_line(argv);
        command_line.push(0);
        let mut environment = environment_block(env_add);
        let mut startup = STARTUPINFOW::default();
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        // GUI launcher 無 console 時仍須把由父行程繼承的 pipe／檔案 handle 傳給 helper。
        // 沒有三個有效 handle（例如 windows-task 無 console 啟動）時保留系統預設。
        // SAFETY: GetStdHandle 只讀取目前行程的預定標準 handle；後續只在三者皆非空且有效時轉交，未解參考 handle。
        let std_handles = unsafe {
            [
                GetStdHandle(STD_INPUT_HANDLE),
                GetStdHandle(STD_OUTPUT_HANDLE),
                GetStdHandle(STD_ERROR_HANDLE),
            ]
        };
        if std_handles
            .iter()
            .all(|handle| !handle.is_null() && *handle != INVALID_HANDLE_VALUE)
        {
            startup.dwFlags |= STARTF_USESTDHANDLES;
            startup.hStdInput = std_handles[0];
            startup.hStdOutput = std_handles[1];
            startup.hStdError = std_handles[2];
        }
        let mut process_info = PROCESS_INFORMATION::default();

        // 與 event handler 的 pipe 建立／CreateProcessW 互斥：bInheritHandles=TRUE 且無 HANDLE_LIST 時，
        // 不得繼承 handler 的可繼承子端 pipe（審查 96b28dd_06c61d0 L3）。
        let _spawn_guard = super::WIN_SPAWN_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // SAFETY: 所有 UTF-16 緩衝區皆以 NUL 結尾，且呼叫期間保持可寫並有效。
        let created = unsafe {
            CreateProcessW(
                application_name,
                command_line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                1,
                CREATE_SUSPENDED
                    | CREATE_UNICODE_ENVIRONMENT
                    | if opts.no_window { CREATE_NO_WINDOW } else { 0 },
                environment.as_mut_ptr().cast(),
                ptr::null(),
                &startup,
                &mut process_info,
            )
        };
        if created == 0 {
            // SAFETY: GetLastError 讀取目前執行緒最近一次 Win32 錯誤。
            return unsafe { windows_win32_error(GetLastError()) };
        }

        let job = if opts.kill_on_close {
            // SAFETY: NULL attributes 與名稱建立匿名 Job Object。
            let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if job.is_null() {
                let error = last_error();
                terminate_and_close(&process_info, ptr::null_mut());
                return error;
            }
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // 只設 KILL_ON_JOB_CLOSE，不設 SILENT_BREAKAWAY_OK：實測（Windows 11 26200）該旗標會讓
            // 一般 CreateProcess 建立的孫行程靜默脫離 Job（即使未要求 breakaway），launcher 被終止後孫行程仍存活，
            // 違反委派的終止傳遞不變式。正常結束時的背景子行程保留由 release_kill_on_close 處理。
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: limits 為正確大小且完整初始化的 Job Object 結構。
            let configured = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if configured == 0 {
                let error = last_error();
                terminate_and_close(&process_info, job);
                return error;
            }
            // SAFETY: process_info.hProcess 與 job 均由本次 Win32 建立呼叫取得。
            let assigned = unsafe { AssignProcessToJobObject(job, process_info.hProcess) };
            if assigned == 0 {
                let error = last_error();
                terminate_and_close(&process_info, job);
                return error;
            }
            job
        } else {
            ptr::null_mut()
        };
        // SAFETY: 將忽略 Ctrl-C 的旗標設在子行程建立後，避免旗標被子行程繼承。
        if unsafe { SetConsoleCtrlHandler(None, 1) } == 0 {
            let error = last_error();
            terminate_and_close(&process_info, job);
            return error;
        }
        // SAFETY: hThread 是 CreateProcessW 回傳的有效暫停執行緒控制代碼。
        if unsafe { ResumeThread(process_info.hThread) } == u32::MAX {
            let error = last_error();
            restore_ctrl_handler();
            terminate_and_close(&process_info, job);
            return error;
        }
        // SAFETY: WaitForSingleObject 等待有效 process handle，不設逾時。
        let wait_status = unsafe { WaitForSingleObject(process_info.hProcess, INFINITE) };
        if wait_status != WAIT_OBJECT_0 {
            let error = last_error();
            restore_ctrl_handler();
            terminate_and_close(&process_info, job);
            return error;
        }
        let mut exit_code = 0u32;
        // SAFETY: exit_code 是可寫 u32，handle 指向已等待完成的子行程。
        let got_code = unsafe { GetExitCodeProcess(process_info.hProcess, &mut exit_code) };
        let exit_error = (got_code == 0).then(last_error);
        restore_ctrl_handler();
        // 子行程已正常結束：先解除 KILL_ON_JOB_CLOSE 再關閉 Job，使背景啟動的孫行程（例如 daemon start 建立的 daemon）
        // 照常存活，與 Python 基線一致。launcher 若被 TerminateProcess 終止，此步驟不會執行，Job 仍會連帶結束所有子孫。
        let release_error = if job.is_null() {
            None
        } else {
            release_kill_on_close(job)
        };
        // SAFETY: thread 與 process handle 各關閉一次；Job Object 若建立也只關閉一次。
        unsafe {
            CloseHandle(process_info.hThread);
            CloseHandle(process_info.hProcess);
            if !job.is_null() {
                CloseHandle(job);
            }
        }
        if let Some(error) = release_error {
            return error;
        }
        if let Some(error) = exit_error {
            return error;
        }
        std::process::exit(exit_code as i32)
    }

    fn spawn_daemon_in(
        &self,
        argv: &[String],
        env: &[(OsString, OsString)],
        detached: bool,
        cwd: Option<&Path>,
    ) -> crate::traits::PalResult<crate::traits::ChildHandle> {
        if argv.is_empty() {
            return Err(windows_win32_error(87));
        }
        let (pid, process) = if detached {
            spawn_detached(argv, env, cwd)?
        } else {
            let mut command = Command::new(&argv[0]);
            command
                .args(&argv[1..])
                .env_clear()
                .envs(env.iter().map(|(key, value)| (key, value)));
            if let Some(cwd) = cwd {
                command.current_dir(cwd);
            }
            let child = command.spawn().map_err(process_io_error)?;
            (child.id(), OwnedHandle::from(child))
        };
        let mut handle = crate::traits::ChildHandle::new(pid);
        handle.native = Some(Arc::new(process));
        Ok(handle)
    }

    fn poll(&self, child: &crate::traits::ChildHandle) -> Option<i64> {
        let mut cached = child
            .exit_code
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(code) = *cached {
            return Some(code);
        }
        let native = child.native.as_ref()?.as_raw_handle() as HANDLE;
        // SAFETY: handle 由 ChildHandle 持有；逾時 0 只查詢是否已結束。
        if unsafe { WaitForSingleObject(native, 0) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut exit_code = 0u32;
        // SAFETY: handle 同上且行程已結束；exit_code 指向可寫 u32。
        if unsafe { GetExitCodeProcess(native, &mut exit_code) } == 0 {
            return None;
        }
        let code = i64::from(exit_code);
        *cached = Some(code);
        Some(code)
    }

    fn call_foreground(
        &self,
        argv: &[String],
        env: &[(OsString, OsString)],
    ) -> crate::traits::PalResult<i64> {
        if argv.is_empty() {
            return Err(windows_win32_error(87));
        }
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .envs(env.iter().map(|(key, value)| (key, value)))
            .spawn()
            .map_err(process_io_error)?;
        let _status = child.wait().map_err(process_io_error)?;
        let mut exit_code = 0u32;
        // SAFETY: hProcess 由此 Child 持有，exit_code 指向可寫 u32。
        if unsafe { GetExitCodeProcess(child.as_raw_handle() as HANDLE, &mut exit_code) } == 0 {
            return Err(last_error());
        }
        Ok(i64::from(exit_code))
    }
}

fn process_io_error(error: std::io::Error) -> PalError {
    match error.raw_os_error() {
        Some(code) if code >= 0 => windows_win32_error(code as u32),
        _ if error.kind() == std::io::ErrorKind::InvalidInput => {
            PalError::plain(PalErrorKind::InvalidInput, error.to_string())
        }
        _ => PalError::plain(PalErrorKind::Io, error.to_string()),
    }
}

fn last_error() -> PalError {
    // SAFETY: GetLastError 讀取目前執行緒最近一次 Win32 錯誤。
    unsafe { windows_win32_error(GetLastError()) }
}

/// 解除 Job 的 KILL_ON_JOB_CLOSE（清空 LimitFlags）。失敗時回傳錯誤；呼叫端仍會關閉 Job，不留下狀態不明的 Job。
fn release_kill_on_close(job: HANDLE) -> Option<PalError> {
    let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: limits 為正確大小且完整初始化（LimitFlags 為 0）的 Job Object 結構；job 由呼叫端持有且有效。
    let configured = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    (configured == 0).then(last_error)
}

fn restore_ctrl_handler() {
    // SAFETY: 移除前一個 NULL handler 登記的忽略 Ctrl-C 旗標。
    unsafe { SetConsoleCtrlHandler(None, 0) };
}

fn terminate_and_close(info: &PROCESS_INFORMATION, job: HANDLE) {
    // SAFETY: process/thread handles 由成功的 CreateProcessW 建立；job 可能為 NULL。
    unsafe {
        let _ = TerminateProcess(info.hProcess, 1);
        CloseHandle(info.hThread);
        CloseHandle(info.hProcess);
        if !job.is_null() {
            CloseHandle(job);
        }
    }
}

pub(super) fn quote_command_line(argv: &[OsString]) -> Vec<u16> {
    let mut result = Vec::new();
    for (index, arg) in argv.iter().enumerate() {
        if index > 0 {
            result.push(b' ' as u16);
        }
        let units: Vec<u16> = arg.encode_wide().collect();
        let needs_quotes = units.is_empty()
            || units
                .iter()
                .any(|unit| *unit == b' ' as u16 || *unit == b'\t' as u16 || *unit == b'"' as u16);
        if !needs_quotes {
            result.extend(units);
            continue;
        }
        result.push(b'"' as u16);
        let mut backslashes = 0usize;
        for unit in units {
            if unit == b'\\' as u16 {
                backslashes += 1;
            } else if unit == b'"' as u16 {
                result.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2 + 1));
                result.push(unit);
                backslashes = 0;
            } else {
                result.extend(std::iter::repeat_n(b'\\' as u16, backslashes));
                result.push(unit);
                backslashes = 0;
            }
        }
        result.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2));
        result.push(b'"' as u16);
    }
    result
}

fn environment_block(env_add: &[(String, String)]) -> Vec<u16> {
    encode_environment(
        std::env::vars_os().chain(env_add.iter().map(|(key, value)| (key.into(), value.into()))),
    )
}

/// 編成 `CreateProcessW` 的環境區塊：名稱不分大小寫、後者覆蓋前者，依大寫名稱的 UTF-16 順序排列，以雙 NUL 結尾。
fn encode_environment(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<u16> {
    // 單一碼元對應的大寫（與 Windows 的名稱比較相同，不做一對多轉換）；孤立的 surrogate 保留原值，不同名稱不會相撞。
    let upper = |unit: u16| {
        let Some(mut mapped) = char::from_u32(u32::from(unit)).map(char::to_uppercase) else {
            return unit;
        };
        match (mapped.next(), mapped.next()) {
            (Some(single), None) => u16::try_from(u32::from(single)).unwrap_or(unit),
            _ => unit,
        }
    };
    let mut entries = BTreeMap::<Vec<u16>, (OsString, OsString)>::new();
    for (key, value) in vars {
        entries.insert(key.encode_wide().map(upper).collect(), (key, value));
    }
    let mut block = Vec::new();
    for (_, (key, value)) in entries {
        block.extend(key.encode_wide());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    if block.len() == 1 {
        block.push(0);
    }
    block
}

/// 啟動背景 daemon；只把自己開的兩個空裝置 handle 傳給它。
///
/// 呼叫端可能帶著標準串流以外的可繼承 handle：PowerShell 執行外部程式、WSL 執行 Windows 程式時都會多傳
/// 幾條管線。daemon 若一併繼承，呼叫端要等 daemon 停止才讀得到管線結尾（issue 487），所以用
/// `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 明列可繼承的 handle，而不是逐一取消旗標。
fn spawn_detached(
    argv: &[String],
    env: &[(OsString, OsString)],
    cwd: Option<&Path>,
) -> crate::traits::PalResult<(u32, OwnedHandle)> {
    let args: Vec<OsString> = argv.iter().map(OsString::from).collect();
    let has_nul = |value: &OsStr| value.encode_wide().any(|unit| unit == 0);
    if args.iter().any(|arg| has_nul(arg))
        || env.iter().any(|(key, value)| has_nul(key) || has_nul(value))
        || cwd.is_some_and(|dir| has_nul(dir.as_os_str()))
    {
        return Err(PalError::plain(PalErrorKind::InvalidInput, "embedded null byte"));
    }
    // 名稱以 `=` 開頭的是 Windows 記錄各磁碟目前目錄的隱藏變數，照原樣傳遞。
    let bad_name = |key: &OsStr| key.is_empty() || key.encode_wide().skip(1).any(|unit| unit == u16::from(b'='));
    if env.iter().any(|(key, _)| bad_name(key)) {
        return Err(PalError::plain(PalErrorKind::InvalidInput, "illegal environment variable name"));
    }
    let wide = |value: &OsStr| -> Vec<u16> { value.encode_wide().chain([0]).collect() };
    // 絕對路徑的檔案存在時直接指定執行檔；其餘交給 CreateProcessW 依命令列搜尋並補上 .exe。
    let program = Path::new(&argv[0]);
    let application = (program.is_absolute() && program.is_file()).then(|| wide(&args[0]));
    let mut command_line = quote_command_line(&args);
    command_line.push(0);
    let mut environment = encode_environment(env.iter().cloned());
    let directory = cwd.map(|dir| wide(dir.as_os_str()));

    let input = File::open(r"\\.\NUL").map_err(process_io_error)?;
    let output = OpenOptions::new()
        .write(true)
        .open(r"\\.\NUL")
        .map_err(process_io_error)?;
    let mut handles = [
        input.as_raw_handle() as HANDLE,
        output.as_raw_handle() as HANDLE,
    ];
    for handle in handles {
        // SAFETY: handle 由上方的 File 持有；只設定繼承旗標，File 於本函式結束時關閉。
        unsafe { set_inheritable(handle, true)? };
    }
    let attributes = AttributeList::new(1)?;
    // SAFETY: attributes 已初始化；handles 在 CreateProcessW 返回前都有效。
    if unsafe {
        UpdateProcThreadAttribute(
            attributes.as_ptr(),
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_mut_ptr().cast(),
            std::mem::size_of_val(&handles),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(last_error());
    }
    let mut startup = STARTUPINFOEXW {
        lpAttributeList: attributes.as_ptr(),
        ..Default::default()
    };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[1];
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: 所有 UTF-16 緩衝區皆以 NUL 結尾；startup、attributes 與 handles 於呼叫期間有效。
    let created = unsafe {
        CreateProcessW(
            application.as_ref().map_or(ptr::null(), |path| path.as_ptr()),
            command_line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            DETACHED_PROCESS
                | CREATE_NEW_PROCESS_GROUP
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_mut_ptr().cast(),
            directory.as_ref().map_or(ptr::null(), |path| path.as_ptr()),
            (&startup.StartupInfo) as *const _,
            &mut info,
        )
    };
    if created == 0 {
        return Err(last_error());
    }
    // SAFETY: 兩個 handle 由成功的 CreateProcessW 建立，這裡是唯一擁有者；執行緒 handle 用不到，立即關閉。
    unsafe {
        CloseHandle(info.hThread);
        Ok((info.dwProcessId, OwnedHandle::from_raw_handle(info.hProcess as _)))
    }
}

#[cfg(test)]
#[path = "windows_coverage_tests.rs"]
mod coverage_v053;
