//! `serialwrapd` launcher（arch §6.1、§10.1）。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use sw_pal::process::ExecOpts;
use sw_pal::traits::PalErrorKind;
use sw_pal::FsRead;
use sw_proto::pyjson::PyValue;
use sw_proto::release_manifest::{ManifestError, ReleaseManifest, RETIRED_PYTHON_DAEMON};

/// launcher 失敗原因；失敗時 stderr 一行 `serialwrapd: <原因>`、exit 2。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LauncherError {
    ManifestNotFound(String),
    /// 開發 build（P5 Task 0 雙審修正）：`current-release.json` 不存在，且版本 manifest 讀取為 `NotFound`。
    /// 只有此變體由 `manifest_absent` 視為開發 build；其餘 `ManifestNotFound` 一律 fail-closed（exit 2）。
    DevBuildNoManifest,
    ManifestInvalid(String),
    ProcessStart { program: String, reason: String },
    UnsupportedImplementation(String),
    /// Stage 3（plan Task 16）：manifest 帶 Python daemon 退役標記卻宣告 python daemon（被竄改）；
    /// 不啟動 Python 子行程，沿用既有 INTERNAL_ERROR（不新增錯誤碼）。
    PythonDaemonRetired,
}

impl LauncherError {
    fn message(&self) -> String {
        match self {
            Self::ManifestNotFound(path) => format!("release manifest 不存在：{path}"),
            Self::DevBuildNoManifest => "release manifest 不存在（開發 build）".to_string(),
            Self::ManifestInvalid(reason) => format!("release manifest 無效：{reason}"),
            Self::ProcessStart { program, reason } => {
                format!("無法啟動 daemon 程序 {program}：{reason}")
            }
            Self::UnsupportedImplementation(value) => {
                format!("不支援 daemon implementation：{value}")
            }
            Self::PythonDaemonRetired => format!("INTERNAL_ERROR: {RETIRED_PYTHON_DAEMON}"),
        }
    }
}

/// `resolve_launch` 的結果（plan Task 16 Interfaces）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchPlan {
    /// `components.daemon.implementation == "rust"`：直接執行 Rust daemon 本體。
    RustNative,
    /// 未退役的 python daemon：以 manifest `components.daemon.entry`（原樣字串）啟動子行程。
    PythonChild { argv: Vec<String> },
}

/// `resolve_launch` 的失敗原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    /// 退役標記加 python daemon（被竄改的 manifest）。
    PythonDaemonRetired,
    ManifestInvalid(String),
}

/// 依已解析的 manifest 決定啟動方式（T16A-6）。
///
/// `python_daemon_retired()` 為真而 implementation 為 `"python"` → `PythonDaemonRetired`（不論是否繞過
/// `validate_retirement` 建構）；`"rust"` → `RustNative`；未退役 `"python"` → `PythonChild`；其他值與
/// 結構錯誤 → `ManifestInvalid`。不讀檔、不改寫路徑；子行程 argv 的組裝仍由 `launcher_argv` 負責。
pub fn resolve_launch(manifest: &ReleaseManifest) -> Result<LaunchPlan, LaunchError> {
    let daemon = manifest
        .raw
        .get("components")
        .and_then(as_dict)
        .and_then(|components| components.get("daemon"))
        .and_then(as_dict)
        .ok_or_else(|| LaunchError::ManifestInvalid("缺少 components.daemon 物件".to_string()))?;
    let implementation = daemon
        .get("implementation")
        .and_then(PyValue::as_str)
        .ok_or_else(|| {
            LaunchError::ManifestInvalid(
                "components.daemon.implementation 缺少或非字串".to_string(),
            )
        })?;
    if manifest.python_daemon_retired() && implementation == "python" {
        return Err(LaunchError::PythonDaemonRetired);
    }
    match implementation {
        "rust" => Ok(LaunchPlan::RustNative),
        "python" => {
            let entry = daemon
                .get("entry")
                .and_then(PyValue::as_array)
                .ok_or_else(|| {
                    LaunchError::ManifestInvalid("components.daemon.entry 缺少或非陣列".to_string())
                })?;
            if entry.is_empty() {
                return Err(LaunchError::ManifestInvalid(
                    "components.daemon.entry 不得為空".to_string(),
                ));
            }
            let mut argv = Vec::with_capacity(entry.len());
            for value in entry {
                let Some(value) = value.as_str() else {
                    return Err(LaunchError::ManifestInvalid(
                        "components.daemon.entry 含非字串項目".to_string(),
                    ));
                };
                argv.push(value.to_string());
            }
            Ok(LaunchPlan::PythonChild { argv })
        }
        other => Err(LaunchError::ManifestInvalid(format!(
            "不支援 daemon implementation：{other}"
        ))),
    }
}

/// 由 manifest 的 `components.daemon.entry` 組出實際 argv。
///
/// manifest 內以 `/` 分隔的相對路徑以 manifest 目錄為基準；參數與 `argv_tail` 原樣保留。
pub fn launcher_argv(
    manifest_dir: &Path,
    manifest: &ReleaseManifest,
    argv_tail: &[OsString],
) -> Result<Vec<OsString>, LauncherError> {
    let components = manifest
        .raw
        .get("components")
        .and_then(as_dict)
        .ok_or_else(|| LauncherError::ManifestInvalid("缺少 components 物件".to_string()))?;
    let daemon = components
        .get("daemon")
        .and_then(as_dict)
        .ok_or_else(|| LauncherError::ManifestInvalid("缺少 components.daemon 物件".to_string()))?;
    let implementation = daemon
        .get("implementation")
        .and_then(PyValue::as_str)
        .ok_or_else(|| {
            LauncherError::ManifestInvalid(
                "components.daemon.implementation 缺少或非字串".to_string(),
            )
        })?;
    if implementation != "python" {
        return Err(LauncherError::UnsupportedImplementation(
            implementation.to_string(),
        ));
    }

    let entry = daemon
        .get("entry")
        .and_then(PyValue::as_array)
        .ok_or_else(|| {
            LauncherError::ManifestInvalid("components.daemon.entry 缺少或非陣列".to_string())
        })?;
    if entry.is_empty() {
        return Err(LauncherError::ManifestInvalid(
            "components.daemon.entry 不得為空".to_string(),
        ));
    }

    let mut argv = Vec::with_capacity(entry.len() + argv_tail.len());
    for value in entry {
        let Some(value) = value.as_str() else {
            return Err(LauncherError::ManifestInvalid(
                "components.daemon.entry 含非字串項目".to_string(),
            ));
        };
        if argv.is_empty()
            && !Path::new(value).is_absolute()
            && !value.contains('/')
            && !is_windows_absolute(value)
        {
            return Err(LauncherError::ManifestInvalid(
                "components.daemon.entry[0] 必須是絕對路徑或 bundle 相對路徑".to_string(),
            ));
        }
        if is_relative_entry(value) {
            argv.push(manifest_dir.join(value).into_os_string());
        } else {
            argv.push(OsString::from(value));
        }
    }
    argv.extend(argv_tail.iter().cloned());
    Ok(argv)
}

fn as_dict(value: &PyValue) -> Option<&sw_proto::pyjson::PyDict> {
    match value {
        PyValue::Dict(value) => Some(value),
        _ => None,
    }
}

fn is_relative_entry(value: &str) -> bool {
    if value.starts_with('-')
        || Path::new(value).is_absolute()
        || !value.contains('/')
        || value.chars().any(char::is_whitespace)
        || value.contains(['\'', '"', ';'])
    {
        return false;
    }
    let bytes = value.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    !drive_absolute
}

fn is_windows_absolute(value: &str) -> bool {
    let bytes = value.as_bytes();
    value.starts_with("\\\\")
        || bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\')
}

fn manifest_error_detail(error: ManifestError) -> String {
    match error {
        ManifestError::InvalidJson(detail) | ManifestError::Schema(detail) => detail,
        ManifestError::RetirementInconsistent(reason) => reason.to_string(),
    }
}

fn current_release_manifest_path(
    fs: &dyn FsRead,
    exe_dir: &Path,
) -> Result<Option<PathBuf>, LauncherError> {
    let pointer = exe_dir.join("current-release.json");
    if !fs.exists(&pointer) {
        return Ok(None);
    }
    let bytes = fs.read(&pointer).map_err(|error| {
        LauncherError::ManifestInvalid(format!(
            "current-release.json 無法讀取：{}",
            error.py_message
        ))
    })?;
    let text = std::str::from_utf8(&bytes).map_err(|error| {
        LauncherError::ManifestInvalid(format!("current-release.json 不是 UTF-8：{error}"))
    })?;
    let current = sw_proto::release_manifest::parse_current_release(text)
        .map_err(|error| LauncherError::ManifestInvalid(manifest_error_detail(error)))?;
    let segments: Vec<&str> = current.dir.split('/').collect();
    if current.dir.is_empty()
        || current.dir.contains('\\')
        || current.dir.contains(':')
        || current.dir.starts_with('/')
        || segments
            .iter()
            .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return Err(LauncherError::ManifestInvalid(
            "current-release.json 的 dir 必須是安全的 bundle 相對路徑".to_string(),
        ));
    }
    let bundle_root = exe_dir.parent().ok_or_else(|| {
        LauncherError::ManifestNotFound(format!("{} 上層目錄不足", exe_dir.display()))
    })?;
    let mut version_dir = bundle_root.to_path_buf();
    for segment in segments {
        version_dir.push(segment);
    }
    Ok(Some(version_dir.join("release-manifest.json")))
}

/// 定位 manifest（`current_exe` 上兩層）→ `launcher_argv` → 以 PAL 程序原語承接。
/// `argv` 為完整 argv（`argv[0]` 為本程式）。回傳程序結束碼。
pub fn run(argv: Vec<OsString>, platform: &sw_pal::Platform) -> i32 {
    match launch(argv, platform) {
        Ok(code) => code,
        Err(error) => {
            let message = error.message().replace('\r', " ").replace('\n', " ");
            eprintln!("serialwrapd: {message}");
            2
        }
    }
}

/// 定位並解析目前版本的 release manifest（`launch` 與 `manifest_selects_python` 共用）。
/// 回傳 `(manifest 所在目錄, 解析後的 manifest)`；行為與 P4 launcher 原路徑逐字相同。
fn load_manifest(platform: &sw_pal::Platform) -> Result<(PathBuf, ReleaseManifest), LauncherError> {
    let current_exe = platform
        .env
        .current_exe()
        .map_err(|error| LauncherError::ManifestInvalid(error.py_message))?;
    let exe_dir = current_exe.parent().ok_or_else(|| {
        LauncherError::ManifestNotFound(format!("{} 上層目錄不足", current_exe.display()))
    })?;
    // 開發 build 判定（P5 Task 0 雙審修正）：只有「指標不存在」且「版本 manifest 讀取為 NotFound」同時成立才是開發 build。
    let (manifest_path, pointer_absent) =
        match current_release_manifest_path(platform.fs.as_ref(), exe_dir)? {
            Some(path) => (path, false),
            None => {
                let real_exe = platform.env.realpath(&current_exe).map_err(|error| {
                    LauncherError::ManifestNotFound(error.py_message)
                })?;
                let version_dir = real_exe.parent().and_then(Path::parent).ok_or_else(|| {
                    LauncherError::ManifestNotFound(format!("{} 上層目錄不足", real_exe.display()))
                })?;
                (version_dir.join("release-manifest.json"), true)
            }
        };
    let manifest_dir = manifest_path
        .parent()
        .ok_or_else(|| LauncherError::ManifestNotFound(manifest_path.display().to_string()))?
        .to_path_buf();
    let manifest_bytes = platform.fs.read(&manifest_path).map_err(|error| {
        if pointer_absent && error.kind == PalErrorKind::NotFound {
            LauncherError::DevBuildNoManifest
        } else {
            LauncherError::ManifestNotFound(manifest_path.to_string_lossy().into_owned())
        }
    })?;
    let manifest_text = std::str::from_utf8(&manifest_bytes)
        .map_err(|error| LauncherError::ManifestInvalid(format!("manifest 不是 UTF-8：{error}")))?;
    let manifest =
        sw_proto::release_manifest::parse_manifest(manifest_text).map_err(|error| match error {
            // 退役標記加 python daemon（被竄改）：不得降級為一般 manifest 錯誤以外的路徑，也不啟動子行程。
            ManifestError::RetirementInconsistent(reason) if reason == RETIRED_PYTHON_DAEMON => {
                LauncherError::PythonDaemonRetired
            }
            error => LauncherError::ManifestInvalid(manifest_error_detail(error)),
        })?;
    Ok((manifest_dir, manifest))
}

/// 開發 build 判斷：回傳 `true` 只表示 `DevBuildNoManifest`（指標 `current-release.json` 不存在且版本 manifest
/// 讀取為 NotFound）。指標存在但目標缺失、manifest 不可讀（EACCES／EIO 等）、realpath 或目錄解析失敗、
/// manifest 解析失敗，一律回 `false`（fail-closed）。
pub fn manifest_absent(platform: &sw_pal::Platform) -> bool {
    matches!(load_manifest(platform), Err(LauncherError::DevBuildNoManifest))
}

/// `serialwrapd` 入口的分派判斷（P5-T19，計畫 Task 19 main.rs 規格；審查 F82）：開發 build（無 manifest）或
/// `components.daemon.implementation == "rust"` → `true`，交 Rust daemon 本體 `daemon_main::run`；
/// `"python"`、其他值、manifest 不可讀或解析失敗 → `false`，交 launcher（python exec，或既有 exit 2 錯誤）。
pub fn dispatch_to_rust_daemon(platform: &sw_pal::Platform) -> bool {
    match load_manifest(platform) {
        Err(LauncherError::DevBuildNoManifest) => true,
        Ok((_, manifest)) => {
            manifest
                .raw
                .get("components")
                .and_then(as_dict)
                .and_then(|c| c.get("daemon"))
                .and_then(as_dict)
                .and_then(|d| d.get("implementation"))
                .and_then(PyValue::as_str)
                == Some("rust")
        }
        Err(_) => false,
    }
}

fn launch(argv: Vec<OsString>, platform: &sw_pal::Platform) -> Result<i32, LauncherError> {
    let (manifest_dir, manifest) = load_manifest(platform)?;
    // 縱深防禦：退役標記加 python daemon 一律拒絕（解析時已由 validate_retirement 擋下）。
    // 其餘情況（含未退役 python）照舊交 launcher_argv，錯誤訊息不變。
    if let Err(LaunchError::PythonDaemonRetired) = resolve_launch(&manifest) {
        return Err(LauncherError::PythonDaemonRetired);
    }
    let tail = argv.get(1..).unwrap_or_default();
    let child_argv = launcher_argv(&manifest_dir, &manifest, tail)?;
    let error = platform.process.exec_or_wait_opts(
        &child_argv,
        &[],
        ExecOpts {
            no_window: true,
            kill_on_close: true,
        },
    );
    let program = child_argv
        .first()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "<missing argv0>".to_string());
    Err(LauncherError::ProcessStart {
        program,
        reason: error.py_message,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        as_dict, current_release_manifest_path, is_relative_entry, is_windows_absolute,
        launcher_argv, load_manifest, manifest_absent, manifest_error_detail, resolve_launch,
        LaunchError, LaunchPlan, LauncherError,
    };
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use sw_pal::fakes::{platform, real_fs, FakeEnv, FaultFs, MemFs};
    use sw_pal::traits::{
        CmdOutput, CmdOutputRaw, InterruptScope, PalError, PalErrorKind, PalResult, SysEnv,
    };
    use sw_proto::pydict;
    use sw_proto::pyjson::{PyDict, PyValue};
    use sw_proto::release_manifest::{ManifestError, ReleaseManifest, Retirement, RETIRED_PYTHON_DAEMON};
    use std::time::Duration;

    struct ScriptedExeEnv {
        inner: FakeEnv,
        exe: PalResult<PathBuf>,
        realpath_err: Option<PalError>,
    }

    impl SysEnv for ScriptedExeEnv {
        fn var(&self, k: &str) -> Option<String> { self.inner.var(k) }
        fn vars(&self) -> Vec<(String, String)> { self.inner.vars() }
        fn system_config_dir(&self) -> String { self.inner.system_config_dir() }
        fn current_user_home(&self) -> Option<String> { self.inner.current_user_home() }
        fn user_home(&self, u: &str) -> Option<String> { self.inner.user_home(u) }
        fn current_exe(&self) -> PalResult<PathBuf> { self.exe.clone() }
        fn realpath(&self, p: &Path) -> PalResult<PathBuf> {
            if let Some(err) = &self.realpath_err {
                return Err(err.clone());
            }
            Ok(p.to_path_buf())
        }
        fn terminal_columns(&self) -> Option<u16> { self.inner.terminal_columns() }
        fn stdout_is_terminal(&self) -> bool { self.inner.stdout_is_terminal() }
        fn errno_name(&self, c: i32) -> Option<&'static str> { self.inner.errno_name(c) }
        fn pid(&self) -> u32 { self.inner.pid() }
        fn run(&self, a: &[String], t: Option<Duration>) -> PalResult<CmdOutput> { self.inner.run(a, t) }
        fn run_merged(&self, a: &[String], t: Option<Duration>) -> PalResult<CmdOutput> { self.inner.run_merged(a, t) }
        fn interrupt_scope(&self) -> PalResult<Box<dyn InterruptScope>> { self.inner.interrupt_scope() }
        fn run_raw(&self, a: &[String], e: Option<&[(OsString, OsString)]>, t: Option<Duration>) -> PalResult<CmdOutputRaw> {
            self.inner.run_raw(a, e, t)
        }
        fn which(&self, n: &str) -> Option<PathBuf> { self.inner.which(n) }
        fn which_all(&self, n: &str) -> Vec<PathBuf> { self.inner.which_all(n) }
        fn has_systemd(&self) -> bool { self.inner.has_systemd() }
        fn is_wsl(&self) -> bool { self.inner.is_wsl() }
        fn user_in_group(&self, g: &str) -> bool { self.inner.user_in_group(g) }
        fn user_identity(&self) -> String { self.inner.user_identity() }
        fn local_appdata(&self) -> Option<PathBuf> { self.inner.local_appdata() }
    }

    fn fake_manifest(raw: PyDict, retired: bool) -> ReleaseManifest {
        ReleaseManifest {
            schema_version: 1,
            bundle_version: "0.5.3".to_string(),
            stage: if retired { "3" } else { "2" }.to_string(),
            target: "linux-x86_64".to_string(),
            git_revision: "abcdef123456".to_string(),
            python_cli_delegate_entry: None,
            state_schema: None,
            code_fingerprint: None,
            task_xml_template_sha256: None,
            retirement: retired.then(|| Retirement {
                python_daemon: "removed".to_string(),
            }),
            raw,
        }
    }

    #[test]
    fn current_release_resolves_manifest_from_memfs() {
        let fs = MemFs::default();
        let exe_dir = Path::new("/install/bin");
        fs.files.lock().unwrap().insert(
            exe_dir.join("current-release.json"),
            Ok(br#"{"bundle_version":"0.4.0","dir":"versions/0.4.0"}"#.to_vec()),
        );
        assert_eq!(
            current_release_manifest_path(&fs, exe_dir).unwrap(),
            Some(PathBuf::from("/install/versions/0.4.0/release-manifest.json"))
        );
    }

    #[test]
    fn current_release_rejects_parent_traversal() {
        let fs = MemFs::default();
        let exe_dir = Path::new("/install/bin");
        fs.files.lock().unwrap().insert(
            exe_dir.join("current-release.json"),
            Ok(br#"{"bundle_version":"0.4.0","dir":"../../outside"}"#.to_vec()),
        );
        assert!(current_release_manifest_path(&fs, exe_dir).is_err());
    }

    #[test]
    fn current_release_reports_read_utf8_and_root_parent_errors() {
        let fs = MemFs::default();
        let exe_dir = Path::new("/install/bin");

        fs.files.lock().unwrap().insert(
            exe_dir.join("current-release.json"),
            Err(PalError::plain(PalErrorKind::PermissionDenied, "permission denied")),
        );
        let err = current_release_manifest_path(&fs, exe_dir).unwrap_err();
        assert!(matches!(err, LauncherError::ManifestInvalid(ref m) if m.contains("無法讀取")));

        fs.files
            .lock()
            .unwrap()
            .insert(exe_dir.join("current-release.json"), Ok(vec![0xff, 0xfe]));
        let err = current_release_manifest_path(&fs, exe_dir).unwrap_err();
        assert!(matches!(err, LauncherError::ManifestInvalid(ref m) if m.contains("不是 UTF-8")));

        let root = Path::new("/");
        fs.files.lock().unwrap().insert(
            root.join("current-release.json"),
            Ok(br#"{"bundle_version":"0.4.0","dir":"versions/0.4.0"}"#.to_vec()),
        );
        let err = current_release_manifest_path(&fs, root).unwrap_err();
        assert!(matches!(err, LauncherError::ManifestNotFound(ref m) if m.contains("上層目錄不足")));
    }

    #[test]
    fn launcher_error_messages_and_manifest_error_details_match_contract() {
        assert_eq!(
            LauncherError::ManifestNotFound("/opt/m.json".into()).message(),
            "release manifest 不存在：/opt/m.json"
        );
        assert_eq!(
            LauncherError::DevBuildNoManifest.message(),
            "release manifest 不存在（開發 build）"
        );
        assert_eq!(
            LauncherError::ManifestInvalid("壞掉".into()).message(),
            "release manifest 無效：壞掉"
        );
        assert_eq!(
            LauncherError::ProcessStart {
                program: "/opt/py".into(),
                reason: "ENOENT".into(),
            }
            .message(),
            "無法啟動 daemon 程序 /opt/py：ENOENT"
        );
        assert_eq!(
            LauncherError::UnsupportedImplementation("go".into()).message(),
            "不支援 daemon implementation：go"
        );
        assert_eq!(
            LauncherError::PythonDaemonRetired.message(),
            format!("INTERNAL_ERROR: {RETIRED_PYTHON_DAEMON}")
        );
        assert_eq!(
            manifest_error_detail(ManifestError::InvalidJson("bad json".into())),
            "bad json"
        );
        assert_eq!(
            manifest_error_detail(ManifestError::Schema("bad schema".into())),
            "bad schema"
        );
        assert_eq!(
            manifest_error_detail(ManifestError::RetirementInconsistent(RETIRED_PYTHON_DAEMON)),
            RETIRED_PYTHON_DAEMON
        );
        assert!(as_dict(&PyValue::Null).is_none());
    }

    #[test]
    fn resolve_launch_validates_schema_retirement_and_entries() {
        let m_no_daemon = fake_manifest(pydict! {}, false);
        assert!(matches!(
            resolve_launch(&m_no_daemon),
            Err(LaunchError::ManifestInvalid(msg)) if msg.contains("components.daemon")
        ));

        let m_no_impl = fake_manifest(
            pydict! { "components" => pydict! { "daemon" => pydict! {} } },
            false,
        );
        assert!(matches!(
            resolve_launch(&m_no_impl),
            Err(LaunchError::ManifestInvalid(msg)) if msg.contains("implementation")
        ));

        let m_retired_py = fake_manifest(
            pydict! { "components" => pydict! { "daemon" => pydict! { "implementation" => "python" } } },
            true,
        );
        assert_eq!(
            resolve_launch(&m_retired_py),
            Err(LaunchError::PythonDaemonRetired)
        );

        let m_rust = fake_manifest(
            pydict! { "components" => pydict! { "daemon" => pydict! { "implementation" => "rust" } } },
            true,
        );
        assert_eq!(resolve_launch(&m_rust), Ok(LaunchPlan::RustNative));

        let m_no_entry = fake_manifest(
            pydict! { "components" => pydict! { "daemon" => pydict! { "implementation" => "python" } } },
            false,
        );
        assert!(matches!(
            resolve_launch(&m_no_entry),
            Err(LaunchError::ManifestInvalid(msg)) if msg.contains("entry")
        ));

        let m_empty_entry = fake_manifest(
            pydict! { "components" => pydict! { "daemon" => pydict! { "implementation" => "python", "entry" => PyValue::List(vec![]) } } },
            false,
        );
        assert!(matches!(
            resolve_launch(&m_empty_entry),
            Err(LaunchError::ManifestInvalid(msg)) if msg.contains("不得為空")
        ));

        let m_bad_elem = fake_manifest(
            pydict! { "components" => pydict! { "daemon" => pydict! { "implementation" => "python", "entry" => PyValue::List(vec![PyValue::Bool(true)]) } } },
            false,
        );
        assert!(matches!(
            resolve_launch(&m_bad_elem),
            Err(LaunchError::ManifestInvalid(msg)) if msg.contains("非字串")
        ));

        let m_other = fake_manifest(
            pydict! { "components" => pydict! { "daemon" => pydict! { "implementation" => "ruby" } } },
            false,
        );
        assert!(matches!(
            resolve_launch(&m_other),
            Err(LaunchError::ManifestInvalid(msg)) if msg.contains("ruby")
        ));

        let m_py = fake_manifest(
            pydict! { "components" => pydict! { "daemon" => pydict! {
                "implementation" => "python",
                "entry" => PyValue::List(vec![PyValue::from("rt/python"), PyValue::from("-u")])
            } } },
            false,
        );
        assert_eq!(
            resolve_launch(&m_py),
            Ok(LaunchPlan::PythonChild {
                argv: vec!["rt/python".into(), "-u".into()]
            })
        );
    }

    #[test]
    fn launcher_argv_rejects_malformed_manifests_and_classifies_paths() {
        let dir = Path::new("/install/versions/0.5.3");
        let tail = [OsString::from("--socket"), OsString::from("/tmp/s.sock")];

        let err = launcher_argv(dir, &fake_manifest(pydict! {}, false), &tail).unwrap_err();
        assert!(matches!(err, LauncherError::ManifestInvalid(m) if m.contains("components 物件")));

        let err = launcher_argv(
            dir,
            &fake_manifest(pydict! { "components" => pydict! {} }, false),
            &tail,
        )
        .unwrap_err();
        assert!(matches!(err, LauncherError::ManifestInvalid(m) if m.contains("components.daemon")));

        let err = launcher_argv(
            dir,
            &fake_manifest(
                pydict! { "components" => pydict! { "daemon" => pydict! {} } },
                false,
            ),
            &tail,
        )
        .unwrap_err();
        assert!(matches!(err, LauncherError::ManifestInvalid(m) if m.contains("implementation")));

        let err = launcher_argv(
            dir,
            &fake_manifest(
                pydict! { "components" => pydict! { "daemon" => pydict! { "implementation" => "python" } } },
                false,
            ),
            &tail,
        )
        .unwrap_err();
        assert!(matches!(err, LauncherError::ManifestInvalid(m) if m.contains("entry 缺少")));

        let err = launcher_argv(
            dir,
            &fake_manifest(
                pydict! { "components" => pydict! { "daemon" => pydict! { "implementation" => "python", "entry" => PyValue::List(vec![]) } } },
                false,
            ),
            &tail,
        )
        .unwrap_err();
        assert!(matches!(err, LauncherError::ManifestInvalid(m) if m.contains("不得為空")));

        let err = launcher_argv(
            dir,
            &fake_manifest(
                pydict! { "components" => pydict! { "daemon" => pydict! { "implementation" => "python", "entry" => PyValue::List(vec![PyValue::Null]) } } },
                false,
            ),
            &tail,
        )
        .unwrap_err();
        assert!(matches!(err, LauncherError::ManifestInvalid(m) if m.contains("非字串")));

        assert!(is_windows_absolute(r"C:\py\python.exe"));
        assert!(is_windows_absolute("D:/py/python.exe"));
        assert!(is_windows_absolute(r"\\server\share\python.exe"));
        assert!(!is_windows_absolute("rt/python"));
        assert!(!is_relative_entry("C:/py/python.exe"));
        assert!(!is_relative_entry("-m"));
        assert!(!is_relative_entry("a/b c"));
        assert!(is_relative_entry("rt/bin/python"));

        let win_manifest = fake_manifest(
            pydict! { "components" => pydict! { "daemon" => pydict! {
                "implementation" => "python",
                "entry" => PyValue::List(vec![
                    PyValue::from("C:/py/python.exe"),
                    PyValue::from("rt/daemon.py"),
                    PyValue::from("-u"),
                ])
            } } },
            false,
        );
        let argv = launcher_argv(dir, &win_manifest, &tail).unwrap();
        assert_eq!(
            argv,
            vec![
                OsString::from("C:/py/python.exe"),
                dir.join("rt/daemon.py").into_os_string(),
                OsString::from("-u"),
                OsString::from("--socket"),
                OsString::from("/tmp/s.sock"),
            ]
        );
    }

    #[test]
    fn load_manifest_fails_closed_on_exe_parent_and_realpath_errors() {
        let fs = FaultFs::wrap(real_fs());

        let env = ScriptedExeEnv {
            inner: FakeEnv::default(),
            exe: Err(PalError::plain(PalErrorKind::Io, "no current_exe")),
            realpath_err: None,
        };
        let p = platform().env(Arc::new(env)).fs(fs.clone()).build();
        assert!(matches!(load_manifest(&p), Err(LauncherError::ManifestInvalid(m)) if m.contains("no current_exe")));
        assert!(!manifest_absent(&p));

        let env = ScriptedExeEnv {
            inner: FakeEnv::default(),
            exe: Ok(PathBuf::from("/")),
            realpath_err: None,
        };
        let p = platform().env(Arc::new(env)).fs(fs.clone()).build();
        assert!(matches!(load_manifest(&p), Err(LauncherError::ManifestNotFound(m)) if m.contains("上層目錄不足")));
        assert!(!manifest_absent(&p));

        let env = ScriptedExeEnv {
            inner: FakeEnv::default(),
            exe: Ok(PathBuf::from("/nonexistent-sw-install/bin/serialwrapd")),
            realpath_err: Some(PalError::plain(PalErrorKind::PermissionDenied, "realpath denied")),
        };
        let p = platform().env(Arc::new(env)).fs(fs.clone()).build();
        assert!(matches!(load_manifest(&p), Err(LauncherError::ManifestNotFound(m)) if m.contains("realpath denied")));
        assert!(!manifest_absent(&p));

        let env = ScriptedExeEnv {
            inner: FakeEnv::default(),
            exe: Ok(PathBuf::from("/nonexistent-sw-bin")),
            realpath_err: None,
        };
        let p = platform().env(Arc::new(env)).fs(fs).build();
        assert!(matches!(load_manifest(&p), Err(LauncherError::ManifestNotFound(m)) if m.contains("上層目錄不足")));
        assert!(!manifest_absent(&p));
    }
}
