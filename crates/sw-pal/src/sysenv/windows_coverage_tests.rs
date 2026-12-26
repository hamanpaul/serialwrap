//! Windows 原生查詢只讀；環境與工作目錄變更一律在單一測試子行程內。
use super::*;

#[test]
fn decode_codepages_and_precise_failures() {
    for (page, bytes, expected) in [
        (65001, &b""[..], ""),
        (65001, "繁中".as_bytes(), "繁中"),
        (950, &b"\xa4\xa4\xa4\xe5"[..], "中文"),
        (1252, &b"\xe9"[..], "é"),
    ] {
        assert_eq!(decode_with_code_page(bytes, page).unwrap(), expected);
        if !bytes.is_empty() {
            assert!(can_decode(page, bytes));
        }
    }
    for (bytes, start, end, reason) in [
        (&b"a\xff"[..], 1, 2, "invalid start byte"),
        (&b"a\xe2x"[..], 1, 2, "invalid continuation byte"),
        (&b"a\xe2\x82"[..], 1, 3, "unexpected end of data"),
    ] {
        let failure = find_decode_error(65001, bytes);
        assert_eq!(
            (
                failure.start,
                failure.end,
                failure.reason,
                failure.encoding.as_str()
            ),
            (start, end, reason, "utf-8")
        );
        let error = decode_with_code_page(bytes, 65001).unwrap_err();
        assert_eq!(error.kind, PalErrorKind::Io);
        assert_eq!(error.py_message, decode_error(bytes, failure).py_message);
        assert!(error.py_message.contains(reason));
    }
    let failure = find_decode_error(950, b"\xa4\xa4\xa4x\xff");
    assert_eq!(
        (failure.start, failure.end, failure.reason),
        (4, 5, "incomplete multibyte sequence")
    );
    let failure = find_decode_error(950, b"\xa4\x00");
    assert_eq!(
        (failure.start, failure.end, failure.reason),
        (0, 1, "illegal multibyte sequence")
    );
    assert_eq!(
        decode_error(b"\xe2\x82", find_decode_error(65001, b"\xe2\x82")).py_message,
        "'utf-8' codec can't decode bytes in position 0-1: unexpected end of data"
    );
}

#[test]
fn dbcs_decode_advances_over_valid_pairs_before_reporting_failure() {
    for (page, valid, expected) in [
        (932, &b"\x93\xfa"[..], "日"),
        (936, &b"\xd6\xd0"[..], "中"),
        (949, &b"\xb0\xa1"[..], "가"),
    ] {
        assert_eq!(decode_with_code_page(valid, page).unwrap(), expected);
        let bytes = [valid, &[0x81]].concat();
        let failure = find_decode_error(page, &bytes);
        assert_eq!((failure.start, failure.end), (2, 3));
        assert_eq!(failure.reason, "incomplete multibyte sequence");
        assert_eq!(failure.encoding, format!("cp{page}"));
        let error = decode_with_code_page(&bytes, page).unwrap_err();
        assert_eq!(error.py_message, format!("'cp{page}' codec can't decode byte 0x81 in position 2: incomplete multibyte sequence"));
    }
    assert!(!can_decode(u32::MAX, b"x"));
    let error = decode_with_code_page(b"x", u32::MAX).unwrap_err();
    assert_eq!(error.kind, PalErrorKind::Io);
    assert_eq!(error.py_message, "'charmap' codec can't decode byte 0x78 in position 0: character maps to <undefined>");
}

#[test]
fn lexical_paths_keep_roots_parents_and_unpaired_wide_units() {
    for (input, expected) in [
        (r"C:\..\a\.\b\..", r"C:\a"),
        (r"..\a\..\b", r"..\b"),
        (r"a\..\..\b", r"..\b"),
        (r"\\server\share\..\a", r"\\server\share\a"),
    ] {
        assert_eq!(normalize_lexically(Path::new(input)), PathBuf::from(expected));
    }
    let tail = [0xd800, b'X' as u16];
    let mut input: Vec<u16> = r"\\?\uNc\server\share\".encode_utf16().collect();
    input.extend(tail);
    let mut expected: Vec<u16> = r"\\server\share\".encode_utf16().collect();
    expected.extend(tail);
    assert_eq!(
        strip_verbatim_prefix(PathBuf::from(OsString::from_wide(&input))).as_os_str().encode_wide().collect::<Vec<_>>(),
        expected
    );
    let plain = PathBuf::from(OsString::from_wide(&tail));
    assert_eq!(strip_verbatim_prefix(plain.clone()), plain);
}

#[test]
fn errno_names_match_checked_in_windows_golden() {
    let root = std::env::var_os("SW_TEST_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
    let text =
        std::fs::read_to_string(root.join("contracts/golden/errno_names.windows.tsv")).unwrap();
    let unhex = |value: &str| -> String {
        String::from_utf8(
            (0..value.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&value[i..i + 2], 16).unwrap())
                .collect(),
        )
        .unwrap()
    };
    for line in text.lines() {
        let columns: Vec<_> = line.split('\t').collect();
        assert_eq!(columns.len(), 4);
        let code: i32 = unhex(columns[2]).parse().unwrap();
        let expected = unhex(columns[3]);
        assert_eq!(
            NativeSysEnv.errno_name(code),
            Some(expected.as_str()),
            "{code}"
        );
    }
    for code in [-1, 0, 15, 99999] {
        assert_eq!(errno_name(code), None);
    }
}

#[test]
fn isolated_environment_and_command_queries() {
    const ROLE: &str = "SW_COV_SYSENV_CHILD";
    if std::env::var_os(ROLE).is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "sysenv::windows::coverage_v053::isolated_environment_and_command_queries",
                "--nocapture",
            ])
            .env_clear()
            .env(ROLE, "1")
            .env("SW_COV_ROOT", tmp.path())
            .current_dir(tmp.path());
        for key in ["SYSTEMROOT", "TEMP", "TMP", "LLVM_PROFILE_FILE"] {
            if let Some(value) = std::env::var_os(key) {
                child.env(key, value);
            }
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("Windows 環境與命令已驗證"));
        return;
    }
    let env = NativeSysEnv;
    let root = PathBuf::from(std::env::var_os("SW_COV_ROOT").unwrap());
    assert_eq!(env.current_user_home(), None);
    std::env::set_var("HOMEDRIVE", "Z:");
    std::env::set_var("HOMEPATH", r"\sandbox");
    assert_eq!(env.current_user_home().as_deref(), Some(r"Z:\sandbox"));
    std::env::set_var("USERPROFILE", &root);
    std::env::set_var("USERNAME", "CovUser");
    assert_eq!(env.user_home("covuser"), Some(root.display().to_string()));
    assert_eq!(env.user_home(""), env.current_user_home());
    assert_eq!(env.user_home("someone_else"), None);
    assert_eq!(env.local_appdata(), Some(root.join("AppData/Local")));
    std::env::set_var("LOCALAPPDATA", root.join("local"));
    assert_eq!(env.local_appdata(), Some(root.join("local")));
    std::env::set_var("ProgramData", &root);
    assert_eq!(
        env.system_config_dir(),
        root.join("serialwrap").display().to_string()
    );
    std::env::set_var("USERDOMAIN", "CovDomain");
    assert_eq!(fallback_user_identity(), r"CovDomain\CovUser");
    let vars = env.vars();
    assert!(vars
        .windows(2)
        .all(|p| p[0].0.to_ascii_lowercase() <= p[1].0.to_ascii_lowercase()));
    assert_eq!(env.var("USERNAME").as_deref(), Some("CovUser"));
    assert_eq!(env.path_flavor(), crate::PalPathFlavor::Windows);
    assert!(!env.has_systemd());
    assert!(!env.is_wsl());
    assert!(!env.user_in_group("unused"));
    assert_eq!(env.pid(), std::process::id());
    assert_eq!(env.current_exe().unwrap(), std::env::current_exe().unwrap());
    assert!(!token_user_identity().unwrap().is_empty());
    assert_eq!(env.user_identity(), token_user_identity().unwrap());
    assert!(!env.stdout_is_terminal());
    assert_eq!(env.terminal_columns(), None);
    let dir = root.join("bin");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("probe.EXE"), b"a").unwrap();
    std::fs::write(dir.join("probe.CMD"), b"b").unwrap();
    assert_eq!(env.which("probe"), None);
    std::env::set_var("PATH", std::env::join_paths([&dir, &dir]).unwrap());
    std::env::set_var("PATHEXT", ".EXE;.CMD");
    assert_eq!(env.which("probe"), Some(dir.join("probe.EXE")));
    assert_eq!(
        env.which_all("probe"),
        vec![dir.join("probe.EXE"), dir.join("probe.CMD")]
    );
    assert_eq!(
        env.which(dir.join("probe.CMD").to_str().unwrap()),
        Some(dir.join("probe.CMD"))
    );
    std::fs::write("local.EXE", b"local").unwrap();
    assert_eq!(env.which("local"), Some(PathBuf::from("local.EXE")));
    assert_eq!(env.which("absent"), None);
    assert_eq!(
        windows_candidates("file.ext"),
        vec![PathBuf::from("file.ext")]
    );
    assert!(!name_has_extension(r"dir.name\file"));
    assert!(name_has_extension("file.exe"));
    std::env::remove_var("PATHEXT");
    assert_eq!(
        windows_candidates("x"),
        ["x.COM", "x.EXE", "x.BAT", "x.CMD"].map(PathBuf::from)
    );
    assert_eq!(
        env.realpath(&dir.join("probe.EXE")).unwrap(),
        dir.join("probe.EXE")
    );
    assert_eq!(
        env.realpath(Path::new("missing/../future")).unwrap(),
        root.join("future")
    );
    // 路徑不可含斜線：cmd.exe 會掃整條命令列找開關，把「/cmd.exe」當成 /c。
    let cmd = PathBuf::from(std::env::var_os("SYSTEMROOT").unwrap()).join("System32").join("cmd.exe");
    let argv = vec![
        cmd.display().to_string(),
        "/d".into(),
        "/c".into(),
        "echo OUT& echo ERR 1>&2& exit /b 7".into(),
    ];
    let out = env.run(&argv, Some(Duration::from_secs(30))).unwrap();
    assert_eq!(out.rc, 7);
    assert!(out.stdout.contains("OUT\n"));
    assert!(out.stderr.contains("ERR"));
    let merged = env
        .run_merged(&argv, Some(Duration::from_secs(30)))
        .unwrap();
    assert_eq!(merged.rc, 7);
    assert!(merged.stdout.contains("OUT"));
    assert!(merged.stdout.contains("ERR"));
    assert_eq!(merged.stderr, "");
    let mut child_env: Vec<(OsString, OsString)> =
        vec![("SYSTEMROOT".into(), std::env::var_os("SYSTEMROOT").unwrap())];
    if let Some(value) = std::env::var_os("LLVM_PROFILE_FILE") {
        child_env.push(("LLVM_PROFILE_FILE".into(), value));
    }
    let raw = env
        .run_raw(&argv, Some(&child_env), Some(Duration::from_secs(30)))
        .unwrap();
    assert_eq!(raw.rc, 7);
    assert!(raw.stdout.windows(3).any(|w| w == b"OUT"));
    assert!(raw.stderr.windows(3).any(|w| w == b"ERR"));
    assert_eq!(
        env.run(&[], None).unwrap_err().kind,
        PalErrorKind::InvalidInput
    );
    assert_eq!(
        env.run_merged(&[], None).unwrap_err().kind,
        PalErrorKind::InvalidInput
    );
    assert_eq!(
        env.run(&[root.join("no.exe").display().to_string()], None)
            .unwrap_err()
            .kind,
        PalErrorKind::NotFound
    );
    assert_eq!(
        env.run_merged(&[root.join("no.exe").display().to_string()], None)
            .unwrap_err()
            .kind,
        PalErrorKind::NotFound
    );
    let scope = env.interrupt_scope().unwrap();
    assert!(!scope.interrupted());
    // 安全性：直接呼叫純 callback，只改此隔離子行程的原子旗標；不發送主機 console 事件。
    assert_eq!(unsafe { record_ctrl_c(1) }, 0);
    assert!(!scope.interrupted());
    assert_eq!(unsafe { record_ctrl_c(CTRL_C_EVENT) }, 1);
    assert!(scope.interrupted());
    drop(scope);
    let scope = env.interrupt_scope().unwrap();
    assert!(!scope.interrupted());
    drop(scope);
    std::env::remove_var("USERDOMAIN");
    assert_eq!(fallback_user_identity(), r"\CovUser");
    std::env::remove_var("LOCALAPPDATA");
    std::env::remove_var("USERPROFILE");
    assert_eq!(env.local_appdata(), None);
    std::env::remove_var("PATH");
    assert!(env.which_all("probe").is_empty());
    std::env::set_var("PATH", "");
    assert_eq!(env.which("probe"), None);
    println!("Windows 環境與命令已驗證");
}
