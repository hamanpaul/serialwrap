//! 僅建立測試子行程；不提權、不啟動任何實際 daemon。
use super::*;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

// 只供此測試建立的子行程：可核對磁碟內容與結束碼，不依賴 shell 引號規則。
fn exit_probe_if_requested() {
    if std::env::var_os("SW_COV_PROCESS_HELPER").is_some() {
        std::fs::write(
            std::env::var_os("SW_COV_FILE_PATH").unwrap(),
            std::env::var("SW_COV_VALUE").unwrap(),
        )
        .unwrap();
        std::process::exit(37);
    }
}

#[test]
fn quote_roundtrips_empty_quotes_slashes_and_wide_units() {
    let cases: Vec<Vec<OsString>> = vec![
        vec!["plain".into(), "two words".into(), "".into()],
        vec![r#"a\"b"#.into(), r"a\".into(), "\t".into(), "繁中".into()],
        vec![OsString::from_wide(&[0xd800, 32, 0xdc00, 92, 34, 92])],
    ];
    for mut argv in cases {
        argv.insert(0, "probe.exe".into());
        let mut encoded = quote_command_line(&argv);
        encoded.push(0);
        let mut count = 0;
        // 安全性：測試提供完整 NUL 結尾命令列，系統配置結果以 LocalFree 釋放。
        let decoded = unsafe {
            windows_sys::Win32::UI::Shell::CommandLineToArgvW(encoded.as_ptr(), &mut count)
        };
        assert!(!decoded.is_null());
        let actual: Vec<OsString> = (0..count as usize)
            .map(|i| unsafe {
                let ptr = *decoded.add(i);
                let mut len = 0;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                OsString::from_wide(std::slice::from_raw_parts(ptr, len))
            })
            .collect();
        unsafe { windows_sys::Win32::Foundation::LocalFree(decoded.cast()) };
        assert_eq!(actual, argv);
    }
}

#[test]
fn argument_errors_and_self_owned_children() {
    exit_probe_if_requested();
    if std::env::var_os("SW_COV_PROCESS_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "process::windows::coverage_v053::argument_errors_and_self_owned_children",
                "--nocapture",
            ])
            .env("SW_COV_PROCESS_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("測試子行程結果已驗證"));
        return;
    }
    let ctl = NativeProcessCtl;
    assert_eq!(ctl.exec_or_wait(&[], &[]).kind, PalErrorKind::InvalidInput);
    assert_eq!(
        ctl.exec_or_wait(&["x\0y".into()], &[]).py_message,
        "embedded null byte"
    );
    assert_eq!(
        ctl.spawn_elevated(Path::new("x\0y"), &[]).unwrap_err().kind,
        PalErrorKind::InvalidInput
    );
    assert_eq!(
        ctl.call_foreground(&[], &[]).unwrap_err().kind,
        PalErrorKind::InvalidInput
    );
    assert_eq!(
        ctl.spawn_daemon(&[], &[], false).err().unwrap().kind,
        PalErrorKind::InvalidInput
    );
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("child.txt");
    let argv = vec![
        std::env::current_exe().unwrap().display().to_string(),
        "--exact".into(),
        "process::windows::coverage_v053::argument_errors_and_self_owned_children".into(),
    ];
    let mut env: Vec<(OsString, OsString)> = vec![
        ("SYSTEMROOT".into(), std::env::var_os("SYSTEMROOT").unwrap()),
        ("SW_COV_PROCESS_HELPER".into(), "1".into()),
        ("SW_COV_FILE_PATH".into(), target.as_os_str().to_owned()),
        ("SW_COV_VALUE".into(), "child-only".into()),
    ];
    if let Some(value) = std::env::var_os("LLVM_PROFILE_FILE") {
        env.push(("LLVM_PROFILE_FILE".into(), value));
    }
    assert_eq!(ctl.call_foreground(&argv, &env).unwrap(), 37);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap().trim(),
        "child-only"
    );
    for detached in [false, true] {
        std::fs::remove_file(&target).unwrap();
        assert!(!target.exists());
        let child = ctl.spawn_daemon(&argv, &env, detached).unwrap();
        // 用實際行程 handle 等待退出，poll 不依賴固定 sleep 或行程耗時。
        let process = child.native.as_ref().unwrap().as_raw_handle() as HANDLE;
        assert_eq!(unsafe { WaitForSingleObject(process, 30_000) }, WAIT_OBJECT_0);
        assert_eq!(ctl.poll(&child), Some(37));
        assert_eq!(ctl.poll(&child), Some(37));
        assert_eq!(
            std::fs::read_to_string(&target).unwrap().trim(),
            "child-only"
        );
    }
    assert_eq!(
        ctl.call_foreground(
            &[root.path().join("missing.exe").display().to_string()],
            &env
        )
        .unwrap_err()
        .kind,
        PalErrorKind::NotFound
    );
    for (io, kind) in [
        (std::io::Error::from_raw_os_error(2), PalErrorKind::NotFound),
        (
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid"),
            PalErrorKind::InvalidInput,
        ),
        (std::io::Error::other("other"), PalErrorKind::Io),
    ] {
        assert_eq!(process_io_error(io).kind, kind);
    }
    println!("測試子行程結果已驗證");
}

#[test]
fn environment_block_overrides_case_insensitively_and_has_double_nul() {
    let block = environment_block(&[
        ("Sw_Cov_Key".into(), "first".into()),
        ("SW_COV_KEY".into(), "last=值".into()),
    ]);
    assert_eq!(&block[block.len() - 2..], &[0, 0]);
    let rows: Vec<String> = block
        .split(|x| *x == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf16(s).unwrap())
        .collect();
    assert_eq!(
        rows.iter()
            .filter(|r| r.to_lowercase().starts_with("sw_cov_key="))
            .collect::<Vec<_>>(),
        vec![&"SW_COV_KEY=last=值".to_string()]
    );
    assert!(rows
        .windows(2)
        .all(|p| p[0].split('=').next().unwrap().to_uppercase()
            <= p[1].split('=').next().unwrap().to_uppercase()));
}

#[test]
fn environment_names_sort_as_windows_does_and_lone_surrogates_stay_distinct() {
    let name = |unit: u16| OsString::from_wide(&[unit]);
    let block = encode_environment(
        [
            ("foo_bar".into(), "1".into()),
            ("FOOA".into(), "2".into()),
            (name(0xd800), "3".into()),
            (name(0xd801), "4".into()),
        ]
        .into_iter(),
    );
    let rows: Vec<&[u16]> = block.split(|unit| *unit == 0).filter(|row| !row.is_empty()).collect();
    let wide = |text: &str| text.encode_utf16().collect::<Vec<u16>>();
    assert_eq!(
        rows,
        [
            wide("FOOA=2").as_slice(),
            wide("foo_bar=1").as_slice(),
            &[0xd800, b'='.into(), b'3'.into()],
            &[0xd801, b'='.into(), b'4'.into()],
        ]
    );
}

#[test]
fn detached_daemon_rejects_invalid_environment_names() {
    for name in ["", "A=B"] {
        let error = spawn_detached(&["x.exe".into()], &[(name.into(), "v".into())], None).err().unwrap();
        assert_eq!(error.kind, PalErrorKind::InvalidInput, "{name:?}");
    }
}

#[test]
fn exec_exit_code_and_environment_are_observed_in_parent() {
    exit_probe_if_requested();
    const ROLE: &str = "SW_COV_EXEC_CHILD";
    if let Some(role) = std::env::var_os(ROLE) {
        let root = PathBuf::from(std::env::var_os("SW_COV_ROOT").unwrap());
        let args = vec![
            std::env::current_exe().unwrap().into_os_string(),
            "--exact".into(), "process::windows::coverage_v053::exec_exit_code_and_environment_are_observed_in_parent".into(),
        ];
        let error = NativeProcessCtl.exec_or_wait_opts(
            &args,
            &[
                ("SW_COV_PROCESS_HELPER".into(), "1".into()),
                (
                    "SW_COV_FILE_PATH".into(),
                    root.join("exec.txt").display().to_string(),
                ),
                ("SW_COV_VALUE".into(), "exec-child".into()),
            ],
            ExecOpts {
                no_window: true,
                kill_on_close: role == "job",
            },
        );
        panic!("成功的 exec 不應返回：{error:?}");
    }
    for role in ["job", "no-job"] {
        let root = tempfile::tempdir().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "process::windows::coverage_v053::exec_exit_code_and_environment_are_observed_in_parent", "--nocapture"])
            .env_clear().env(ROLE, role).env("SW_COV_ROOT", root.path()).current_dir(root.path());
        for key in ["SYSTEMROOT", "TEMP", "TMP", "LLVM_PROFILE_FILE"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let output = command.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(37),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("exec.txt"))
                .unwrap()
                .trim(),
            "exec-child"
        );
    }
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("absent.exe").into_os_string();
    let error = NativeProcessCtl.exec_or_wait_opts(
        &[missing],
        &[],
        ExecOpts {
            no_window: true,
            kill_on_close: true,
        },
    );
    assert_eq!(error.kind, PalErrorKind::NotFound);
    assert_eq!(error.winerror, Some(2));
}

#[test]
fn failed_exec_classifies_missing_executable_without_replacing_test_process() {
    let root = tempfile::tempdir().unwrap();
    let error = NativeProcessCtl.exec_or_wait_opts(
        &[root.path().join("absent.exe").into_os_string()],
        &[],
        ExecOpts {
            no_window: true,
            kill_on_close: true,
        },
    );
    assert_eq!(error.kind, PalErrorKind::NotFound);
    assert_eq!(error.winerror, Some(2));
    assert!(!error.py_message.is_empty());
}

#[test]
fn terminate_and_close_reaps_only_self_created_suspended_process_handles() {
    use windows_sys::Win32::Foundation::{
        CompareObjectHandles, DuplicateHandle, DUPLICATE_SAME_ACCESS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    use std::os::windows::io::BorrowedHandle;
    struct Child {
        info: PROCESS_INFORMATION,
        monitors: Vec<HANDLE>,
        job: HANDLE,
        closed: bool,
    }
    impl Drop for Child {
        fn drop(&mut self) {
            // 受測函式可能只關閉原 handle；必須用自己的副本獨立確保行程退出。
            // 建立副本前若斷言失敗，原 handle 仍歸本守衛所有。
            let process = self.monitors.first().copied().unwrap_or(self.info.hProcess);
            unsafe {
                if WaitForSingleObject(process, 0) != WAIT_OBJECT_0 {
                    TerminateProcess(process, 1);
                    WaitForSingleObject(process, 120_000);
                }
            }
            if !self.closed {
                terminate_and_close(&self.info, self.job);
            }
            for handle in self.monitors.drain(..) {
                unsafe {
                    CloseHandle(handle);
                }
            }
        }
    }
    for (with_job, omit_termination) in [(false, false), (true, false), (false, true), (true, true)] {
        let command = PathBuf::from(std::env::var_os("SYSTEMROOT").unwrap())
            .join("System32")
            .join("cmd.exe");
        let mut application: Vec<u16> = command.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut line = quote_command_line(&[
            command.into_os_string(),
            "/d".into(),
            "/c".into(),
            "exit 37".into(),
        ]);
        line.push(0);
        let mut startup = STARTUPINFOW::default();
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut info = PROCESS_INFORMATION::default();
        // 安全性：子行程暫停啟動，從未執行 shell 命令；所有 handle 皆為測試自建。
        assert_ne!(
            unsafe {
                CreateProcessW(
                    application.as_mut_ptr(),
                    line.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    CREATE_SUSPENDED | CREATE_NO_WINDOW,
                    ptr::null(),
                    ptr::null(),
                    &startup,
                    &mut info,
                )
            },
            0
        );
        let mut child = Child {
            info,
            monitors: Vec::new(),
            job: ptr::null_mut(),
            closed: false,
        };
        if with_job {
            child.job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            assert!(!child.job.is_null());
        }
        let handles: Vec<_> = [info.hProcess, info.hThread]
            .into_iter()
            .chain(with_job.then_some(child.job))
            .collect();
        let current = unsafe { GetCurrentProcess() };
        for &handle in &handles {
            let mut duplicate = ptr::null_mut();
            assert_ne!(
                unsafe {
                    DuplicateHandle(
                        current,
                        handle,
                        current,
                        &mut duplicate,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                },
                0
            );
            child.monitors.push(duplicate);
        }
        if omit_termination {
            // 模擬受測函式漏掉 TerminateProcess；observer 獨立持有，能驗證守衛的收尾。
            let observer = unsafe { BorrowedHandle::borrow_raw(child.monitors[0]) }
                .try_clone_to_owned()
                .unwrap();
            unsafe {
                CloseHandle(info.hThread);
                CloseHandle(info.hProcess);
                if !child.job.is_null() {
                    CloseHandle(child.job);
                }
            }
            child.closed = true;
            drop(child);
            let status = unsafe { WaitForSingleObject(observer.as_raw_handle(), 0) };
            // 守衛若回歸，先直接收掉測試行程再斷言，避免失敗案例本身留下暫停行程。
            if status != WAIT_OBJECT_0 {
                unsafe {
                    TerminateProcess(observer.as_raw_handle(), 1);
                    WaitForSingleObject(observer.as_raw_handle(), 120_000);
                }
            }
            assert_eq!(status, WAIT_OBJECT_0);
            let mut code = 0;
            assert_ne!(unsafe { GetExitCodeProcess(observer.as_raw_handle(), &mut code) }, 0);
            assert_eq!(code, 1);
            continue;
        }
        terminate_and_close(&info, child.job);
        child.closed = true;
        assert_eq!(
            unsafe { WaitForSingleObject(child.monitors[0], 120_000) },
            WAIT_OBJECT_0
        );
        let mut code = 0;
        assert_ne!(
            unsafe { GetExitCodeProcess(child.monitors[0], &mut code) },
            0
        );
        assert_eq!(code, 1);
        // 關閉值可能被其他測試執行緒重用；比對原物件的副本，仍能抓到未關閉的原 handle。
        for (&handle, &monitor) in handles.iter().zip(&child.monitors) {
            assert_eq!(unsafe { CompareObjectHandles(handle, monitor) }, 0);
        }
    }
}
