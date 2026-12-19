//! Stage 3 T16-a1（T16A-6，T-13）：退役 release manifest 下的 `serialwrapd` launcher。
//!
//! - 退役且 implementation 為 rust → `resolve_launch` 回 `LaunchPlan::RustNative`，
//!   `dispatch_to_rust_daemon` 回 true，直接執行 Rust daemon 本體；
//! - 被竄改成「退役標記＋python」→ `LaunchError::PythonDaemonRetired`；經 bundle 執行時 stderr 一行
//!   `serialwrapd: INTERNAL_ERROR: python daemon retired by release manifest`、exit 2，不啟動 Python 子行程；
//! - 對照：未退役 python manifest 行為不變（`PythonChild`、子行程結束碼原樣傳回）。
//!
//! 平台分流只用 capability 值（`check_cfg_boundary` 禁止 sw-daemon tests 出現平台謂詞）。

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sw_daemon::launcher::{dispatch_to_rust_daemon, resolve_launch, LaunchError, LaunchPlan};
use sw_pal::fakes::{platform, FakeSysEnv, MemFs};
use sw_pal::traits::SysEnv;
use sw_pal::BackendKind;
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::release_manifest::ReleaseManifest;

const DAEMON_BIN: &str = env!("CARGO_BIN_EXE_serialwrapd");
const RETIRED_MESSAGE: &str =
    "serialwrapd: INTERNAL_ERROR: python daemon retired by release manifest";

/// 暫存目錄（Drop 時刪除）。
struct TempTree(PathBuf);

impl TempTree {
    fn new(tag: &str) -> TempTree {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("swd-retired-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建立暫存目錄");
        TempTree(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn is_posix() -> bool {
    sw_pal::native_client().caps.native_backend == BackendKind::Posix
}

fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 依參數組出 release manifest（形狀同 `contracts/release_manifest.schema.json`）。
///
/// `entry` 為 `Some` 時寫入 daemon `entry`；`with_delegate` 決定是否帶 `components.python_cli_delegate`。
fn manifest_text(
    stage: &str,
    retired: bool,
    implementation: &str,
    entry: Option<&[&str]>,
    with_delegate: bool,
) -> String {
    let hex = |c: char| c.to_string().repeat(64);
    let revision = "0".repeat(40);
    let retirement = if retired {
        r#""retirement":{"python_daemon":"removed"},"#
    } else {
        ""
    };
    let entry = entry
        .map(|items| {
            let items: Vec<String> = items.iter().map(|item| json_str(item)).collect();
            format!(r#","entry":[{}]"#, items.join(","))
        })
        .unwrap_or_default();
    let delegate = if with_delegate {
        format!(
            r#""python_cli_delegate":{{"entry":["py/bin/python3","-I","-B","-m","sw_core.cli"],"tree_sha256":"{}"}},"#,
            hex('8')
        )
    } else {
        String::new()
    };
    format!(
        r#"{{"schema_version":1,"bundle_version":"1.0.0","stage":"{stage}","created_at":"2026-12-19T00:00:00+00:00","target":"test","git_revision":"{revision}","contract_revision":"{contract}",{retirement}"components":{{"cli":{{"implementation":"rust","version":"1.0.0","git_revision":"{revision}","path":"bin/serialwrap","sha256":"{cli}"}},"daemon":{{"implementation":"{implementation}","version":"1.0.0","git_revision":"{revision}","launcher":{{"path":"bin/serialwrapd","sha256":"{launcher}"}}{entry}}},{delegate}"assets":{{"skill_sha256":"{c}","skill_windows_sha256":"{d}","profiles_sha256":"{e}"}},"supervisor":{{"default_mode":"systemd-user","definition_sha256":"{f}"}}}},"pairing":{{"rule":"exact","cli_version":"1.0.0","daemon_version":"1.0.0"}}}}"#,
        contract = "1".repeat(40),
        cli = hex('a'),
        launcher = hex('b'),
        c = hex('c'),
        d = hex('d'),
        e = hex('e'),
        f = hex('f'),
    )
}

fn retired_rust_text() -> String {
    manifest_text("3", true, "rust", None, false)
}

/// 結束碼 7 的子行程 entry（POSIX：`/bin/sh -c "exit 7"`；Windows：`cmd /c exit 7`）。
fn exit7_entry() -> Vec<String> {
    if is_posix() {
        vec!["/bin/sh".into(), "-c".into(), "exit 7".into()]
    } else {
        let comspec =
            std::env::var("ComSpec").unwrap_or_else(|_| "C:\\Windows\\System32\\cmd.exe".into());
        vec![comspec, "/c".into(), "exit 7".into()]
    }
}

fn daemon_binary() -> PathBuf {
    std::env::var_os("SW_TEST_SERIALWRAPD")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DAEMON_BIN))
}

/// 在 `<root>` 下建立 `bin/serialwrapd`（複製自本測試的 daemon binary）與 `release-manifest.json`。
fn stage_bundle(root: &Path, manifest: &str) -> PathBuf {
    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("建立 bin 目錄");
    let exe = bin_dir.join(format!("serialwrapd{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(daemon_binary(), &exe).expect("複製 serialwrapd 至暫存 bundle");
    std::fs::write(root.join("release-manifest.json"), manifest).expect("寫入 manifest");
    exe
}

fn retry_busy<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for attempt in 0..=200 {
        match operation() {
            Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy && attempt < 200 => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
    unreachable!("重試迴圈必定回傳結果")
}

fn run_staged(exe: &Path, args: &[&str]) -> std::process::Output {
    retry_busy(|| {
        Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
    })
    .expect("執行 serialwrapd")
}

/// 以 MemFs 放入 `<root>/release-manifest.json`，回傳 `dispatch_to_rust_daemon` 的判斷。
fn dispatch_with_manifest(tag: &str, manifest: &str) -> bool {
    let root = TempTree::new(tag);
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).expect("建立 bin 目錄");
    let exe = bin.join("serialwrapd");
    std::fs::write(&exe, b"").expect("建立假 exe");
    let canonical_exe = std::fs::canonicalize(&exe).expect("規範化假 exe");
    let env: Arc<dyn SysEnv> = FakeSysEnv::builder().current_exe(&canonical_exe).build();
    let bundle_root = canonical_exe
        .parent()
        .and_then(Path::parent)
        .expect("bundle 根目錄")
        .to_path_buf();
    let fs = MemFs::default();
    fs.files.lock().unwrap().insert(
        bundle_root.join("release-manifest.json"),
        Ok(manifest.as_bytes().to_vec()),
    );
    dispatch_to_rust_daemon(&platform().env(env).fs(Arc::new(fs)).build())
}

fn daemon_dict(raw: &mut PyDict) -> &mut PyDict {
    let Some(PyValue::Dict(components)) = raw.0.get_mut("components") else {
        panic!("manifest 缺 components 物件");
    };
    let Some(PyValue::Dict(daemon)) = components.0.get_mut("daemon") else {
        panic!("manifest 缺 components.daemon 物件");
    };
    daemon
}

#[test]
fn tampered_retired_manifest_refuses_python_child() {
    // plan：繞過 validate_retirement 直接建構「退役標記＋python」manifest → PythonDaemonRetired。
    let mut tampered = ReleaseManifest::parse(&retired_rust_text())
        .expect("Stage 3 退役 Rust manifest 必須可解析");
    let daemon = daemon_dict(&mut tampered.raw);
    daemon.insert("implementation", PyValue::Str("python".to_string()));
    daemon.insert(
        "entry",
        PyValue::List(exit7_entry().into_iter().map(PyValue::Str).collect()),
    );
    assert!(tampered.python_daemon_retired(), "竄改後仍帶退役標記");
    assert!(
        matches!(
            resolve_launch(&tampered),
            Err(LaunchError::PythonDaemonRetired)
        ),
        "退役標記＋python 必須回 LaunchError::PythonDaemonRetired"
    );

    // 經 bundle 執行：竄改過的 manifest（帶 entry 與 delegate，現行解析器可讀入）不得啟動 Python 子行程。
    let entry = exit7_entry();
    let entry_refs: Vec<&str> = entry.iter().map(String::as_str).collect();
    let tampered_text = manifest_text("3", true, "python", Some(&entry_refs), true);
    assert!(
        !dispatch_with_manifest("tampered-dispatch", &tampered_text),
        "被竄改的退役 manifest 不得交給 Rust daemon 本體"
    );
    let root = TempTree::new("tampered");
    let exe = stage_bundle(root.path(), &tampered_text);
    let out = run_staged(&exe, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_ne!(
        out.status.code(),
        Some(7),
        "不得啟動 manifest 的 Python 子行程；stderr={stderr:?}"
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "exit code 必須為 2；stderr={stderr:?}"
    );
    assert_eq!(
        stderr.lines().collect::<Vec<_>>(),
        vec![RETIRED_MESSAGE],
        "stderr 必須恰為一行 INTERNAL_ERROR 訊息"
    );
    assert!(
        out.stdout.is_empty(),
        "不得在 stdout 輸出：{:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn retired_rust_manifest_runs_native() {
    let manifest = ReleaseManifest::parse(&retired_rust_text())
        .expect("Stage 3 退役 Rust manifest 必須可解析");
    assert!(
        matches!(resolve_launch(&manifest), Ok(LaunchPlan::RustNative)),
        "退役 Rust manifest 必須解析為 LaunchPlan::RustNative"
    );
    assert!(
        dispatch_with_manifest("retired-dispatch", &retired_rust_text()),
        "退役 Rust manifest 必須直接交給 Rust daemon 本體"
    );

    // 經 bundle 執行：進入 daemon 本體（argparse usage），而非 launcher 的 manifest 錯誤。
    let root = TempTree::new("retired-native");
    let exe = stage_bundle(root.path(), &retired_rust_text());
    let out = run_staged(&exe, &["--bogus"]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(
        out.status.code(),
        Some(2),
        "exit code 必須為 2；stderr={stderr:?}"
    );
    let lines: Vec<&str> = stderr.lines().collect();
    assert!(
        lines
            .first()
            .is_some_and(|l| l.starts_with("usage: serialwrapd")),
        "退役 Rust manifest 須進入 daemon 本體（argparse usage）：{stderr:?}"
    );
    assert!(
        lines
            .last()
            .is_some_and(|l| l == &"serialwrapd: error: unrecognized arguments: --bogus"),
        "argparse 錯誤行：{stderr:?}"
    );
}

/// 對照列（T16A-6「未退役的 python manifest 行為不變」）：在現行程式碼上即應通過的部分為
/// dispatch 判斷與子行程結束碼傳回；`resolve_launch` 為 T16-a1 新增 API。
#[test]
fn unretired_python_manifest_still_launches_child() {
    let entry = exit7_entry();
    let entry_refs: Vec<&str> = entry.iter().map(String::as_str).collect();
    let text = manifest_text("1B", false, "python", Some(&entry_refs), true);

    let manifest = ReleaseManifest::parse(&text).expect("未退役 python manifest 必須可解析");
    assert!(!manifest.python_daemon_retired());
    match resolve_launch(&manifest) {
        Ok(LaunchPlan::PythonChild { argv }) => {
            assert_eq!(argv, entry, "PythonChild 的 argv 為 manifest entry")
        }
        Ok(LaunchPlan::RustNative) => panic!("未退役 python manifest 不得解析為 RustNative"),
        Err(LaunchError::PythonDaemonRetired) => {
            panic!("未退役 python manifest 不得回 PythonDaemonRetired")
        }
        Err(LaunchError::ManifestInvalid(reason)) => {
            panic!("未退役 python manifest 不得無效：{reason}")
        }
    }
    assert!(
        !dispatch_with_manifest("unretired-dispatch", &text),
        "未退役 python manifest 必須交給 launcher"
    );

    let root = TempTree::new("unretired-exit7");
    let exe = stage_bundle(root.path(), &text);
    let out = run_staged(&exe, &[]);
    assert_eq!(
        out.status.code(),
        Some(7),
        "launcher 必須以子行程結束碼 7 結束；stderr={:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}
