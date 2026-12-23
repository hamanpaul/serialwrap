//! `ProcessTunnel`（BC-05）承接測試（P4-T5）：無 pipe 分離行程、PID 重用身分核對、整棵樹終止。
//!
//! POSIX 測試逐項標 `#[cfg(unix)]`，Windows 測試逐項標 `#[cfg(windows)]`（不使用檔案級 `#![cfg(unix)]`，
//! 以免排除表內的 Windows 測試）。Windows 測試由 `scripts/rust/win-test.sh --package sw-pal -- process_tunnel` 於原生 Windows 執行（arch §9.4）。
use std::time::{Duration, Instant};
#[cfg(unix)]
use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path};

use sw_pal::process_tunnel::{ProcGroupRef, TunnelProc};
#[cfg(unix)]
use sw_pal::PalErrorKind;

/// 每 20 ms 輪詢條件，直到成立或逾時；回傳最後一次判定結果。
fn wait_until(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 測試用「自身行程」的群組參考：POSIX 為目前 process group。
#[cfg(unix)]
fn self_group() -> ProcGroupRef {
    // SAFETY: getpgid(0) 只讀取目前行程的 process group id。
    ProcGroupRef::Pgid(unsafe { libc::getpgid(0) })
}

/// 測試用「自身行程」的群組參考：Windows 為整棵樹模式。
#[cfg(windows)]
fn self_group() -> ProcGroupRef {
    ProcGroupRef::WinTree
}

#[cfg(unix)]
#[test]
fn posix_terminate_kills_whole_group_including_grandchild() {
    let tmp = tempfile::tempdir().unwrap();
    let t = sw_pal::native().tunnel;
    let p = t
        .spawn_detached(
            &["sh".into(), "-c".into(), "sleep 300 & sleep 300; wait".into()],
            &tmp.path().join("t.log"),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    t.terminate(&p, Duration::from_secs(5)).unwrap();
    assert!(start.elapsed() < Duration::from_secs(6));
    assert!(!t.alive(&p));
    let ProcGroupRef::Pgid(g) = p.group else {
        panic!("posix 必為 Pgid");
    };
    // SAFETY: killpg(pgid, 0) 只探測群組是否存在，不送任何訊號。
    assert_eq!(unsafe { libc::killpg(g, 0) }, -1, "群組內不得殘留行程");
}

#[test]
fn stderr_tail_returns_last_500_bytes_decoded() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("x.log");
    std::fs::write(&log, [b"a".repeat(600), "錯誤".as_bytes().to_vec()].concat()).unwrap();
    let tail = sw_pal::native().tunnel.stderr_tail(&log, 500);
    assert!(tail.ends_with("錯誤") && tail.len() <= 500);
}

#[cfg(unix)]
#[test]
fn spawn_detached_no_pipes_stdout_to_log() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("hi.log");
    let t = sw_pal::native().tunnel;
    let p = t
        .spawn_detached(&["sh".into(), "-c".into(), "echo hi; sleep 30".into()], &log)
        .unwrap();
    let written = wait_until(Duration::from_secs(5), || {
        std::fs::read(&log).map(|b| b == b"hi\n").unwrap_or(false)
    });
    assert!(written, "stdout 應寫入 log，實際內容：{:?}", std::fs::read(&log).ok());
    // stdin 為 NUL：子行程 fd 0 必須指向 /dev/null，且不得是 pipe。
    let fd0 = std::fs::read_link(format!("/proc/{}/fd/0", p.pid)).unwrap();
    assert_eq!(fd0, std::path::PathBuf::from("/dev/null"), "stdin 應為 NUL（/dev/null）");
    // SAFETY: pid 為本測試建立且仍存活的子行程；getsid 僅查詢其 session id。
    assert_eq!(unsafe { libc::getsid(p.pid as libc::pid_t) }, p.pid as libc::pid_t);
    t.terminate(&p, Duration::from_secs(5)).unwrap();
}

#[cfg(unix)]
fn assert_spawn_error(argv: &[String], log: &Path, expected: PalErrorKind) {
    let tunnel = sw_pal::native().tunnel;
    let result = tunnel.spawn_detached(argv, log);
    if let Ok(process) = &result {
        // 若回歸重新出現，先收掉意外建立的子行程，避免失敗測試留下行程。
        let _ = tunnel.terminate(process, Duration::from_millis(100));
    }
    let error = result.expect_err("exec 失敗必須由 spawn_detached 同步回報");
    assert_eq!(error.kind, expected);
    assert!(std::fs::read(log).unwrap_or_default().is_empty(), "exec 失敗不得污染 log");
}

#[cfg(unix)]
#[test]
fn posix_spawn_detached_reports_missing_and_non_executable_programs() {
    let tmp = tempfile::tempdir().unwrap();
    assert_spawn_error(
        &[tmp.path().join("missing-program").display().to_string()],
        &tmp.path().join("missing.log"),
        PalErrorKind::NotFound,
    );

    let program = tmp.path().join("not-executable.sh");
    std::fs::write(&program, b"#!/bin/sh\nexit 0\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_spawn_error(
        &[program.display().to_string()],
        &tmp.path().join("permission.log"),
        PalErrorKind::PermissionDenied,
    );
}

#[cfg(unix)]
#[test]
fn posix_spawn_detached_does_not_inherit_non_cloexec_parent_fds() {
    let tmp = tempfile::tempdir().unwrap();
    let inherited_file = tmp.path().join("parent-only.txt");
    std::fs::write(&inherited_file, b"parent").unwrap();
    let c_path = CString::new(inherited_file.as_os_str().as_bytes()).unwrap();
    // SAFETY: 路徑為 NUL 結尾；此 open 刻意不指定 O_CLOEXEC，以模擬外部非 CLOEXEC fd。
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY) };
    assert!(fd >= 3, "測試需要一個非標準 fd");
    // SAFETY: fd 是上方 open 成功回傳的有效 fd；F_GETFD 不修改 fd 狀態。
    assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC, 0);

    let log = tmp.path().join("fd-check.log");
    let script = format!(
        "if [ -e /proc/self/fd/{fd} ]; then echo inherited; else echo closed; fi"
    );
    let tunnel = sw_pal::native().tunnel;
    let process = tunnel
        .spawn_detached(&["sh".into(), "-c".into(), script], &log)
        .unwrap();
    let wrote_result = wait_until(Duration::from_secs(5), || {
        std::fs::read(&log).is_ok_and(|bytes| !bytes.is_empty())
    });
    if !wrote_result {
        let _ = tunnel.terminate(&process, Duration::from_millis(100));
    }
    // SAFETY: fd 仍由本測試持有，且只關閉此測試建立的描述符。
    unsafe { libc::close(fd) };
    assert!(wrote_result, "子行程應完成 fd 檢查");
    assert_eq!(std::fs::read(&log).unwrap(), b"closed\n");
}

#[cfg(unix)]
#[test]
fn posix_alive_is_true_for_a_running_child() {
    let tmp = tempfile::tempdir().unwrap();
    let tunnel = sw_pal::native().tunnel;
    let process = tunnel
        .spawn_detached(&["sleep".into(), "30".into()], &tmp.path().join("alive.log"))
        .unwrap();
    assert!(tunnel.alive(&process), "執行中的子行程必須回報存活");
    tunnel.terminate(&process, Duration::from_secs(2)).unwrap();
}

#[cfg(unix)]
#[test]
fn posix_alive_is_false_after_child_exits() {
    let tmp = tempfile::tempdir().unwrap();
    let tunnel = sw_pal::native().tunnel;
    let process = tunnel
        .spawn_detached(
            &["sh".into(), "-c".into(), "sleep 0.05; exit 0".into()],
            &tmp.path().join("exited.log"),
        )
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || !tunnel.alive(&process)),
        "結束的子行程（含尚未回收的 zombie）必須回報死亡"
    );
}

#[cfg(unix)]
#[test]
fn posix_terminate_escalates_and_waits_for_term_ignoring_group() {
    let tmp = tempfile::tempdir().unwrap();
    let tunnel = sw_pal::native().tunnel;
    let process = tunnel
        .spawn_detached(
            &["sh".into(), "-c".into(), "trap '' TERM; exec sleep 30".into()],
            &tmp.path().join("ignore-term.log"),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let ProcGroupRef::Pgid(group) = process.group else {
        panic!("POSIX 必須使用 Pgid");
    };
    tunnel
        .terminate(&process, Duration::from_millis(50))
        .unwrap();
    assert!(!tunnel.alive(&process), "SIGKILL 後根行程必須已回收");
    // SAFETY: killpg(group, 0) 僅查詢剛由本測試建立的 process group。
    assert_eq!(unsafe { libc::killpg(group, 0) }, -1, "SIGKILL 後群組不得殘留");
}

#[cfg(unix)]
#[test]
fn posix_rejects_invalid_pid_and_process_group_values() {
    let tunnel = sw_pal::native().tunnel;
    let zero = TunnelProc {
        pid: 0,
        group: ProcGroupRef::Pgid(0),
        start_ticks: None,
    };
    let oversized = TunnelProc {
        pid: i32::MAX as u32 + 1,
        group: ProcGroupRef::Pgid(1),
        start_ticks: None,
    };
    assert!(!tunnel.alive(&zero), "pid 0 不得視為行程存活");
    assert!(!tunnel.alive(&oversized), "超出 pid_t 的 pid 不得轉型後探測");
    assert_eq!(
        tunnel.terminate(&zero, Duration::ZERO).unwrap_err().kind,
        PalErrorKind::InvalidInput
    );
    assert_eq!(
        tunnel.terminate(&oversized, Duration::ZERO).unwrap_err().kind,
        PalErrorKind::InvalidInput
    );
}

#[test]
fn alive_false_after_pid_reuse_ticks_mismatch() {
    let p = TunnelProc {
        pid: std::process::id(),
        group: self_group(),
        start_ticks: Some(1),
    };
    assert!(
        !sw_pal::native().tunnel.alive(&p),
        "start_ticks 不符時必須視為 PID 已重用（原行程已結束）"
    );
}

#[test]
fn supports_control_master_by_platform() {
    assert_eq!(
        sw_pal::native().tunnel.supports_control_master(),
        cfg!(unix),
        "POSIX 為 true；原生 Windows 為 false"
    );
}

/// Toolhelp32 快照與行程身分輔助（僅 Windows 測試使用；屬測試程式，不是受測實作）。
#[cfg(windows)]
mod win32_tree {
    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, WaitForSingleObject,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;

    /// Toolhelp32 的一列：pid、parent pid、image 名稱。
    #[derive(Clone, Debug)]
    pub struct Row {
        pub pid: u32,
        pub ppid: u32,
        pub image: String,
    }

    /// 以 Toolhelp32 列出目前所有行程。
    pub fn snapshot() -> Vec<Row> {
        // SAFETY: 快照句柄於回傳前關閉；PROCESSENTRY32W 以 dwSize 初始化後才交給系統填寫。
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            assert_ne!(snap, INVALID_HANDLE_VALUE, "CreateToolhelp32Snapshot 失敗");
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut rows = Vec::new();
            if Process32FirstW(snap, &mut entry) != 0 {
                loop {
                    let len = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    rows.push(Row {
                        pid: entry.th32ProcessID,
                        ppid: entry.th32ParentProcessID,
                        image: String::from_utf16_lossy(&entry.szExeFile[..len]),
                    });
                    if Process32NextW(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
            rows
        }
    }

    /// 測試持有的行程 handle（SYNCHRONIZE＋QUERY_LIMITED）；持有期間該 pid 不會被重用。
    pub struct Proc {
        pub pid: u32,
        pub ppid: u32,
        pub image: String,
        pub created: u64,
        handle: HANDLE,
    }

    impl Proc {
        /// 開啟 `pid` 並讀 CreationTime；行程已不存在或無權限開啟時回 `None`。
        pub fn open(pid: u32, ppid: u32, image: &str) -> Option<Proc> {
            // SAFETY: OpenProcess 回傳本行程擁有的新 handle（不繼承）；失敗時為 null。
            let handle = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE_ACCESS,
                    0,
                    pid,
                )
            };
            if handle.is_null() {
                return None;
            }
            let mut times = [FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            }; 4];
            let [creation, exit, kernel, user] = &mut times;
            // SAFETY: handle 有效；四個 FILETIME 均為可寫輸出欄位。
            if unsafe { GetProcessTimes(handle, creation, exit, kernel, user) } == 0 {
                // SAFETY: handle 由上方 OpenProcess 取得，只關閉一次。
                unsafe { CloseHandle(handle) };
                return None;
            }
            let created = ((times[0].dwHighDateTime as u64) << 32) | times[0].dwLowDateTime as u64;
            Some(Proc {
                pid,
                ppid,
                image: image.to_string(),
                created,
                handle,
            })
        }

        /// 這個行程實例是否已結束（handle 已 signalled）。
        pub fn exited(&self) -> bool {
            // SAFETY: handle 在 Proc 存活期間有效。
            unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
        }

        /// exit code（仍在執行時為 STILL_ACTIVE）；讀取失敗回 `None`。
        pub fn exit_code(&self) -> Option<u32> {
            let mut code = 0;
            // SAFETY: handle 有效；code 為可寫輸出。
            (unsafe { GetExitCodeProcess(self.handle, &mut code) } != 0).then_some(code)
        }

        pub fn describe(&self, root_created: u64) -> String {
            format!(
                "pid={} image={} ppid={} created={} root_created={} exited={} exit_code={:?}（STILL_ACTIVE={}）",
                self.pid,
                self.image,
                self.ppid,
                self.created,
                root_created,
                self.exited(),
                self.exit_code(),
                STILL_ACTIVE,
            )
        }
    }

    impl Drop for Proc {
        fn drop(&mut self) {
            // SAFETY: handle 由 Proc::open 取得，只在此關閉一次。
            unsafe { CloseHandle(self.handle) };
        }
    }

    /// `root` 的子孫，判定與產品相同：沿 parent pid 鏈，且子行程 CreationTime 不早於父行程
    /// （排除 parent pid 被重用後掛在新根底下的無關行程）；開不了的候選不算。
    pub fn descendants(root: &Proc) -> Vec<Proc> {
        let rows = snapshot();
        let mut found: Vec<Proc> = Vec::new();
        let mut frontier = vec![(root.pid, root.created)];
        while let Some((parent, parent_created)) = frontier.pop() {
            for row in &rows {
                if row.ppid != parent || row.pid == parent || row.pid == root.pid {
                    continue;
                }
                if found.iter().any(|p| p.pid == row.pid) {
                    continue;
                }
                let Some(child) = Proc::open(row.pid, row.ppid, &row.image) else {
                    continue;
                };
                if child.created >= parent_created {
                    frontier.push((child.pid, child.created));
                    found.push(child);
                }
            }
        }
        found
    }
}

#[cfg(windows)]
#[test]
fn windows_terminate_tree_kills_child_and_grandchild() {
    use win32_tree::{descendants, Proc};

    let tmp = tempfile::tempdir().unwrap();
    let t = sw_pal::native().tunnel;
    let p = t
        .spawn_detached(
            &[
                "cmd".into(),
                "/c".into(),
                "start /b ping -n 300 127.0.0.1 & ping -n 300 127.0.0.1".into(),
            ],
            &tmp.path().join("tree.log"),
        )
        .unwrap();
    let root = Proc::open(p.pid, 0, "cmd.exe").expect("開啟根行程");
    assert_eq!(
        Some(root.created),
        p.start_ticks,
        "根行程身分須與 spawn 回報一致"
    );
    // 前置條件：cmd 下方已形成兩個 ping 子孫（start /b 與前景 ping）。以 image 名稱計數，
    // 不以子孫數量計：conhost 也是 cmd 的子行程，「conhost＋一個 ping」不代表 cmd 已啟動完兩個 ping。
    let ping_count = |kids: &[Proc]| {
        kids.iter()
            .filter(|kid| kid.image.eq_ignore_ascii_case("ping.exe"))
            .count()
    };
    let formed = wait_until(Duration::from_secs(5), || {
        ping_count(&descendants(&root)) >= 2
    });
    assert!(formed, "前置條件不成立：cmd 未產生兩個 ping 子孫行程");
    // 在 terminate 前持有每個子孫的 handle：之後以「這個行程實例已結束」判定，
    // 不以「pid 不在 Toolhelp32 快照」判定——已結束但仍被他人（例如系統服務）持有 handle 的行程
    // 物件會短暫留在快照裡，pid 被重用時也會誤認；兩者都不是同一個行程實例仍在執行。
    let kids = descendants(&root);
    assert!(
        ping_count(&kids) >= 2,
        "前置條件不成立：terminate 前的子孫：{}",
        {
            kids.iter()
                .map(|k| k.describe(root.created))
                .collect::<Vec<_>>()
                .join("；")
        }
    );
    t.terminate(&p, Duration::from_secs(5)).unwrap();
    assert!(
        root.exited(),
        "根行程不得殘留：{}",
        root.describe(root.created)
    );
    for kid in &kids {
        assert!(
            kid.exited(),
            "子孫行程不得殘留：{}",
            kid.describe(root.created)
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_alive_never_terminates() {
    let tmp = tempfile::tempdir().unwrap();
    let t = sw_pal::native().tunnel;
    let p = t
        .spawn_detached(
            &["ping".into(), "-n".into(), "300".into(), "127.0.0.1".into()],
            &tmp.path().join("alive.log"),
        )
        .unwrap();
    for i in 0..50 {
        assert!(t.alive(&p), "第 {i} 次 alive 呼叫不得終止或誤判目標行程");
    }
    assert!(t.alive(&p), "50 次 alive 之後目標行程仍必須存活");
    t.terminate(&p, Duration::from_secs(5)).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_terminate_root_pid_reused_not_signalled() {
    let mut helper = std::process::Command::new("ping")
        .args(["-n", "300", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // 以真實 helper 的 pid 搭配錯誤的 start_ticks，模擬 PID 已被其他行程重用。
    let stale = TunnelProc {
        pid: helper.id(),
        group: ProcGroupRef::WinTree,
        start_ticks: Some(1),
    };
    let result = sw_pal::native().tunnel.terminate(&stale, Duration::from_secs(5));
    let still_running = helper.try_wait().unwrap().is_none();
    // 清理：無論結果如何都結束 helper，避免測試失敗時殘留行程。
    let _ = helper.kill();
    let _ = helper.wait();
    assert!(result.is_ok(), "身分不符時 terminate 應回 Ok：{result:?}");
    assert!(still_running, "PID 重用情境下 helper 不得被終止");
}

#[cfg(windows)]
#[test]
fn windows_terminate_without_ctrl_break_finishes_fast() {
    let tmp = tempfile::tempdir().unwrap();
    let t = sw_pal::native().tunnel;
    let p = t
        .spawn_detached(
            &["ping".into(), "-n".into(), "300".into(), "127.0.0.1".into()],
            &tmp.path().join("fast.log"),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    t.terminate(&p, Duration::from_secs(5)).unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "不得白等 grace（Ctrl-Break 送不到獨立 console），實際 {elapsed:?}"
    );
    assert!(!t.alive(&p), "terminate 返回後目標行程必須已結束");
}
