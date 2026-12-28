//! `serialwrapd` daemon 本體組裝（arch §6.1、計畫 P5-T19）。
//!
//! 對照 Python `sw_core/daemon.py`（`build_parser`、`_run_async`、`_resolve_test_allowlist`、`_load_config_data`、
//! `_write_config_endpoint`）與 `sw_core/test_allowlist.py`、`sw_core/session_manager.py` 的 Stage 0 測試鉤子：
//!
//! - 啟動順序：argv → SC-19 allowlist 判定（零副作用，早於目錄、profile 與鎖）→ `ensure_runtime_dirs` →
//!   `load_profiles` → 實例鎖 → `state.json` 載入 → SessionManager → flash 認線協調者（RX observer）→ Event Engine →
//!   初始掃描 → rank → update → bootstrap attach → watcher 啟動（DF-14）→ `/dev/ttyMCU` 端點（P8 Task 10；失敗 exit 1）→
//!   RPC bind → 寫 `config.yaml` 的 `socket_path`（SC-09，非致命）。端點以 RAII（`FlashGuard`）持有，任何退出路徑都在
//!   釋放實例鎖之前 unlink。
//! - 有序關機（SC-11，P8 Task 12 停止序 1～7）：停 accept（不等 handler）→ stopping gate → 停 watcher → 關事件
//!   intake → 停 `/dev/ttyMCU` 端點 → drain Phase 1（取消長 RPC）→ join handler → Phase 2 回條＋`FLUSHED_BY_SHUTDOWN`
//!   收尾 → event handler 收斂 → WAL flush＋sync＋close → 釋放鎖；任一步未收斂不跳過後續步驟，累積後 exit 1 並寫一行診斷。
//! - exit code：0（正常停機、`-h`）、1（未攔截 panic、停機未收斂、環境錯誤）、2（argv 錯誤、allowlist 拒絕、鎖衝突）、
//!   3（既有 `state.json` 讀取失敗）。

use std::collections::HashMap;
use std::ffi::CStr;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sw_core::arbiter::CommandRegistry;
use sw_core::daemon_log::{self, Code, FileSink, Level, LevelSetting, StderrSink, Q};
use sw_core::dlog;
use sw_core::event_engine::{EngineDeps, EventEngine};
use sw_core::flash_endpoint::{EndpointShutdown, FlashCoordinator, FlashEndpoint, ENDPOINT_GRACE};
use sw_core::mcu_patterns::McuPatternRegistry;
use sw_core::session_manager::{ManagerDeps, PersistObserver, SessionManager};
use sw_core::state_store::{load_state_with_warn, StateStore};
use sw_core::wal::{WalConfig, WalWriter};
#[cfg(feature = "test-fakes")]
use sw_core::wal::WalAppendReq;
#[cfg(feature = "test-fakes")]
use sw_pal::traits::FsRead;
use sw_pal::traits::{EndpointSpec, FsOps, InstanceLockError, InstanceLockGuard, IoWaker, ListenOptions, PalError, PalResult, SysEnv};
use sw_pal::{
    BackendKind, Capabilities, ConsoleKind, DeviceBackendKind, DeviceSelection, DeviceWatcher,
    PalPathFlavor, Platform, SkillPlatform,
};
use sw_proto::config_types::{load_profiles, ConfigError, ProfileFs, ProfileTemplate, RuntimeConfig};
use sw_proto::endpoint::Endpoint;
use sw_proto::pycompat::{decode_utf8_strict, py_strip, PyOsError};
use sw_proto::pyfmt::py_repr_str;
use sw_proto::pypath::{self, HomeLookup, PathFlavor};
use sw_proto::release_manifest::parse_current_release;
use sw_proto::runtime_paths::{
    resolve_daemon_dirs, resolve_wal_dir, DaemonDirs, EnvSnapshot, NativeTraits, PathsError,
    RuntimePaths,
};
use sw_proto::yaml11::YValue;

use crate::code_identity::{capture as capture_code_identity, CodeIdentity};
use crate::framing::{RpcHandler, RpcServer, RpcStopAccept};
use crate::service::{FlashState, Service, ServiceDeps, ServiceHandler};

pub use crate::service::TestAllowlist;

/// argparse `prog`。
const PROG: &str = "serialwrapd";
/// argparse `description`。
const DESCRIPTION: &str = "serialwrap daemon";
/// SC-19 隔離判定的三個目錄變數（依序檢查）。
const ISOLATION_ENV_VARS: [&str; 3] = ["SERIALWRAP_STATE_DIR", "SERIALWRAP_RUN_DIR", "SERIALWRAP_CONFIG_DIR"];
/// 測試鉤子的 CStr 會在執行檔中保留 NUL 邊界，供 release bundle 逐名掃描。
const ENV_TEST_DEVICE_ALLOWLIST: &CStr = c"SERIALWRAP_TEST_DEVICE_ALLOWLIST";
/// T13 staging 專用 WAL 紀錄注入（只存在於 test-fakes build）。
#[cfg(feature = "test-fakes")]
pub const ENV_TEST_T13_WAL_RECORD: &str = "SERIALWRAP_TEST_T13_WAL_RECORD";
/// T13 staging 專用 WAL payload；記錄掛在不存在的 COM250 上，不會開啟 UART。
#[cfg(feature = "test-fakes")]
pub const T13_WAL_TEST_PAYLOAD: &[u8] = b"serialwrap T13 isolated staging WAL evidence\n";
/// `test_allowlist.INVALID_CONFIG_REASON`。
const INVALID_CONFIG_REASON: &str = "invalid windows.test_device_allowlist";
/// Stage 0 測試鉤子（#3）：release 持久化落盤後、回覆前 `exit(137)`。
const ENV_TEST_KILL_AFTER_SAVE: &CStr = c"SERIALWRAP_TEST_KILL_AFTER_SAVE";
/// Stage 0 測試鉤子（#4）：release 持久化 commit 前的暫停目錄。
const ENV_TEST_PAUSE_BEFORE_RELEASE_SAVE: &CStr = c"SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE";

fn test_hook_env_name(name: &CStr) -> &str {
    name.to_str().expect("測試鉤子環境變數名稱必須是 ASCII")
}
/// 停止序步驟 3～5（含 4 的 handler join）與 5a 共用的期限（SC-11／arch §6.1；Python
/// `shutdown_drain(total_timeout_s=5.0)`）。P8 Task 12 起 handler join 移到 drain Phase 1 之後：長 RPC（file 傳輸、
/// force recover 的等待等）先被 Phase 1 取消，join 只等它們寫完回應，不再沿用 P5 時「先等 handler 自然結束」的
/// 20 s 上限（F100 勘誤針對的舊順序）。
const DRAIN_BUDGET: Duration = Duration::from_secs(5);
/// Python `EngineDeps` 預設（`engine.py`）：matcher 佇列上限與 per-daemon handler 上限。
const ENGINE_QUEUE_MAX: usize = 1024;
const ENGINE_PER_DAEMON_MAX: usize = 8;
/// DeviceWatcher 輪詢間隔（Python `DeviceWatcher(interval_s=1.0)`）。
const WATCHER_POLL: Duration = Duration::from_secs(1);
/// `parse_args` 以此 exit code 表示 `-h`（help 寫 stdout、exit 0）。
const HELP_EXIT: i32 = 0;

/// `parse_args` 的結果（Task 19 Produces）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonArgs {
    pub profile_dir: PathBuf,
    pub socket: String,
    pub lock: PathBuf,
    pub share_device: Option<String>,
    pub share_root: Option<PathBuf>,
    pub share_report_pipe: Option<u64>,
    pub share_generation: Option<String>,
}

// ---------------------------------------------------------------------------
// argparse 等價（`build_parser()`：`--profile-dir`／`--socket`／`--lock`，含 `-h`）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Opt {
    Help,
    ProfileDir,
    Socket,
    Lock,
}

const LONG_OPTS: [(&str, Opt); 4] = [
    ("--help", Opt::Help),
    ("--profile-dir", Opt::ProfileDir),
    ("--socket", Opt::Socket),
    ("--lock", Opt::Lock),
];

fn opt_display(o: Opt) -> &'static str {
    match o {
        Opt::Help => "-h/--help",
        Opt::ProfileDir => "--profile-dir",
        Opt::Socket => "--socket",
        Opt::Lock => "--lock",
    }
}

/// argparse `_negative_number_matcher`：`^-\d+$|^-\d*\.\d+$`。
fn looks_negative_number(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('-') else {
        return false;
    };
    let digits = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
    if !rest.is_empty() && digits(rest) {
        return true;
    }
    match rest.split_once('.') {
        Some((a, b)) => digits(a) && !b.is_empty() && digits(b),
        None => false,
    }
}

/// argparse `_parse_optional`：此 arg 是否為選項樣式（'O'）。
fn is_optional_like(arg: &str) -> bool {
    !(arg.is_empty() || !arg.starts_with('-') || arg == "-" || looks_negative_number(arg) || arg.contains(' '))
}

enum Match {
    Found(Opt, Option<String>),
    Ambiguous(String),
    Unknown,
}

/// 精確或唯一前綴比對（argparse `allow_abbrev=True`）；回 `(選項, explicit_arg)`。
fn match_option(arg: &str) -> Match {
    if arg == "-h" {
        return Match::Found(Opt::Help, None);
    }
    if let Some((_, o)) = LONG_OPTS.iter().find(|(s, _)| *s == arg) {
        return Match::Found(*o, None);
    }
    if let Some((name, value)) = arg.split_once('=') {
        if name == "-h" {
            return Match::Found(Opt::Help, Some(value.to_string()));
        }
        if let Some((_, o)) = LONG_OPTS.iter().find(|(s, _)| *s == name) {
            return Match::Found(*o, Some(value.to_string()));
        }
    }
    if arg.starts_with("--") {
        let (prefix, explicit) = match arg.split_once('=') {
            Some((p, v)) => (p, Some(v.to_string())),
            None => (arg, None),
        };
        let hits: Vec<&(&str, Opt)> = LONG_OPTS.iter().filter(|(s, _)| s.starts_with(prefix)).collect();
        return match hits.len() {
            0 => Match::Unknown,
            1 => Match::Found(hits[0].1, explicit),
            _ => {
                let names: Vec<&str> = hits.iter().map(|(s, _)| *s).collect();
                Match::Ambiguous(format!("ambiguous option: {prefix} could match {}", names.join(", ")))
            }
        };
    }
    Match::Unknown
}

/// `shutil.get_terminal_size().columns - 2`（`COLUMNS` 優先，其次 stdout 終端寬度，最後 80）。
fn help_width(env: &dyn SysEnv) -> usize {
    let cols = env
        .var("COLUMNS")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|c| *c > 0)
        .map(|c| c as usize)
        .or_else(|| env.terminal_columns().map(usize::from).filter(|c| *c > 0))
        .unwrap_or(80);
    cols.saturating_sub(2)
}

/// argparse `HelpFormatter._format_usage`（含 `usage: ` 前綴與結尾換行）。
fn format_usage(width: usize) -> String {
    let prefix = "usage: ";
    let parts = ["[-h]", "[--profile-dir PROFILE_DIR]", "[--socket SOCKET]", "[--lock LOCK]"];
    let one_line = format!("{PROG} {}", parts.join(" "));
    if prefix.len() + one_line.len() <= width {
        return format!("{prefix}{one_line}\n");
    }
    let get_lines = |items: &[&str], indent: &str, with_prefix: bool| -> Vec<String> {
        let mut lines = Vec::new();
        let mut line: Vec<&str> = Vec::new();
        let indented = indent.len();
        let mut line_len = if with_prefix { prefix.len() - 1 } else { indented - 1 };
        for part in items {
            if line_len + 1 + part.len() > width && !line.is_empty() {
                lines.push(format!("{indent}{}", line.join(" ")));
                line.clear();
                line_len = indented - 1;
            }
            line.push(part);
            line_len += part.len() + 1;
        }
        if !line.is_empty() {
            lines.push(format!("{indent}{}", line.join(" ")));
        }
        if with_prefix {
            if let Some(first) = lines.first_mut() {
                *first = first[indent.len()..].to_string();
            }
        }
        lines
    };
    let lines: Vec<String> = if (prefix.len() + PROG.len()) as f64 <= 0.75 * width as f64 {
        let indent = " ".repeat(prefix.len() + PROG.len() + 1);
        let mut items = vec![PROG];
        items.extend_from_slice(&parts);
        get_lines(&items, &indent, true)
    } else {
        let indent = " ".repeat(prefix.len());
        let mut lines = vec![PROG.to_string()];
        lines.extend(get_lines(&parts, &indent, false));
        lines
    };
    format!("{prefix}{}\n", lines.join("\n"))
}

/// `textwrap.wrap(text, width)` 的單段簡化版（以空白斷詞）。
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if !cur.is_empty() && cur.len() + 1 + word.len() > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// `parser.format_help()`（usage、description、options 區段）。
fn format_help(width: usize) -> String {
    let mut out = format_usage(width);
    out.push('\n');
    for line in wrap_words(DESCRIPTION, width.max(11)) {
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("\noptions:\n");
    let max_help_position = 24usize.min(width.saturating_sub(20).max(4));
    let action_max = "--profile-dir PROFILE_DIR".len() + 2;
    let help_position = (action_max + 2).min(max_help_position);
    let help_lines = wrap_words("show this help message and exit", width.saturating_sub(help_position).max(11));
    let invocation = "  -h, --help";
    if invocation.len() + 2 <= help_position {
        out.push_str(&format!("{invocation:<help_position$}{}\n", help_lines[0]));
    } else {
        out.push_str(&format!("{invocation}\n{}{}\n", " ".repeat(help_position), help_lines[0]));
    }
    for line in &help_lines[1..] {
        out.push_str(&format!("{}{line}\n", " ".repeat(help_position)));
    }
    out.push_str("  --profile-dir PROFILE_DIR\n  --socket SOCKET\n  --lock LOCK\n");
    out
}

fn usage_error(width: usize, msg: &str) -> (i32, String) {
    (2, format!("{}{PROG}: error: {msg}\n", format_usage(width)))
}

/// 解析 daemon 的 argv（Task 19 Produces）；錯誤回 `(exit code, stderr 訊息)`。
///
/// `-h`／`--help` 回 `(0, help 文字)`，呼叫端寫 stdout 並以 0 結束（argparse 行為）。
/// 預設值：`--profile-dir` = `PROFILE_DIR`、`--socket` = `DEFAULT_ENDPOINT`、`--lock` = `LOCK_PATH`。
/// usage 換行寬度為 argparse 預設的 78（`COLUMNS` 未設、非終端）；`run` 另依環境計算寬度。
pub fn parse_args(argv: &[String], paths: &RuntimePaths) -> Result<DaemonArgs, (i32, String)> {
    parse_args_width(argv, paths, 78)
}

fn parse_args_width(argv: &[String], paths: &RuntimePaths, width: usize) -> Result<DaemonArgs, (i32, String)> {
    parse_args_tracking_share(argv, paths, width, &mut false)
}

/// 模式判定與正式解析共用消耗順序；help／解析錯誤之後的參數不再影響環境選擇。
fn parse_args_tracking_share(argv: &[String], paths: &RuntimePaths, width: usize, share_seen: &mut bool) -> Result<DaemonArgs, (i32, String)> {
    let mut profile_dir = paths.profile_dir.clone();
    let mut socket = paths.default_endpoint.clone();
    let mut lock = paths.lock_path.clone();
    let mut share_device = None;
    let mut share_root = None;
    let mut share_report_pipe = None;
    let mut share_generation = None;
    let mut extras: Vec<String> = Vec::new();
    let args: &[String] = argv.get(1..).unwrap_or(&[]);
    let mut i = 0;
    let mut only_positional = false;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if only_positional {
            extras.push(arg.clone());
            continue;
        }
        if arg == "--" {
            // Python 3.12 argparse：`--` 只在被 positional 消耗時才移除；本 parser 無 positional，`--` 連同其後參數
            // 一律留在 extras → `unrecognized arguments: -- ...`、rc 2（sol-backfill p5 #5）。
            only_positional = true;
            extras.push(arg.clone());
            continue;
        }
        let (private, explicit) = arg.split_once('=').map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        if matches!(private, "--share-device" | "--share-root" | "--share-report-pipe" | "--share-generation") {
            if private == "--share-device" { *share_seen = true; }
            let value = match explicit {
                Some(v) => v.to_string(),
                None => match args.get(i).filter(|v| !v.starts_with('-')) {
                    Some(v) => { i += 1; v.clone() }
                    None => return Err(usage_error(width, &format!("argument {private}: expected one argument"))),
                },
            };
            match private {
                "--share-device" => {
                    if share_device.is_some() { return Err(usage_error(width, "--share-device 不可重複")); }
                    share_device = Some(sw_pal::share_device::canonical_com(&value)
                        .ok_or_else(|| usage_error(width, "--share-device 必須為 COM 加正整數"))?);
                }
                "--share-root" => share_root = Some(PathBuf::from(value)),
                "--share-report-pipe" => share_report_pipe = Some(value.parse::<u64>().map_err(|_| usage_error(width, "無效的繼承 pipe"))?),
                "--share-generation" => {
                    if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(usage_error(width, "世代必須為 32 個 hex 字元")); }
                    share_generation = Some(value);
                }
                _ => unreachable!(),
            }
            continue;
        }
        if !is_optional_like(arg) {
            extras.push(arg.clone());
            continue;
        }
        let (opt, explicit) = match match_option(arg) {
            Match::Found(o, e) => (o, e),
            Match::Ambiguous(msg) => return Err(usage_error(width, &msg)),
            Match::Unknown => {
                extras.push(arg.clone());
                continue;
            }
        };
        if opt == Opt::Help {
            if let Some(e) = explicit {
                return Err(usage_error(
                    width,
                    &format!("argument -h/--help: ignored explicit argument {}", py_repr_str(&e)),
                ));
            }
            return Err((HELP_EXIT, format_help(width)));
        }
        let value = match explicit {
            Some(v) => v,
            None => match args.get(i) {
                Some(v) if !is_optional_like(v) && v != "--" => {
                    i += 1;
                    v.clone()
                }
                _ => {
                    return Err(usage_error(
                        width,
                        &format!("argument {}: expected one argument", opt_display(opt)),
                    ))
                }
            },
        };
        match opt {
            Opt::ProfileDir => profile_dir = value,
            Opt::Socket => socket = value,
            Opt::Lock => lock = value,
            Opt::Help => {}
        }
    }
    if !extras.is_empty() {
        return Err(usage_error(width, &format!("unrecognized arguments: {}", extras.join(" "))));
    }
    Ok(DaemonArgs {
        profile_dir: PathBuf::from(profile_dir),
        socket,
        lock: PathBuf::from(lock),
        share_device, share_root, share_report_pipe, share_generation,
    })
}

// ---------------------------------------------------------------------------
// 環境、路徑與 SC-19 allowlist
// ---------------------------------------------------------------------------

/// `RuntimePaths::resolve` 等的家目錄查詢（`SysEnv` 委派）。
struct SysEnvHome<'a>(&'a dyn SysEnv);

impl HomeLookup for SysEnvHome<'_> {
    fn current_user_home(&self) -> Option<String> {
        self.0.current_user_home()
    }
    fn user_home(&self, user: &str) -> Option<String> {
        self.0.user_home(user)
    }
}

fn flavor_of(caps: &Capabilities) -> PathFlavor {
    match caps.path_flavor {
        PalPathFlavor::Posix => PathFlavor::Posix,
        PalPathFlavor::Windows => PathFlavor::Windows,
    }
}

fn native_traits(caps: &Capabilities) -> NativeTraits {
    NativeTraits {
        default_endpoint_is_tcp: caps.native_backend == BackendKind::Win,
        path_flavor: flavor_of(caps),
    }
}

/// 環境快照：Windows 路徑風格採大小寫不敏感（`os.environ`）。
fn snapshot_of(caps: &Capabilities, pairs: Vec<(String, String)>) -> EnvSnapshot {
    match caps.path_flavor {
        PalPathFlavor::Windows => EnvSnapshot::from_pairs_fold_upper(pairs),
        PalPathFlavor::Posix => EnvSnapshot::from_pairs(pairs),
    }
}

/// 解析 `RuntimePaths`（GAP-X1：`SERIALWRAP_TCP_PORT` 非整數 → `Err`，訊息與 CLI 相同）。
fn resolve_paths(p: &Platform) -> Result<RuntimePaths, String> {
    let env = snapshot_of(&p.caps, p.env.vars());
    RuntimePaths::resolve(&env, native_traits(&p.caps), &SysEnvHome(&*p.env)).map_err(|e| match e {
        PathsError::InvalidTcpPort { raw } => {
            format!("serialwrap: invalid SERIALWRAP_TCP_PORT: {}\n", py_repr_str(&raw))
        }
    })
}

fn existing_manifest(p: &Platform, path: PathBuf) -> Option<PathBuf> {
    (p.fs.exists(&path) && !p.fs.is_dir(&path)).then_some(path)
}

/// `sw-cli::install_layout::locate_manifest` 的 daemon 啟動期等價路徑。
fn locate_code_manifest(
    p: &Platform,
    env: &EnvSnapshot,
    paths: &RuntimePaths,
    executable: Option<&Path>,
) -> Option<PathBuf> {
    let flavor = flavor_of(&p.caps);
    let home = SysEnvHome(&*p.env);
    if let Some(raw) = env
        .get("SERIALWRAP_RELEASE_MANIFEST")
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let expanded = pypath::expanduser(flavor, raw, env, &home);
        let path = PathBuf::from(pypath::normpath(flavor, &expanded));
        if let Some(path) = existing_manifest(p, path) {
            return Some(path);
        }
    }

    let bundle_root = executable.and_then(|path| path.parent()?.parent());
    if let Some(root) = bundle_root {
        if let Some(path) = existing_manifest(p, root.join("release-manifest.json")) {
            return Some(path);
        }
    }

    if flavor != PathFlavor::Windows {
        return None;
    }

    let install_root = env
        .get("SERIALWRAP_INSTALL_ROOT")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|raw| {
            let expanded = pypath::expanduser(flavor, raw, env, &home);
            PathBuf::from(expanded)
        })
        .unwrap_or_else(|| {
            p.env.local_appdata()
                .unwrap_or_else(|| PathBuf::from(&paths.data_dir))
                .join("Programs")
                .join("serialwrap")
        });
    let current_path = install_root.join("bin").join("current-release.json");
    let current = p
        .fs
        .read(&current_path)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| parse_current_release(&text).ok())?;
    let version_dir = if pypath::isabs(flavor, &current.dir) {
        PathBuf::from(current.dir)
    } else {
        install_root.join(current.dir)
    };
    existing_manifest(p, version_dir.join("release-manifest.json"))
}

/// daemon 起動時只捕捉一次 manifest 指紋；讀取或解析失敗時不嘗試其他指紋來源。
fn load_code_identity(p: &Platform, env: &EnvSnapshot, paths: &RuntimePaths) -> CodeIdentity {
    let executable = p.env.current_exe().ok().map(|path| {
        let real = p.env.realpath(&path).unwrap_or(path);
        without_verbatim_prefix(&real)
    });
    let manifest = locate_code_manifest(p, env, paths, executable.as_deref());
    capture_code_identity(executable.as_deref(), manifest.as_deref(), |path| {
        p.fs.read(path).ok()
    })
}

/// 對齊 CLI resolver，移除 Windows `realpath` 加入的 verbatim prefix。
fn without_verbatim_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(unc) = text.strip_prefix("\\\\?\\UNC\\") {
        PathBuf::from(format!("\\\\{unc}"))
    } else if let Some(rest) = text.strip_prefix("\\\\?\\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// `default_isolation_paths()`：移除三個隔離變數後解析的預設路徑（HOME／XDG 照舊，每次重新讀取）。
fn isolation_defaults(env: &dyn SysEnv, caps: &Capabilities) -> Option<RuntimePaths> {
    let pairs: Vec<(String, String)> = env
        .vars()
        .into_iter()
        .filter(|(k, _)| {
            let key = match caps.path_flavor {
                PalPathFlavor::Windows => k.to_uppercase(),
                PalPathFlavor::Posix => k.clone(),
            };
            !ISOLATION_ENV_VARS.contains(&key.as_str())
        })
        .collect();
    RuntimePaths::resolve(&snapshot_of(caps, pairs), native_traits(caps), &SysEnvHome(env)).ok()
}

/// `os.path.normcase(os.path.abspath(os.path.expanduser(v)))`。
fn normalize_path(f: PathFlavor, raw: &str, env: &EnvSnapshot, home: &dyn HomeLookup) -> String {
    let expanded = pypath::expanduser(f, raw, env, home);
    let abs = if pypath::isabs(f, &expanded) {
        expanded
    } else {
        let cwd = std::env::current_dir()
            .map(|c| c.to_string_lossy().into_owned())
            .unwrap_or_default();
        pypath::join(f, &cwd, &[&expanded])
    };
    let norm = pypath::normpath(f, &abs);
    match f {
        PathFlavor::Windows => norm.replace('/', "\\").to_lowercase(),
        PathFlavor::Posix => norm,
    }
}

/// `isolation_reason`：依 STATE、RUN、CONFIG 順序回報第一個不符隔離條件的項目；全部符合回 None。
fn isolation_reason(env: &dyn SysEnv, caps: &Capabilities, defaults: &RuntimePaths) -> Option<String> {
    let snap = snapshot_of(caps, env.vars());
    let home = SysEnvHome(env);
    let f = flavor_of(caps);
    for var in ISOLATION_ENV_VARS {
        let raw = snap.get(var).unwrap_or("");
        if py_strip(raw).is_empty() {
            return Some(format!("not an isolated instance: {var} unset"));
        }
        let default = match var {
            "SERIALWRAP_STATE_DIR" => &defaults.state_dir,
            "SERIALWRAP_RUN_DIR" => &defaults.run_dir,
            _ => &defaults.config_dir,
        };
        // Python `_isolation_reason`：`raw = (env.get(var) or "").strip()` 後才正規化（審查 F79）。
        if normalize_path(f, py_strip(raw), &snap, &home) == normalize_path(f, default, &snap, &home) {
            return Some(format!("not an isolated instance: {var} equals default"));
        }
    }
    None
}

/// env allowlist：有非空白內容即採用（逗號分隔、strip、去空、保序去重；解析後為空亦不回退 config）。
fn env_allowlist(env: &dyn SysEnv) -> Option<Vec<String>> {
    let raw = env.var(test_hook_env_name(ENV_TEST_DEVICE_ALLOWLIST))?;
    if py_strip(&raw).is_empty() {
        return None;
    }
    let mut coms: Vec<String> = Vec::new();
    for item in raw.split(',') {
        let item = py_strip(item).to_string();
        if !item.is_empty() && !coms.contains(&item) {
            coms.push(item);
        }
    }
    Some(coms)
}

fn allowlist_decision(enabled: bool, coms: Vec<String>, source: &'static str, reason: Option<String>) -> TestAllowlist {
    TestAllowlist {
        enabled,
        coms,
        source,
        rejected_reason: reason,
    }
}

fn resolve_allowlist_with_caps(
    env: &dyn SysEnv,
    caps: &Capabilities,
    cfg: Option<&RuntimeConfig>,
    defaults: &RuntimePaths,
) -> TestAllowlist {
    let (source, coms) = match env_allowlist(env) {
        Some(coms) => ("env", coms),
        None => match cfg.map_or(Ok(None), RuntimeConfig::windows_test_device_allowlist) {
            Err(()) => {
                return allowlist_decision(false, Vec::new(), "config", Some(INVALID_CONFIG_REASON.to_string()))
            }
            Ok(None) => return allowlist_decision(false, Vec::new(), "none", None),
            Ok(Some(coms)) => ("config", coms),
        },
    };
    if coms.is_empty() {
        return allowlist_decision(false, Vec::new(), "none", None);
    }
    match isolation_reason(env, caps, defaults) {
        Some(reason) => allowlist_decision(false, Vec::new(), source, Some(reason)),
        None => allowlist_decision(true, coms, source, None),
    }
}

/// `SERIALWRAP_TEST_DEVICE_ALLOWLIST`（env 優先）與 `windows.test_device_allowlist`（config）的解析（SC-19，P1 T13 規格 1～3 逐字）。
///
/// 路徑風格以 `defaults` 的分隔字元推斷（含 `\` → Windows，否則 POSIX）。
pub fn resolve_test_allowlist(env: &dyn SysEnv, cfg: &RuntimeConfig, defaults: &RuntimePaths) -> TestAllowlist {
    resolve_allowlist_with_caps(env, &caps_for_defaults(defaults), Some(cfg), defaults)
}

/// test-fakes staging 專用：以不存在的 allowlist COM 寫入可辨認的 WAL 紀錄，不建立 session、不呼叫序列埠後端。
/// 正式 build 不含此函式；要求必須同時指定 staging 開關及精確的 COM250 env allowlist。
#[cfg(feature = "test-fakes")]
pub fn append_t13_staging_wal_record(
    env: &dyn SysEnv,
    fs: &dyn FsRead,
    wal: &WalWriter,
    allow: &TestAllowlist,
) -> Result<bool, String> {
    match env.var(ENV_TEST_T13_WAL_RECORD).as_deref() {
        None => return Ok(false),
        Some(path) if !path.trim().is_empty() => {
            let marker = fs
                .read(Path::new(path))
                .map_err(|error| format!("讀取 T13 WAL marker 失敗：{}", error.py_message))?;
            if marker != T13_WAL_TEST_PAYLOAD {
                return Err("T13 WAL marker 內容不符".into());
            }
        }
        Some(_) => return Err(format!("{ENV_TEST_T13_WAL_RECORD} 不得為空")),
    }
    if !allow.enabled || allow.source != "env" || allow.coms.as_slice() != ["COM250"] {
        return Err("T13 WAL 記錄要求啟用來源為 env 且唯一 allowlist 為 COM250".into());
    }
    let result = wal.append(WalAppendReq {
        com: "COM250",
        dir: "RX",
        source: "test",
        payload: T13_WAL_TEST_PAYLOAD,
        cmd_id: None,
        loss_flag: false,
        meta: None,
    });
    if !result.ok || result.loss_flag {
        return Err(format!("T13 staging WAL 記錄寫入失敗：{result:?}"));
    }
    Ok(true)
}

fn caps_for_defaults(defaults: &RuntimePaths) -> Capabilities {
    let win = defaults.state_dir.contains('\\');
    Capabilities {
        path_flavor: if win { PalPathFlavor::Windows } else { PalPathFlavor::Posix },
        af_unix: !win,
        native_backend: if win { BackendKind::Win } else { BackendKind::Posix },
        default_skill: if win { SkillPlatform::Windows } else { SkillPlatform::Linux },
        text_newline: if win { "\r\n" } else { "\n" },
        exec_replace: !win,
        on_demand_autostart: win,
        console_kind: if win { ConsoleKind::TcpTelnet } else { ConsoleKind::Pty },
        native_device: if win { DeviceBackendKind::Win } else { DeviceBackendKind::Posix },
        // P6：與 `sw_pal::native()` 的平台值一致（Windows 宣告 com0com console 可用）。
        com0com_console: win,
        flash_endpoint: !win,
    }
}

/// `decide_on_unreadable_config`（`test_allowlist.py:131-150`，parity #47）。
fn decide_on_unreadable_config(env: &dyn SysEnv, caps: &Capabilities, defaults: &RuntimePaths, error: &str) -> TestAllowlist {
    if env_allowlist(env).is_some() {
        return resolve_allowlist_with_caps(env, caps, None, defaults);
    }
    if isolation_reason(env, caps, defaults).is_some() {
        return allowlist_decision(false, Vec::new(), "none", None);
    }
    allowlist_decision(false, Vec::new(), "config", Some(format!("invalid config.yaml: {error}")))
}

/// SC-09：config 讀取路徑（`resolve_config_path(for_write=False)`：`SERIALWRAP_CONFIG` 原樣勝出，即使不存在 →
/// `CONFIG_DIR/config.yaml`（存在時）→ 系統檔（存在時）→ `CONFIG_DIR/config.yaml`）。
fn config_read_path(env: &EnvSnapshot, paths: &RuntimePaths, p: &Platform) -> String {
    let f = flavor_of(&p.caps);
    if let Some(v) = env.get("SERIALWRAP_CONFIG") {
        if !py_strip(v).is_empty() {
            return pypath::expanduser(f, v, env, &SysEnvHome(&*p.env));
        }
    }
    if p.fs.exists(Path::new(&paths.config_yaml)) {
        return paths.config_yaml.clone();
    }
    if p.fs.exists(Path::new(&paths.system_config_path)) {
        return paths.system_config_path.clone();
    }
    paths.config_yaml.clone()
}

/// SC-09：config 寫入路徑（`SERIALWRAP_CONFIG`（strip 非空、expanduser）> `CONFIG_DIR/config.yaml`；永不寫系統檔）。
fn config_write_path(env: &EnvSnapshot, paths: &RuntimePaths, f: PathFlavor, home: &dyn HomeLookup) -> String {
    if let Some(v) = env.get("SERIALWRAP_CONFIG") {
        if !py_strip(v).is_empty() {
            return pypath::expanduser(f, v, env, home);
        }
    }
    paths.config_yaml.clone()
}

/// `str(OSError)`：有 errno／winerror 時附上 `: '<filename>'`。
fn os_error_text(e: &PalError, path: &str) -> String {
    if e.os_code.is_some() || e.winerror.is_some() {
        format!("{}: {}", e.py_message, py_repr_str(path))
    } else {
        e.py_message.clone()
    }
}

/// OSError 的 Python 例外類別名（補 `py_exc_name` 未涵蓋的 EISDIR／ENOTDIR）。
fn os_exc_name(e: &PalError) -> &'static str {
    match e.os_code {
        Some(21) => "IsADirectoryError",
        Some(20) => "NotADirectoryError",
        _ => e.py_exc_name(),
    }
}

/// YAML 解析錯誤 → PyYAML 例外類別名（對照表 `contracts/golden/allowlist_unreadable_config.tsv` 由 Python 基線實測）。
fn yaml_exc_name(m: &str) -> &'static str {
    // 審查 F80：PyYAML 的 timestamp regex 不符 → `None.groupdict()` 的 AttributeError；未知 bool 值 → `bool_values[...]`
    // 的 KeyError；重複 anchor → ComposerError；不相容／重複的 %YAML 指令 → ParserError（Python 基線實測，見 golden）。
    if m.contains("recursion limit exceeded") {
        "RecursionError"
    } else if m.contains("unacceptable character") {
        "ReaderError"
    } else if m.contains("invalid timestamp format") {
        "AttributeError"
    } else if m.contains("invalid bool value") {
        "KeyError"
    } else if m.contains("incompatible or duplicate YAML directive") {
        "ParserError"
    } else if m.contains("expected a single document")
        || m.contains("found unknown anchor")
        || m.contains("found undefined alias")
        || m.contains("found duplicate anchor")
        || m.contains("alias expansion limit")
    {
        "ComposerError"
    } else if m.contains("could not determine a constructor")
        || m.contains("found unhashable key")
        || m.contains("expected a mapping")
        || m.contains("expected a single mapping item")
        || m.contains("base64")
        || m.contains("invalid padding")
    {
        "ConstructorError"
    } else if m.starts_with("invalid ") || m.ends_with(" out of range") {
        "ValueError"
    } else if m.contains("while parsing") || m.contains("did not find expected") {
        "ParserError"
    } else {
        "ScannerError"
    }
}

/// `_load_config_data()`：缺檔（或非一般檔）→ `(空, None)`；存在但讀取／UTF-8／YAML 失敗 → `(空, Some(<Python 例外類別名>))`。
fn load_config_for_allowlist(path: &str, fs: &dyn FsOps) -> (RuntimeConfig, Option<String>) {
    let empty = || RuntimeConfig::from_text(None).expect("空 config 必可建立");
    let p = Path::new(path);
    if !fs.exists(p) || fs.is_dir(p) {
        return (empty(), None);
    }
    let bytes = match fs.read(p) {
        Ok(b) => b,
        Err(e) => return (empty(), Some(os_exc_name(&e).to_string())),
    };
    let Ok(text) = decode_utf8_strict(&bytes) else {
        return (empty(), Some("UnicodeDecodeError".to_string()));
    };
    match RuntimeConfig::from_text(Some(&text)) {
        Ok(cfg) => (cfg, None),
        Err(ConfigError::Yaml(e)) => (empty(), Some(yaml_exc_name(&e.message).to_string())),
        Err(_) => (empty(), Some("ValueError".to_string())),
    }
}

/// 會轉述環境變數值或設定檔內容的錯誤（issue 171）：stderr 寫 `text`，記錄檔只寫 `file_text`（L6）。
struct RedactedError {
    text: String,
    file_text: String,
}

impl From<String> for RedactedError {
    /// 內容只含路徑、錯誤碼等允許記錄的欄位時，兩邊相同。
    fn from(text: String) -> Self {
        RedactedError {
            file_text: text.clone(),
            text,
        }
    }
}

impl From<ConfigError> for RedactedError {
    /// YAML 錯誤訊息會轉述出錯的 tag、anchor 或純量；記錄檔只留類別與位置。
    fn from(e: ConfigError) -> Self {
        let text = e.to_string();
        let file_text = match &e {
            ConfigError::Yaml(y) => match y.position {
                Some((line, column)) => format!("YamlError（line {line}, column {column}）"),
                None => "YamlError".to_string(),
            },
            _ => text.clone(),
        };
        RedactedError { text, file_text }
    }
}

/// 啟動失敗的單行 ERROR（stderr 為 `msg` 加換行）；行程隨後結束。
fn startup_error(msg: &str) {
    startup_error_redacted(msg, msg);
}

/// 同 [`startup_error`]，記錄檔改寫 `file_msg`。
fn startup_error_redacted(msg: &str, file_msg: &str) {
    daemon_log::fatal(&format!("{msg}\n"), file_msg);
}

/// 後端環境變數錯誤：stderr 帶原值（既有輸出），記錄檔只留變數名稱與類別。
fn backend_env_error(e: &RedactedError) {
    startup_error_redacted(
        &format!("{PROG}: {}", e.text),
        &format!("{PROG}: {}", e.file_text),
    );
}

/// `SERIALWRAP_{RPC,LOCK,DEVICE}_BACKEND` 合法性檢查（02 §2.1：不 strip、`or "auto"`、`.lower()`）；
/// 非法值或非本 build 的原生後端 → `Err`（Python 為 ValueError traceback，exit 1；訊息非契約，G5）。
/// 單一變數的檢查；呼叫點對齊 Python 第一次選擇該後端的位置（審查 F78）：DEVICE 於 `load_profiles`／
/// `no profiles loaded` 之後（`select_device_backend()`）、LOCK 於取鎖前（`_build_lock`）、RPC 於建 server 前
/// （`_build_server`，SessionManager 建構之後、任何 attach 之前）。
fn check_backend_env(env: &dyn SysEnv, caps: &Capabilities, name: &str) -> Result<(), RedactedError> {
    let native_win = caps.native_backend == BackendKind::Win;
    let raw = env.var(name).filter(|v| !v.is_empty()).unwrap_or_else(|| "auto".to_string());
    let mode = raw.to_lowercase();
    let is_win = match mode.as_str() {
        "posix" | "unix" | "termios" => false,
        "win" | "windows" | "win32" => true,
        "auto" => native_win,
        _ => {
            return Err(RedactedError {
                text: format!("unsupported backend: {}", py_repr_str(&mode)),
                file_text: format!("unsupported backend（{name}）"),
            })
        }
    };
    if is_win != native_win {
        return Err(RedactedError {
            text: format!("backend {} is not available in this build", py_repr_str(&raw)),
            file_text: format!("backend not available in this build（{name}）"),
        });
    }
    Ok(())
}

/// CONFIG／STATE／RUN／WAL／EVENTS／EVENTS_RUNTIME 目錄建立（`ensure_runtime_dirs()`）；失敗時附目錄角色名稱。
fn ensure_runtime_dirs(
    paths: &RuntimePaths,
    dirs: &DaemonDirs,
    fs: &dyn FsOps,
) -> Result<(), (&'static str, PalError)> {
    for (role, d) in [
        ("CONFIG_DIR", &paths.config_dir),
        ("STATE_DIR", &paths.state_dir),
        ("RUN_DIR", &paths.run_dir),
        ("WAL_DIR", &paths.wal_dir),
        ("EVENTS_DIR", &dirs.events_dir),
        ("EVENTS_RUNTIME_DIR", &dirs.events_runtime_dir),
    ] {
        fs.mkdirs(Path::new(d)).map_err(|e| (role, e))?;
    }
    Ok(())
}

/// 採用啟動快照，回傳使用者的檔案是否什麼都沒有（要警告）。須在替換前判斷：Windows 的快照已補上內建 passthrough 範本，
/// 替換後再看就永遠不會警告。
fn adopt_initial_candidate(load: &mut sw_proto::config_types::LoadResult, candidate: Option<&sw_core::profile_catalog::ProfileCandidate>) -> bool {
    let empty = load.profiles.is_empty() && load.templates.is_empty();
    if let Some(candidate) = candidate { *load = candidate.load.clone(); }
    empty
}

/// Windows 原生：無 passthrough template 時追加 `windows-default-passthrough`（`ready_probe=""`，同受 SC-35）。
fn inject_windows_passthrough(templates: &mut Vec<ProfileTemplate>) {
    if templates.iter().any(|t| t.platform == "passthrough") {
        return;
    }
    templates.push(windows_default_passthrough());
}

/// `ProfileTemplate(profile_name="windows-default-passthrough", platform="passthrough", ready_probe="")`；
/// 其餘欄位取 `load_profiles` 對最小 template 的解析結果（與 dataclass 預設一致，避免重複硬寫預設）。
fn windows_default_passthrough() -> ProfileTemplate {
    struct OneFile;
    impl ProfileFs for OneFile {
        fn flavor(&self) -> PathFlavor {
            PathFlavor::Posix
        }
        fn is_dir(&self, p: &str) -> bool {
            p == "/builtin"
        }
        fn list_dir(&self, _p: &str) -> Result<Vec<String>, PyOsError> {
            Ok(vec!["builtin.yaml".to_string()])
        }
        fn read_bytes(&self, _p: &str) -> Result<Vec<u8>, PyOsError> {
            Ok(b"profiles:\n  windows-default-passthrough:\n    platform: passthrough\n    ready_probe: ''\n".to_vec())
        }
        fn expanduser(&self, p: &str) -> String {
            p.to_string()
        }
    }
    load_profiles("/builtin", &OneFile)
        .ok()
        .and_then(|l| l.templates.into_iter().next())
        .expect("內建 passthrough template 必可解析")
}

/// RPC listener 選項（基線 SC-08 撤回：mode `0o660`、`ensure_dir_mode` None；`SERIALWRAP_SOCKET_GROUP` 非空 → group）。
fn listen_options(env: &dyn SysEnv) -> ListenOptions {
    let group = env
        .var("SERIALWRAP_SOCKET_GROUP")
        .map(|g| py_strip(&g).to_string())
        .filter(|g| !g.is_empty());
    ListenOptions {
        mode: 0o660,
        group,
        ensure_dir_mode: None,
    }
}

/// Windows loopback bind 失敗時提供可行動的埠診斷；daemon 執行期不自動換埠。
#[doc(hidden)]
pub fn rpc_bind_error_with_windows_hint(
    original: &str,
    endpoint: &EndpointSpec,
    backend: BackendKind,
) -> String {
    let EndpointSpec::Tcp { host, port } = endpoint else {
        return original.to_string();
    };
    let loopback = host == "localhost"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
        || host
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|address| address.is_loopback());
    if backend != BackendKind::Win || !loopback {
        return original.to_string();
    }
    format!(
        "{original}\n{PROG}: Windows 無法 bind 本機 TCP 埠 {port}；埠可能位於系統保留區間或已被占用。可執行 `netsh int ipv4 show excludedportrange protocol=tcp` 檢查保留區間，再修改 config.yaml 的 socket_path 或 SERIALWRAP_TCP_PORT。daemon 執行期不會自動換埠。"
    )
}

/// sw-proto → sw-pal 的唯一端點轉換點（sw-pal 不依賴 sw-proto）。
fn to_endpoint_spec(e: &Endpoint) -> EndpointSpec {
    match e {
        Endpoint::Unix(path) => EndpointSpec::Unix(sw_pal::os_string_from_bytes(path.as_bytes())),
        Endpoint::Tcp { host, port } => EndpointSpec::Tcp {
            host: host.clone(),
            port: *port,
        },
    }
}

/// `load_profiles` 的檔案系統（經 PAL `FsOps`）。
struct DaemonProfileFs<'a> {
    fs: &'a dyn FsOps,
    flavor: PathFlavor,
    env: &'a EnvSnapshot,
    home: SysEnvHome<'a>,
}

fn pal_os_error(e: PalError, filename: &str) -> PyOsError {
    PyOsError {
        errno: e.os_code.map(i64::from),
        winerror: e.winerror.map(i64::from),
        strerror: Some(e.strerror),
        filename: Some(filename.to_string()),
        plain: None,
    }
}

impl ProfileFs for DaemonProfileFs<'_> {
    fn flavor(&self) -> PathFlavor {
        self.flavor
    }
    fn is_dir(&self, p: &str) -> bool {
        self.fs.is_dir(Path::new(p))
    }
    fn list_dir(&self, p: &str) -> Result<Vec<String>, PyOsError> {
        self.fs.list_dir(Path::new(p)).map_err(|e| pal_os_error(e, p))
    }
    fn read_bytes(&self, p: &str) -> Result<Vec<u8>, PyOsError> {
        self.fs.read(Path::new(p)).map_err(|e| pal_os_error(e, p))
    }
    fn expanduser(&self, p: &str) -> String {
        pypath::expanduser(self.flavor, p, self.env, &self.home)
    }
}

/// manager 擁有的 profile 載入來源；config.yaml 不在此來源中。
struct ProfileDirectory {
    dir: String,
    fs: Arc<dyn FsOps>,
    env: Arc<dyn SysEnv>,
    flavor: PathFlavor,
    windows: bool,
    share: Option<(String, PathBuf)>,
}
impl ProfileDirectory {
    fn read_snapshot(&self, initial: bool) -> Result<sw_core::profile_catalog::ProfileCandidate, sw_core::profile_catalog::ReloadError> {
        if let Some((_, root)) = &self.share {
            sw_pal::share_root::validate(root).map_err(|_| sw_core::profile_catalog::ReloadError::invalid(&self.dir, "私有工作根含連結或無法驗證"))?;
        }
        let env = match self.flavor {
            PathFlavor::Windows => EnvSnapshot::from_pairs_fold_upper(self.env.vars()),
            PathFlavor::Posix => EnvSnapshot::from_pairs(self.env.vars()),
        };
        let fs = DaemonProfileFs { fs: &*self.fs, flavor: self.flavor, env: &env, home: SysEnvHome(&*self.env) };
        let read = if initial { sw_core::profile_catalog::read_initial_candidate } else { sw_core::profile_catalog::read_candidate };
        let mut candidate = read(&self.dir, &fs, &|p| {
            self.fs.modified_ns(Path::new(p)).map_err(|e| sw_core::profile_catalog::ReloadError::invalid(p, e.py_message))
        })?;
        if self.windows { inject_windows_passthrough(&mut candidate.load.templates); }
        // 啟動時由呼叫端核對採用後的內容並回報錯誤碼；這裡的錯誤會帶私有根的路徑。
        if let Some((com, root)) = self.share.as_ref().filter(|_| !initial) {
            crate::share_startup::validate_profiles(&candidate.load, com, root)
                .map_err(|e| sw_core::profile_catalog::ReloadError::invalid(&self.dir, e))?;
        }
        Ok(candidate)
    }
}

impl sw_core::profile_catalog::ProfileSource for ProfileDirectory {
    fn read(&self) -> Result<sw_core::profile_catalog::ProfileCandidate, sw_core::profile_catalog::ReloadError> { self.read_snapshot(false) }
}

// ---------------------------------------------------------------------------
// Stage 0 測試鉤子（parity #3／#4／#68：產品 build 亦讀 env，僅隔離實例生效）
// ---------------------------------------------------------------------------

/// `_test_kill_after_save_hook`／`_test_release_persist_point` 的 Rust 承接（`session_manager.py:8010-8077`）。
struct Stage0Hooks {
    kill: bool,
    pause_dir: Option<String>,
    /// `isolation_reason(os.environ, default_isolation_paths())`（None＝隔離實例）。
    isolation: Option<String>,
    warn: Arc<dyn Fn(String) + Send + Sync>,
    pid: u32,
    fs: Arc<dyn FsOps>,
    /// test-fakes `DaemonHooks` 的 release commit 前後掛鉤（產品為 None）。
    before_release: Option<Arc<dyn Fn() + Send + Sync>>,
    after_release: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Stage0Hooks {
    /// `_test_kill_after_save_hook(release_kill_point)`。
    fn kill_after_save(&self, release_kill_point: bool) {
        if !self.kill {
            return;
        }
        if let Some(reason) = &self.isolation {
            (self.warn)(format!("SERIALWRAP_TEST_KILL_AFTER_SAVE=1 已忽略：{reason}（非隔離實例不得終止行程）"));
            return;
        }
        if !release_kill_point {
            return;
        }
        (self.warn)(
            "SERIALWRAP_TEST_KILL_AFTER_SAVE=1：state 已落盤，於回應前以 os._exit(137) 模擬程序被殺（隔離實例）"
                .to_string(),
        );
        let _ = daemon_log::flush(LOG_FLUSH);
        std::process::exit(137);
    }

    /// `_test_release_persist_point()`：commit 前暫停點（寫 `arrived`、每 50 ms 輪詢 `go`、上限 600 s）。
    /// 建目錄或寫 `arrived` 失敗即回 `Err`（Python 例外穿出，release 持久化失敗；審查 F85）。
    fn release_persist_point(&self) -> PalResult<()> {
        let Some(raw) = &self.pause_dir else {
            return Ok(());
        };
        if let Some(reason) = &self.isolation {
            (self.warn)(format!("SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE 已忽略：{reason}（非隔離實例不得暫停）"));
            return Ok(());
        }
        let dir = Path::new(raw);
        // RPC 的 EXCEPTION message 為 Python `str(OSError)`：附上失敗的路徑（`os.makedirs` 為第一個不存在層級；
        // 審查 3afdc4f #4）。
        self.fs.mkdirs(dir).map_err(|e| {
            let mut failed = dir;
            while let Some(parent) = failed.parent().filter(|p| !p.as_os_str().is_empty() && !self.fs.exists(p)) {
                failed = parent;
            }
            with_filename(e, failed)
        })?;
        let arrived = dir.join("arrived");
        self.fs
            .write_file(&arrived, format!("pid={}\n", self.pid).as_bytes())
            .map_err(|e| with_filename(e, &arrived))?;
        let go = dir.join("go");
        let deadline = Instant::now() + Duration::from_secs(600);
        while !self.fs.exists(&go) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }
}

/// `str(OSError)` 附檔名：`[Errno N] msg: '<path>'`（無 errno／winerror 時不附）。
fn with_filename(mut e: PalError, path: &Path) -> PalError {
    if e.os_code.is_some() || e.winerror.is_some() {
        e.py_message = format!("{}: {}", e.py_message, py_repr_str(&path.to_string_lossy()));
    }
    e
}

impl PersistObserver for Stage0Hooks {
    fn before_release_commit(&self) -> PalResult<()> {
        self.release_persist_point()?;
        if let Some(h) = &self.before_release {
            h();
        }
        Ok(())
    }
    fn after_commit(&self, release: bool) {
        if release {
            if let Some(h) = &self.after_release {
                h();
            }
        }
        self.kill_after_save(release);
    }
}

// ---------------------------------------------------------------------------
// 觀測階段與掛鉤
// ---------------------------------------------------------------------------

/// 啟動／停機階段（恆編譯；test-fakes 下轉為 `TraceEvent`）。產品 build 不讀取欄位（trace 掛鉤恆為 None）。
#[allow(dead_code)]
enum Stage {
    InitialScan,
    Rank,
    UpdateDevices,
    BootstrapAttach,
    WatcherStart,
    Bound,
    EndpointWritten,
    ServerStopAccept,
    ShutdownGate,
    WatcherStopped,
    EngineIntakeClosed,
    FlashStopped { joined: bool, unlinked: bool },
    DrainPhase1,
    HandlersJoined { pending: Vec<String> },
    DrainPhase2 { stalled: Vec<String>, drained: Vec<(String, bool)> },
    SessionsDrained { flushed: Vec<(String, String)>, stalled: Vec<String> },
    EngineStopped { unreaped: Vec<String> },
    WalShutdown { ok: bool },
    LockReleased,
}

type Hook = Arc<dyn Fn() + Send + Sync>;

/// 私有掛鉤（恆編譯、產品全為 None；test-fakes 的 `run_with_hooks` 由 `DaemonHooks` 轉入）。
#[derive(Default)]
struct Hooks {
    before_release_commit: Option<Hook>,
    after_release_commit: Option<Hook>,
    #[cfg(feature = "test-fakes")]
    after_handoff_grant: Option<Hook>,
    #[cfg(feature = "test-fakes")]
    before_handoff_stop_accept: Option<Hook>,
    #[cfg(feature = "test-fakes")]
    before_server_stop_accept: Option<Hook>,
    trace: Option<Box<dyn Fn(Stage) + Send + Sync>>,
    /// 每筆 RPC 分派前以 method 名呼叫（test-fakes `DaemonHooks::rpc_call`）。
    rpc_call: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    /// `SessionManager` 建立後呼叫一次（test-fakes `DaemonHooks::on_manager`）。
    on_manager: Option<Box<dyn Fn(Arc<SessionManager>) + Send + Sync>>,
    /// issue 171：是否套用 `SERIALWRAP_LOG_LEVEL` 並安裝記錄檔（只有產品 `run()` 為 true；in-process 測試不改全域記錄器）。
    install_log: bool,
}

/// `Hooks::rpc_call` 的分派包裝：先呼叫掛鉤再交給實際 handler（產品 build 不建立）。
struct HookedHandler {
    inner: Arc<dyn RpcHandler>,
    hook: Arc<dyn Fn(&str) + Send + Sync>,
    #[cfg(feature = "test-fakes")]
    after_handoff_grant: Option<Hook>,
}

impl RpcHandler for HookedHandler {
    fn call(&self, method: &str, params: &sw_proto::pyjson::PyDict) -> Result<sw_proto::pyjson::PyDict, sw_proto::pycompat::PyErr> {
        (self.hook)(method);
        self.inner.call(method, params)
    }
    fn request_stop(&self) {
        self.inner.request_stop();
    }
    fn handoff_stop(&self, params: &sw_proto::pyjson::PyDict) -> Result<sw_proto::pyjson::PyDict, sw_proto::pycompat::PyErr> {
        (self.hook)("daemon.handoff_stop");
        let result = self.inner.handoff_stop(params)?;
        // 授權完成、回應尚未寫出時取樣；避免把窗口內的副作用納入基準而漏驗。
        #[cfg(feature = "test-fakes")]
        if result.get("ok") == Some(&sw_proto::pyjson::PyValue::Bool(true)) {
            if let Some(hook) = &self.after_handoff_grant { hook(); }
        }
        Ok(result)
    }
    fn request_stop_after(&self, delay: std::time::Duration) {
        self.inner.request_stop_after(delay);
    }
    fn read_back_released(&self) {
        self.inner.read_back_released();
    }
}

impl Hooks {
    fn trace(&self, s: Stage) {
        if let Some(t) = &self.trace {
            t(s);
        }
    }
}

/// `EndpointShutdown` 的初始喚醒器（無事可做；端點 master 的 waker 由 `FlashEndpoint::start` 另登記）。
struct NoWake;

impl IoWaker for NoWake {
    fn wake(&self) {}
}

/// P8 Task 10：`/dev/ttyMCU` 端點的 RAII 保底。drop（RPC 綁定失敗、panic unwind）時取出端點，由
/// `FlashEndpoint::drop` 設停止旗標並 unlink（不等 thread）。正常停止序在步驟 2 先取出端點並有序 `FlashEndpoint::stop`
/// （join 2.0 s、未收斂列入 `incomplete`，P8 Task 12），之後 drop 本 guard 不再有事可做。
///
/// unlink 只看路徑：必須在釋放實例鎖之前 drop，否則可能刪到下一個 daemon 剛建立的同路徑 link（Python 亦於
/// `service.stop()` 內、`lock.release()` 之前 `_flash_endpoint.stop()`）。panic unwind 依宣告反序，本 guard 先於鎖釋放。
struct FlashGuard(Arc<FlashState>);

impl Drop for FlashGuard {
    fn drop(&mut self) {
        drop(self.0.take_endpoint());
    }
}

/// 結束前等記錄檔寫完的上限（issue 171）：磁碟停住時不拖住停止。
const LOG_FLUSH: Duration = Duration::from_secs(2);

/// 持有實例鎖（issue 171）：釋放前先停止輪替並等寫檔執行緒處理完已送出的記錄——釋放後另一個 daemon 可能
/// 立刻寫同一個記錄檔，本行程不得再改名。panic unwind 直接 drop 時同樣先停止輪替。
struct InstanceLockHold {
    guard: Option<Box<dyn InstanceLockGuard>>,
    log_sink: Option<Arc<FileSink>>,
    /// 0.5.3 D2：落地檔目錄；釋放實例鎖前先停止寫入並刪掉本 daemon 的落地檔（含提前結束的路徑）。
    spool: Option<Arc<sw_core::spool::Spool>>,
}

impl InstanceLockHold {
    fn release(mut self) {
        self.stop_spool();
        self.stop_rotation();
        if let Some(guard) = self.guard.take() {
            guard.release();
        }
    }

    fn stop_spool(&mut self) {
        if let Some(spool) = self.spool.take() {
            spool.shutdown();
        }
    }

    fn stop_rotation(&self) {
        if let Some(sink) = &self.log_sink {
            sink.forbid_rotation();
            let _ = sink.flush(LOG_FLUSH);
        }
    }
}

impl Drop for InstanceLockHold {
    fn drop(&mut self) {
        self.stop_spool();
        if self.guard.is_some() {
            self.stop_rotation();
        }
    }
}

/// 產品 panic hook（`serialwrapd` 入口安裝；F3 端到端測試安裝同一個函式）：只把訊息與位置寫到 stderr、不 exit，
/// 讓 framing／actor／reader 的 `catch_unwind` 能各自隔離。
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Box<dyn Any>".to_string()
        };
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        // issue 171：stderr 內容不變；記錄檔不轉述 panic 訊息本文（可能含任意資料，L6），只留執行緒與位置。
        daemon_log::line_with_file_text(
            daemon_log::Level::Error,
            &format!("serialwrapd: panic in thread '{name}' at {location}: {msg}"),
            &format!("serialwrapd: panic in thread '{name}' at {location}"),
        );
    }));
}

/// 產品入口：解析 argv、組裝 daemon、回傳 exit code（0／1／2／3）。未攔截 panic → 1（arch §6.1）。
pub fn run(argv: Vec<String>, platform: Platform) -> i32 {
    let hooks = Hooks {
        install_log: true,
        ..Hooks::default()
    };
    let rc = run_guarded(argv, platform, hooks);
    // 呼叫端隨即結束行程：先等記錄檔寫完。
    let _ = daemon_log::flush(LOG_FLUSH);
    rc
}

/// issue 171（L2／L3）：套用記錄等級、安裝 `<STATE_DIR>/serialwrapd.log` 並把 sw-pal 的警告行接到記錄器。
/// 安裝前已寫到 stderr 的警告補寫到記錄檔；無效等級記一筆 WARNING（不轉述原值）。
fn install_daemon_log(env: &EnvSnapshot, paths: &RuntimePaths, p: &Platform) -> Arc<FileSink> {
    let setting = daemon_log::parse_level(env.get(daemon_log::LEVEL_ENV));
    if let LevelSetting::Valid(level) = setting {
        daemon_log::set_level(level);
    }
    daemon_log::install_stderr_sink(Arc::new(StderrSink::new_os()));
    let sink = Arc::new(FileSink::new(
        daemon_log::log_path(Path::new(&paths.state_dir)),
        p.fs.clone(),
        p.clock.clone(),
    ));
    daemon_log::install_file_sink(sink.clone());
    let _ = sw_pal::diag::set_line_sink(pal_warn_line);
    for early in sw_pal::diag::take_early_lines() {
        sink.write_record(Level::Warning, &early);
    }
    if setting == LevelSetting::Invalid {
        dlog!(
            Level::Warning,
            "log_level_invalid",
            "env={} fallback=WARNING",
            daemon_log::LEVEL_ENV
        );
    }
    sink
}

/// sw-pal 警告行的出口（stderr 內容不變，記錄檔寫 `file_line`）。
fn pal_warn_line(line: &str, file_line: &str) {
    daemon_log::line_with_file_text(Level::Warning, line, file_line);
}

fn run_guarded(argv: Vec<String>, platform: Platform, hooks: Hooks) -> i32 {
    catch_unwind(AssertUnwindSafe(|| run_inner(argv, platform, &hooks))).unwrap_or(1)
}

fn run_inner(argv: Vec<String>, mut p: Platform, hooks: &Hooks) -> i32 {
    // 先以無 I/O 的路徑解析取得私有參數；分享模式不讀取既有 config。
    if argv.iter().skip(1).take_while(|s| s.as_str() != "--").any(|s| s == "--share-device" || s.starts_with("--share-device=")) {
        // 不讓一般程序繼承的非法 endpoint／目錄值干擾私有參數解析。
        let clean = EnvSnapshot::from_pairs(Vec::<(String, String)>::new());
        let base = match RuntimePaths::resolve(&clean, NativeTraits {
            default_endpoint_is_tcp: p.caps.native_backend == BackendKind::Win,
            path_flavor: flavor_of(&p.caps),
        }, &SysEnvHome(&*p.env)) { Ok(v) => v, Err(_) => return 2 };
        let mut share_seen = false;
        let parsed = parse_args_tracking_share(&argv, &base, help_width(&*p.env), &mut share_seen);
        if share_seen {
            let parsed = match parsed {
                Ok(v) => v, Err((HELP_EXIT, help)) => { print!("{help}"); return 0; }
                Err((code, msg)) => { eprint!("{msg}"); return code; }
            };
            let Some(root) = parsed.share_root else { eprintln!("{PROG}: --share-root 必填"); return 2; };
            if parsed.share_report_pipe.is_none() || parsed.share_generation.is_none() {
                eprintln!("{PROG}: 分享模式必須指定繼承 pipe 與世代"); return 2;
            }
            p.env = match crate::share_startup::ShareEnv::new(p.env.clone(), root) {
                Ok(v) => v, Err(msg) => { eprintln!("{PROG}: {msg}"); return 2; }
            };
        }
    }
    // main.rs 已在建立任何 thread 之前呼叫 p.signals.install()。
    let env = snapshot_of(&p.caps, p.env.vars());
    let mut paths = match resolve_paths(&p) {
        Ok(x) => x,
        Err(msg) => {
            eprint!("{msg}");
            return 1;
        }
    };
    let dirs = resolve_daemon_dirs(&env);
    let mut args = match parse_args_width(&argv, &paths, help_width(&*p.env)) {
        Ok(a) => a,
        Err((HELP_EXIT, help)) => {
            print!("{help}");
            return 0;
        }
        Err((code, err)) => {
            eprint!("{err}");
            return code;
        }
    };

    let (share_cancel, share_stopped) = crossbeam_channel::bounded::<()>(0);
    // 斷開唯一 sender 即廣播取消所有忙碌中的 open，不消耗單一停止訊息。
    let mut share_cancel = Some(share_cancel);
    let mut share_pipe = if args.share_device.is_some() {
        args.profile_dir = PathBuf::from(&paths.profile_dir);
        args.lock = PathBuf::from(&paths.lock_path);
        args.socket = "tcp://127.0.0.1:0".into();
        p.caps.flash_endpoint = false;
        p.caps.com0com_console = false;
        match sw_pal::share_pipe::SharePipe::inherited(args.share_report_pipe.unwrap()) {
            Ok(v) => Some(v), Err(_) => { eprintln!("{PROG}: 無效的繼承私有 pipe"); return 2; }
        }
    } else {
        if args.share_root.is_some() || args.share_report_pipe.is_some() || args.share_generation.is_some() {
            eprintln!("{PROG}: 私有分享參數須搭配 --share-device"); return 2;
        }
        None
    };

    if let Some(warning) = sw_pal::serial::serial_backend_env_warning(
        env.get("SERIALWRAP_SERIAL_BACKEND"),
        p.caps.native_backend,
    ) {
        sw_pal::diag::warn_line_with_file_text(
            &warning,
            sw_pal::serial::SERIAL_BACKEND_WARNING_FILE_TEXT,
        );
    }

    // SC-19：allowlist 判定必須最先執行——早於 ensure_runtime_dirs、profiles 載入與 lock（daemon.py:230-239，零副作用）（#46）。
    let Some(iso_defaults) = isolation_defaults(&*p.env, &p.caps) else {
        eprint!("{PROG}: 無法解析預設隔離路徑\n");
        return 1;
    };
    let config_path = config_read_path(&env, &paths, &p);
    let (cfg, cfg_error) = load_config_for_allowlist(&config_path, &*p.fs); // #47
    let allow = match &cfg_error {
        None => resolve_allowlist_with_caps(&*p.env, &p.caps, Some(&cfg), &iso_defaults),
        Some(err) => decide_on_unreadable_config(&*p.env, &p.caps, &iso_defaults, err),
    };
    if let Some(reason) = &allow.rejected_reason {
        eprint!("{PROG}: TEST_DEVICE_ALLOWLIST_REJECTED: {reason}\n"); // 未建目錄、未取鎖
        return 2;
    }
    let share_guard = if let Some(com) = &args.share_device {
        let (usb, warnings) = cfg.windows_exclude_usb();
        let warn = std::cell::RefCell::new(warnings);
        let excluded = cfg.windows_device_excludes(true, &|m| warn.borrow_mut().push(m));
        if cfg_error.is_some() || !crate::share_startup::validate_exclusion_types(&cfg) || !warn.borrow().is_empty() {
            eprintln!("{PROG}: {}", sw_pal::share_device::refused::SETTINGS); return 2;
        }
        let usb = usb.into_iter().map(|r| sw_pal::device_source::windows_usb::UsbExclusion { vid_pid: r.vid_pid, serial: r.serial, location: r.location }).collect();
        // supervisor 核准的裝置；讀不到內容等同無法核對。
        let guard = sw_pal::share_device::chosen_in(args.share_root.as_deref().unwrap_or(Path::new("")))
            .and_then(|chosen| sw_pal::share_device::ShareDevice::expecting(com, p.registry.clone(), excluded, usb, chosen));
        let guard = match guard {
            Ok(v) => v, Err(e) => { eprintln!("{PROG}: {}", e.py_message); return 2; }
        };
        p.serial = Arc::new(sw_pal::share_device::ShareSerial::new(p.serial.clone(), guard.clone(), p.clock.clone(), share_stopped));
        Some(guard)
    } else { None };
    paths.wal_dir = resolve_wal_dir(
        &env,
        flavor_of(&p.caps),
        &SysEnvHome(&*p.env),
        &paths.state_dir,
        &config_path,
        &cfg,
    );
    if let Some(wal_dir) =
        sw_pal::path_norm::absolute_path_from_cwd(&paths.wal_dir, p.caps.path_flavor)
    {
        paths.wal_dir = wal_dir;
    }

    if let Err((role, e)) = ensure_runtime_dirs(&paths, &dirs, &*p.fs) {
        // issue 171（L3）：允許清單已通過，盡力把失敗原因留在記錄檔；STATE_DIR 本身建不出來時只寫 stderr。
        if hooks.install_log && p.fs.mkdirs(Path::new(&paths.state_dir)).is_ok() {
            let _ = install_daemon_log(&env, &paths, &p);
        }
        startup_error_redacted(
            &e.py_message,
            &format!("{PROG}: 執行期目錄建立失敗（{role}）：{}", e.py_message),
        );
        return 1;
    }
    // issue 171：之後的 stderr 訊息另寫一份到記錄檔（參數與 allowlist 錯誤在此之前結束，只寫 stderr：SC-19 零副作用）。
    let log_sink = hooks
        .install_log
        .then(|| install_daemon_log(&env, &paths, &p));
    let supervision = match cfg.mode() {
        Some(YValue::Str(mode)) if !mode.is_empty() => mode.as_str(),
        _ => "on-demand",
    };
    dlog!(
        Level::Info,
        "daemon_start",
        "pid={} version={} supervision={}",
        std::process::id(),
        Code(sw_proto::version::version()),
        Code(supervision)
    );
    let profile_fs = DaemonProfileFs {
        fs: &*p.fs,
        flavor: flavor_of(&p.caps),
        env: &env,
        home: SysEnvHome(&*p.env),
    };
    let profile_source = Arc::new(ProfileDirectory {
        dir: args.profile_dir.to_string_lossy().into_owned(), fs: p.fs.clone(), env: p.env.clone(),
        flavor: flavor_of(&p.caps), windows: p.caps.native_device == DeviceBackendKind::Win,
        share: args.share_device.clone().zip(args.share_root.clone()),
    });
    let mut load = match load_profiles(&args.profile_dir.to_string_lossy(), &profile_fs) {
        Ok(l) => l,
        Err(e) => {
            let e = RedactedError::from(e);
            startup_error_redacted(
                &e.text,
                &format!("{PROG}: profile 載入失敗：{}", e.file_text),
            );
            return 1;
        }
    };
    let initial_candidate = if profile_fs.is_dir(&profile_source.dir) {
        match profile_source.read_snapshot(true) {
            Ok(c) => Some(c),
            Err(e) => {
                startup_error_redacted(&format!("{PROG}: profile 載入失敗：{}：{}", e.file, e.reason),
                    &format!("{PROG}: profile 載入失敗：{}（讀取或驗證錯誤）", e.file));
                return 1;
            }
        }
    } else { None };
    if adopt_initial_candidate(&mut load, initial_candidate.as_ref()) {
        daemon_log::line(Level::Warning, &format!("{PROG}: no profiles loaded"));
    }
    if let Some((com, root)) = &profile_source.share {
        if crate::share_startup::validate_profiles(&load, com, root).is_err() {
            eprintln!("{PROG}: {}", sw_pal::share_device::refused::PROFILE); return 2;
        }
    }
    if let Err(e) = check_backend_env(&*p.env, &p.caps, "SERIALWRAP_DEVICE_BACKEND") {
        backend_env_error(&e);
        return 1;
    }
    if p.caps.native_device == DeviceBackendKind::Win {
        inject_windows_passthrough(&mut load.templates);
    }
    let ep = match sw_proto::endpoint::parse_endpoint(&args.socket) {
        Ok(e) => to_endpoint_spec(&e),
        Err(e) => {
            startup_error_redacted(
                &format!("{PROG}: {}", e.0),
                &format!(
                    "{PROG}: invalid RPC endpoint（--socket 或 SERIALWRAP_ENDPOINT）"
                ),
            );
            return 1;
        }
    };
    if let Err(e) = check_backend_env(&*p.env, &p.caps, "SERIALWRAP_LOCK_BACKEND") {
        backend_env_error(&e);
        return 1;
    }
    let mut lock = match p.instance_lock.acquire(&args.lock, &ep) {
        Ok(g) => InstanceLockHold {
            guard: Some(g),
            log_sink: log_sink.clone(),
            spool: None,
        },
        Err(InstanceLockError::AlreadyRunning) => {
            startup_error(&format!("{PROG}: DAEMON_ALREADY_RUNNING"));
            return 2;
        }
        Err(InstanceLockError::SocketUnavailable) => {
            startup_error(&format!("{PROG}: SOCKET_UNAVAILABLE"));
            return 2;
        }
        Err(InstanceLockError::Io(e)) => {
            startup_error(&e.py_message);
            return 1;
        }
    };
    // 取得實例鎖後才允許輪替記錄檔（鎖前另一個 daemon 可能正在寫同一檔）。
    if let Some(sink) = &log_sink {
        sink.allow_rotation();
    }
    dlog!(Level::Info, "daemon_lock", "lock={}", Q(&args.lock.to_string_lossy()));

    // logging：WARNING 一律以 `%(message)s` 寫 stderr（GAP-G-01）。
    let warn: Arc<dyn Fn(String) + Send + Sync> =
        Arc::new(|m: String| daemon_log::line(Level::Warning, &m));
    let state_path = PathBuf::from(&paths.state_dir).join("state.json");
    let warn_state = |m: &str| daemon_log::line(Level::Warning, m);
    let loaded = match load_state_with_warn(&state_path, &*p.fs, &warn_state) {
        Ok((s, _backup)) => s,
        Err(e) => {
            let text = e.stderr_text();
            daemon_log::fatal(&text, &text);
            lock.release();
            return e.exit_code();
        }
    };
    let wal = Arc::new(WalWriter::open(
        WalConfig {
            dir: PathBuf::from(&paths.wal_dir),
            rotate_bytes: sw_proto::constants::DEFAULT_WAL_ROTATE_BYTES,
        },
        p.wal_fs.clone(),
        p.clock.clone(),
    ));
    #[cfg(feature = "test-fakes")]
    if let Err(reason) = append_t13_staging_wal_record(&*p.env, &*p.fs, &wal, &allow) {
        startup_error(&format!("{PROG}: T13 staging WAL 記錄失敗：{reason}"));
        let _ = wal.shutdown();
        lock.release();
        return 1;
    }
    let registry = CommandRegistry::new();
    let explicit_targets = load.profiles.len();
    let stage0 = Arc::new(Stage0Hooks {
        kill: p
            .env
            .var(test_hook_env_name(ENV_TEST_KILL_AFTER_SAVE))
            .is_some_and(|v| py_strip(&v) == "1"),
        pause_dir: p
            .env
            .var(test_hook_env_name(ENV_TEST_PAUSE_BEFORE_RELEASE_SAVE))
            .map(|v| py_strip(&v).to_string())
            .filter(|v| !v.is_empty()),
        isolation: isolation_reason(&*p.env, &p.caps, &iso_defaults),
        warn: warn.clone(),
        pid: p.env.pid(),
        fs: p.fs.clone(),
        before_release: hooks.before_release_commit.clone(),
        after_release: hooks.after_release_commit.clone(),
    });
    // issue 435 D5：沿用這一次初次掃描，在 RELEASED 列實體化前提供別名；rank、update 與 watcher baseline 共用它。
    let scan_warnings = std::cell::RefCell::new(Vec::new());
    let (usb_rules, usb_warnings) = cfg.windows_exclude_usb();
    for message in usb_warnings { warn(format!("WARNING: {message}")); }
    let mut src = (p.devices)(DeviceSelection {
        by_id_dir: PathBuf::from(&dirs.by_id_dir),
        by_path_dir: PathBuf::from(&dirs.by_path_dir),
        exclude_coms: cfg.windows_device_excludes(p.caps.com0com_console,
            &|m: String| scan_warnings.borrow_mut().push(m)),
        exclude_usb: usb_rules.into_iter().map(|r| sw_pal::device_source::windows_usb::UsbExclusion {
            vid_pid: r.vid_pid, serial: r.serial, location: r.location,
        }).collect(),
        test_allowlist: allow.enabled.then(|| allow.coms.clone()),
    });
    if let Some(guard) = &share_guard {
        src = Box::new(sw_pal::share_device::ShareSource { inner: src, guard: guard.clone() });
    }
    hooks.trace(Stage::InitialScan);
    let initial = DeviceWatcher::initial_scan(&mut *src).unwrap_or_default(); // DF-14：先掃描
    let console_ports = cfg.windows_console_ports(match &ep { EndpointSpec::Tcp { port, .. } => Some(*port), _ => None });
    for message in &console_ports.warnings { warn(message.clone()); }
    let manager = SessionManager::new_with_initial_devices(ManagerDeps {
        serial: p.serial.clone(),
        uart_excl: p.uart_excl.clone(),
        console: p.console.clone(),
        console_ports,
        windows_serial_console: if p.caps.com0com_console {
            cfg.windows_serial_console().and_then(Result::ok)
        } else {
            None
        },
        caps: p.caps,
        wal: wal.clone(),
        registry: registry.clone(),
        state: StateStore::spawn(state_path, p.fs.clone()),
        loaded,
        load,
        clock: p.clock.clone(),
        env: p.env.clone(),
        fs: p.fs.clone(),
        warn: warn.clone(),
        device_dirs: sw_core::device_declaration::DeviceDirs::from(&dirs),
        // BC-34 Y7／Y12d：Y7 WARNING 延到下方 `update_devices` 依同一份初次掃描分類。
        defer_override_warnings_to_first_scan: true,
    }, &initial);
    let initial_candidate = initial_candidate.unwrap_or_else(|| sw_core::profile_catalog::ProfileCandidate {
        load: manager.profile_catalog().load.clone(), refs: Vec::new(),
    });
    manager.set_profile_source(profile_source, initial_candidate);
    if let Some(hook) = &hooks.on_manager {
        hook(manager.clone());
    }
    if let Some(msg) = manager.startup_error() {
        // Python `SessionManager.__init__` 的 `_save_state` 拋出未捕捉例外（孤立 surrogate 的 UnicodeEncodeError）：
        // 尚未 attach、state.json 不動、rc 1（審查 47c7b25 #1）。
        let text = format!("{}\n{msg}\n", sw_core::state_store::PY_TRACEBACK_HEAD);
        daemon_log::fatal(&text, &text);
        drop(share_cancel.take());
        manager.begin_shutdown();
        let _ = manager.shutdown(DRAIN_BUDGET);
        let _ = wal.shutdown();
        lock.release();
        return 1;
    }
    // 0.5.3 D2：background capture 與大量命令輸出的落地檔目錄（[`spool_parent`] 之下的 `spool`）。在實例鎖與啟動存檔之後、
    // 任何 attach 之前開啟；取得目錄鎖後先清掉前一次留下的落地檔。不可用時（替身平台、另一個 daemon 持有目錄鎖、
    // 目錄不安全）全部留在記憶體，同修正前。
    if p.fs.spools_to_disk() {
        let parent = spool_parent(Path::new(&paths.state_dir), Path::new(&paths.wal_dir));
        let _ = p.fs.mkdirs(&parent);
        let spool_fs = sw_pal::spool_fs::native();
        if let Some(spool) =
            sw_core::spool::Spool::open(&*spool_fs, &sw_core::spool::spool_dir_for(&parent), warn.clone())
        {
            registry.set_spool(spool.clone());
            manager.set_capture_spool(spool.clone());
            lock.spool = Some(spool);
        }
    }
    // `SessionManager::new` 已完成建構子尾端的啟動存檔（Python `_save_state()`，其內呼叫一次 kill 鉤子(False)）。
    stage0.kill_after_save(false);
    manager.set_persist_observer(stage0);
    if let Err(e) = check_backend_env(&*p.env, &p.caps, "SERIALWRAP_RPC_BACKEND") {
        // Python `_build_server` 於 service 建構後、`service.start()` 前拋出：尚未 attach。
        backend_env_error(&e);
        drop(share_cancel.take());
        manager.begin_shutdown();
        let _ = manager.shutdown(DRAIN_BUDGET);
        let _ = wal.shutdown();
        lock.release();
        return 1;
    }

    // P8 Task 10：flash 認線協調者（Python `SerialwrapService.__init__` 的 `add_rx_observer(self._flash_rx_observer)`）。
    // RX observer 於 bridge 建立時取快照，必須在 bootstrap attach 之前建立；順序先於 Event Engine 的 observer（同 Python）。
    let flash_coord = FlashCoordinator::new(
        manager.clone(),
        Arc::new(McuPatternRegistry::default_registry()),
        p.clock.clone(),
        p.uart_excl.clone(),
        p.console.clone(),
        EndpointShutdown::new(Arc::new(NoWake)),
    );

    // P7 Task 16-wire：Event Engine（Python `SerialwrapService.__init__`／`start`）：engine.start → 註冊 RX observer →
    // initial scan／bootstrap（engine 先於 bootstrap attach，parity #121）。
    let p = Arc::new(p);
    let engine = EventEngine::new(EngineDeps {
        events_dir: PathBuf::from(&dirs.events_dir),
        runtime_dir: PathBuf::from(&dirs.events_runtime_dir),
        log_path: PathBuf::from(&dirs.events_log_path),
        bridge: manager.clone(),
        queue_max: ENGINE_QUEUE_MAX,
        per_daemon_max: ENGINE_PER_DAEMON_MAX,
        platform: p.clone(),
        warn: warn.clone(),
    })
    .map_err(|e| e.py_message)
    .and_then(|e| {
        let e = Arc::new(e);
        e.start().map(|()| e).map_err(|err| err.message)
    });
    let engine = match engine {
        Ok(e) => e,
        Err(msg) => {
            startup_error(&msg);
            drop(share_cancel.take());
            manager.begin_shutdown();
            let _ = manager.shutdown(DRAIN_BUDGET);
            let _ = wal.shutdown();
            lock.release();
            return 1;
        }
    };
    manager.add_rx_observer(engine.clone());

    // issue 435：只提前計算排除清單；診斷仍在原本進入初掃的成功啟動階段發布。
    for message in scan_warnings.into_inner() {
        warn(message);
    }
    hooks.trace(Stage::Rank);
    // BC-34 Y12：以掃描結果（含別名）排序，YAML target 經別名宣告的板不占動態 COM。
    manager.prepare_dynamic_rank_devices(&initial);
    hooks.trace(Stage::UpdateDevices);
    manager.update_devices(&initial);
    hooks.trace(Stage::BootstrapAttach);
    manager.bootstrap_attach(); // P1 DF-14：bootstrap 在 watcher.start 之前
    hooks.trace(Stage::WatcherStart);
    let watcher = DeviceWatcher::start_with_maintenance(src, WATCHER_POLL, manager.watcher_sender(), p.clock.clone(), initial, Some(manager.watcher_maintenance()));
    let code_identity = load_code_identity(&p, &env, &paths);
    // P8 Task 10：bootstrap attach 與 watcher 啟動之後才開 `/dev/ttyMCU`（Python `service.start()` 尾端
    // `_flash_endpoint.start()`）；`caps.flash_endpoint=false` 回 `Ok(None)`。start 失敗（PTY／raw／link）→ exit 1
    // （Python 例外穿出 `asyncio.run`；finally 照常停 service、釋放鎖）。
    let flash = match FlashEndpoint::start(&p, Path::new(&paths.ttymcu_path), flash_coord.clone(), ENDPOINT_GRACE) {
        Ok(endpoint) => FlashGuard(FlashState::new(flash_coord.clone(), endpoint)),
        Err(e) => {
            startup_error(&format!(
                "{PROG}: /dev/ttyMCU 端點啟動失敗（{}）: {}",
                paths.ttymcu_path, e.py_message
            ));
            drop(share_cancel.take());
            manager.begin_shutdown();
            watcher.stop();
            engine.close_intake();
            let _ = manager.shutdown(DRAIN_BUDGET);
            engine.stop(std::time::Instant::now());
            let _ = wal.shutdown();
            lock.release();
            return 1;
        }
    };
    let svc = Arc::new(Service::new(ServiceDeps {
        manager: manager.clone(),
        wal: wal.clone(),
        registry: registry.clone(),
        procs: p.procs.clone(),
        version: sw_proto::version::version().to_string(),
        code_fingerprint: code_identity.code_fingerprint,
        code_path: code_identity.code_path,
        started_at: manager.now_iso(),
        explicit_target_count: explicit_targets,
        test_device_allowlist: allow.enabled.then(|| allow.clone()),
        pid: p.env.pid(),
    }));
    svc.attach_engine(engine.clone());
    svc.attach_flash(flash.0.clone());
    // P8 Task 14：flash sync-probe 與 RPC 分派共用 Service 的 admission 邊界（T9 裁決：sync-probe 的 ticket 屬本 Task）。
    flash_coord.set_admission(svc.admission().clone());
    // J8：正式 endpoint 先保留，避免 Windows 通知的臨時埠占用指定 RPC 埠。
    let (stop_accept, listener) = match p.rpc_listen.bind(&ep, &listen_options(&*p.env)).and_then(|listener| {
        match RpcStopAccept::try_new() {
            Ok(stop) => Ok((stop, listener)),
            Err(error) => { listener.close(); Err(error) }
        }
    }) {
        Ok(pair) => pair,
        Err(e) => {
            startup_error(&rpc_bind_error_with_windows_hint(
                &e.py_message,
                &ep,
                p.caps.native_backend,
            ));
            drop(share_cancel.take());
            manager.begin_shutdown();
            watcher.stop();
            engine.close_intake();
            let _ = manager.shutdown(DRAIN_BUDGET);
            engine.stop(std::time::Instant::now());
            let _ = wal.shutdown();
            drop(flash); // RAII：釋放實例鎖之前移除端點 link
            lock.release();
            return 1;
        }
    };
    let mut report_failed = false;
    if let Some(mut pipe) = share_pipe.take() {
        let endpoint = match listener.bound_endpoint() {
            Some(EndpointSpec::Tcp { host, port }) if host == "127.0.0.1" && port != 0 => format!("tcp://{host}:{port}"),
            _ => String::new(),
        };
        report_failed = endpoint.is_empty() || pipe.report(&endpoint, args.share_generation.as_deref().unwrap()).is_err();
        args.socket = endpoint;
    }
    let (stop_tx, stop_rx) = crossbeam_channel::bounded(1);
    if let Some(guard) = &share_guard { guard.stop_on_invalidation(stop_tx.clone()); }
    let service_handler = ServiceHandler::new(svc.clone(), stop_tx, stop_accept.clone());
    #[cfg(feature = "test-fakes")]
    let service_handler = service_handler.with_before_handoff_stop_accept(hooks.before_handoff_stop_accept.clone());
    let service_handler: Arc<dyn RpcHandler> = Arc::new(service_handler);
    #[cfg(not(feature = "test-fakes"))]
    let grant_hook_enabled = false;
    #[cfg(feature = "test-fakes")]
    let grant_hook_enabled = hooks.after_handoff_grant.is_some();
    let handler: Arc<dyn RpcHandler> = if hooks.rpc_call.is_some() || grant_hook_enabled {
        Arc::new(HookedHandler {
            inner: service_handler,
            hook: hooks.rpc_call.clone().unwrap_or_else(|| Arc::new(|_| {})),
            #[cfg(feature = "test-fakes")]
            after_handoff_grant: hooks.after_handoff_grant.clone(),
        })
    } else {
        service_handler
    };
    let server = RpcServer::start_with_stop_accept(listener, handler, stop_accept);
    hooks.trace(Stage::Bound);
    dlog!(Level::Info, "daemon_listening", "endpoint={}", Q(&args.socket));
    if args.share_device.is_none() { write_endpoint(&env, &paths, &p, &args.socket); }
    hooks.trace(Stage::EndpointWritten);

    // 只等第一次停止要求；之後的 SIGTERM／SIGINT 由 PAL 只記 log（P8 Task 12），`daemon.stop` 已無 listener 可達。
    if !report_failed { p.signals.wait_stop(stop_rx); }
    dlog!(Level::Info, "daemon_stopping");

    // P8 Task 12 停止序（arch §6.1 的 1～7）：任一步逾時或失敗都不跳過後續步驟，只累積到 `incomplete`。
    let mut incomplete: Vec<String> = Vec::new();
    if report_failed { incomplete.push("分享 endpoint 回報失敗".into()); }
    drop(share_cancel.take());
    svc.set_running(false);
    // P8 Task 14：admission 凍結（Python `service.stop()` 的 `admission.freeze()`）：停止序開始後新操作一律 handoff_frozen；
    // 之後交接回滾不得撤銷此凍結。
    svc.shutdown_freeze();
    #[cfg(feature = "test-fakes")]
    if let Some(hook) = &hooks.before_server_stop_accept {
        hook();
    }
    server.stop_accept(); // 1 只停 accept，不等進行中的 handler（避免 600 s file.push 卡死停止序）
    hooks.trace(Stage::ServerStopAccept);
    let before: HashMap<String, Option<String>> = registry.error_codes().into_iter().collect();
    manager.begin_shutdown(); // 1a stopping gate（R1-F2）：之後熱插／bootstrap／recover／SC-32 延後 reconcile 不再 open
    let flush_at = manager.now_iso();
    for sid in manager.session_ids() {
        registry.flush_session(&sid, "FLUSHED_BY_SHUTDOWN", &flush_at);
    }
    hooks.trace(Stage::ShutdownGate);
    watcher.stop(); // 1b 停 watcher；channel 殘留的 Delta 由 1a gate 丟棄
    hooks.trace(Stage::WatcherStopped);
    engine.close_intake(); // 1c 停止受理事件：matcher 停、dispatcher 不再 spawn；已在跑的 handler 與 3～5 並行
    hooks.trace(Stage::EngineIntakeClosed);
    // 2 `/dev/ttyMCU` 端點：設 EndpointShutdown＋喚醒本次 FlashRunCancel，join 2.0 s，unlink（drain 之前，避免 pump
    // 與 drain 同時持有 fence）。無端點（Windows／caps.flash_endpoint=false）視為已收斂。
    let receipt = flash.0.take_endpoint().map(FlashEndpoint::stop);
    let (flash_joined, flash_unlinked) = receipt.as_ref().map_or((true, true), |r| (r.joined, r.unlinked));
    hooks.trace(Stage::FlashStopped {
        joined: flash_joined,
        unlinked: flash_unlinked,
    });
    if let Some(r) = receipt.filter(|r| !r.joined || !r.unlinked) {
        incomplete.push(format!("flash endpoint stop incomplete: {}", r.stalled_threads.join(",")));
    }
    // 3 所有 session Phase 1（1a 已凍結 fence，此處再次設定；RunCancel、取消進行中的檔案傳輸、排隊命令 FLUSHED_BY_SHUTDOWN）。
    // 1a 的行收尾耗時自步驟 3～5 與 5a 共用的 5 s 預算扣除。
    let drain_deadline = Instant::now() + DRAIN_BUDGET.saturating_sub(manager.shutdown_line_settle_spent());
    let drain = manager.shutdown_phase1(drain_deadline);
    hooks.trace(Stage::DrainPhase1);
    // 4 join handler（剩餘預算）：被取消的 handler 寫完回應後結束；逾時者列出 method，不再等待。
    let pending = server.join_handlers(drain_deadline);
    hooks.trace(Stage::HandlersJoined {
        pending: pending.clone(),
    });
    if !pending.is_empty() {
        daemon_log::line(
            Level::Error,
            &format!("serialwrapd: 停止時 RPC handler 未收斂，不再等待：{}", pending.join(",")),
        );
        incomplete.push(format!("rpc handlers did not converge: {}", pending.join(",")));
    }
    // 5 Phase 2 回條（含在途 attach）。
    let drained = manager.shutdown_phase2(drain);
    let stalled: Vec<String> = drained.iter().filter(|(_, ok)| !ok).map(|(s, _)| s.clone()).collect();
    hooks.trace(Stage::DrainPhase2 {
        stalled: stalled.clone(),
        drained: drained.clone(),
    });
    // 5 收尾：Python `service.stop()` 於 drain 後對每個 session `unregister_session(sid, "FLUSHED_BY_SHUTDOWN")`，
    // 終結 Phase 1 之後才登錄、仍為 accepted 的命令。
    let now_iso = manager.now_iso();
    for sid in manager.session_ids() {
        registry.flush_session(&sid, "FLUSHED_BY_SHUTDOWN", &now_iso);
    }
    let flushed: Vec<(String, String)> = registry
        .error_codes()
        .into_iter()
        .filter_map(|(cmd_id, code)| {
            let code = code?;
            let newly = before.get(&cmd_id).is_none_or(|c| c.as_deref() != Some(code.as_str()));
            (code == "FLUSHED_BY_SHUTDOWN" && newly).then_some((cmd_id, code))
        })
        .collect();
    hooks.trace(Stage::SessionsDrained {
        flushed,
        stalled: stalled.clone(),
    });
    if !stalled.is_empty() {
        // Python `service.stop()` 的 ERROR 文字（非優雅停止）。
        daemon_log::line(
            Level::Error,
            &format!(
                "serialwrapd: 有序關機逾時，未收斂項目={}（非優雅停止，SC-11 不計 PASS）",
                stalled.join(",")
            ),
        );
        incomplete.push(format!("drain stalled: {}", stalled.join(",")));
    }
    // 5a event handler 收斂：與 3～5 共用期限，逾時終止整個 process group／Job；必在 WAL close 前返回。
    let report = engine.stop(drain_deadline);
    hooks.trace(Stage::EngineStopped {
        unreaped: report.unreaped.clone(),
    });
    if !report.unreaped.is_empty() {
        incomplete.push(format!(
            "event handlers not reaped: {}",
            report.unreaped.join(",")
        ));
    }
    let wal_result = wal.shutdown(); // 6 WAL flush＋sync＋close
    hooks.trace(Stage::WalShutdown { ok: wal_result.is_ok() });
    if let Err(e) = wal_result {
        incomplete.push(format!("WAL sync failed: {}", e.py_message));
    }
    drop(flash); // 端點已於步驟 2 取出；guard 只剩 RAII 保底，須先於釋放實例鎖
    lock.release(); // 7
    hooks.trace(Stage::LockReleased);
    let rc = if incomplete.is_empty() {
        0
    } else {
        daemon_log::line(
            Level::Error,
            &format!("{PROG}: shutdown incomplete: {}", incomplete.join("; ")),
        );
        1
    };
    dlog!(Level::Info, "daemon_stop", "rc={rc}");
    rc
}

/// `_write_config_endpoint(endpoint)`：重新讀取 SC-09 讀取目標、更新 `socket_path`、寫入 SC-09 寫入目標
/// （mkdir parents、`yaml.safe_dump` 等價、非原子 KEEP）；失敗只寫 stderr（非致命）。
fn write_endpoint(env: &EnvSnapshot, paths: &RuntimePaths, p: &Platform, endpoint: &str) {
    let home = SysEnvHome(&*p.env);
    let read_path = config_read_path(env, paths, p);
    let write_path = config_write_path(env, paths, flavor_of(&p.caps), &home);
    let result = (|| -> Result<(), RedactedError> {
        let rp = Path::new(&read_path);
        let mut cfg = if p.fs.exists(rp) {
            let bytes = p.fs.read(rp).map_err(|e| os_error_text(&e, &read_path))?;
            let text = decode_utf8_strict(&bytes).map_err(|e| e.to_string())?;
            RuntimeConfig::from_text(Some(&text))?
        } else {
            RuntimeConfig::from_text(None)?
        };
        let flavor = flavor_of(&p.caps);
        // system fallback 複製成 user config 時固化路徑；複製後的相對設定由目前 config 路徑解析。
        if read_path != write_path {
            let raw_wal_dir = match cfg.wal_dir() {
                Some(YValue::Str(raw)) => Some(raw.clone()),
                _ => None,
            };
            if let Some(raw) = raw_wal_dir {
                let copied_wal_dir = system_config_copy_wal_dir(
                    &raw,
                    &read_path,
                    flavor,
                    env,
                    &home,
                    |path| sw_pal::path_norm::absolute_path_from_cwd(path, p.caps.path_flavor),
                )?;
                if let Some(resolved) = copied_wal_dir {
                    cfg.set_wal_dir(&resolved);
                }
            }
        }
        let wp = PathBuf::from(&write_path);
        if rp == wp.as_path()
            && matches!(
                cfg.socket_path(),
                Some(sw_proto::yaml11::YValue::Str(current)) if current == endpoint
            )
        {
            return Ok(());
        }
        cfg.set_socket(endpoint);
        if let Some(parent) = wp.parent().filter(|d| !d.as_os_str().is_empty()) {
            p.fs.mkdirs(parent)
                .map_err(|e| os_error_text(&e, &parent.to_string_lossy()))?;
        }
        let text = cfg.to_yaml().replace('\n', p.caps.text_newline);
        p.fs.write_file(&wp, text.as_bytes()).map_err(|e| os_error_text(&e, &write_path))?;
        Ok(())
    })();
    if let Err(e) = result {
        let head = format!("{PROG}: 寫入 config.yaml endpoint 失敗（非致命）: ");
        daemon_log::line_with_file_text(
            Level::Warning,
            &format!("{head}{}", e.text),
            &format!("{head}{}", e.file_text),
        );
    }
}

/// 落地檔目錄的上層：WAL 在預設位置（`<state_dir>/wal`）時為 state 目錄；WAL 改放別處（例如加密磁碟）時跟著 WAL 目錄。
/// 落地檔的內容和 WAL 同源，不得因此多寫到 WAL 所在以外的磁碟。
fn spool_parent(state_dir: &Path, wal_dir: &Path) -> PathBuf {
    if wal_dir == state_dir.join("wal") {
        state_dir.to_path_buf()
    } else {
        wal_dir.to_path_buf()
    }
}

/// 解析 system fallback 複本中的 `wal_dir`；複本建立後不再追溯來源 config。
fn system_config_copy_wal_dir(
    raw: &str,
    config_path: &str,
    flavor: PathFlavor,
    env: &EnvSnapshot,
    home: &dyn HomeLookup,
    absolute_path_from_cwd: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    let expanded = pypath::expanduser(flavor, raw, env, home);
    if py_strip(raw).is_empty() || (pypath::isabs(flavor, raw) && !raw.contains('~')) {
        return Ok(None);
    }

    let resolved = if pypath::isabs(flavor, &expanded) {
        expanded
    } else {
        let absolute_config_path = absolute_path_from_cwd(config_path)
            .ok_or_else(|| format!("無法解析 system config 的絕對路徑：{config_path}"))?;
        let config_dir = pypath::dirname(flavor, &absolute_config_path);
        pypath::join(flavor, &config_dir, &[&expanded])
    };
    if pypath::isabs(flavor, &resolved) {
        return Ok(Some(resolved));
    }

    let absolute = absolute_path_from_cwd(&resolved)
        .ok_or_else(|| format!("無法解析複製後 wal_dir 的絕對路徑：{resolved}"))?;
    if !pypath::isabs(flavor, &absolute) {
        return Err(format!("複製後 wal_dir 仍不是絕對路徑：{absolute}"));
    }
    Ok(Some(absolute))
}

// ---------------------------------------------------------------------------
// test-fakes：in-process 執行與觀測
// ---------------------------------------------------------------------------

/// 啟動／停機順序的觀測事件（僅 `test-fakes` 編譯；產品不產生副作用）。
///
/// 計畫原列的變體表缺 `ShutdownGate`，但 `sigterm_graceful_exit_0_and_flushes_queue` 的停機序列斷言需要它
/// （stopping gate 先於 watcher 停止，R1-F2），故於此補上。
///
/// P8 Task 12：停止序（arch §6.1 的 1～7）每一步各對應一個事件，[`TraceEvent::shutdown_step`] 回計畫的步驟名。
#[cfg(feature = "test-fakes")]
#[derive(Debug, Clone, PartialEq)]
pub enum TraceEvent {
    InitialScan,
    Rank,
    UpdateDevices,
    BootstrapAttach,
    WatcherStart,
    Bound,
    EndpointWritten,
    /// 1 `server.stop_accept`：只停 accept，不等進行中的 handler。
    ServerStopAccept,
    /// 1a `manager.begin_shutdown`（stopping gate）。
    ShutdownGate,
    /// 1b `watcher.stop`。
    WatcherStopped,
    /// 1c `engine.close_intake`。
    EngineIntakeClosed,
    /// 2 `flash.stop`（`EndpointStopReceipt` 的 `joined`／`unlinked`；無端點時兩者皆 true）。
    FlashStopped { joined: bool, unlinked: bool },
    /// 3 `drain.phase1`：全部 session 已送出 Shutdown 並越過 Phase 1。
    DrainPhase1,
    /// 4 `server.join_handlers`：逾時仍在執行的 method（收斂時為空）。
    HandlersJoined { pending: Vec<String> },
    /// 5 `drain.phase2`：未回條的 drain 目標，與完整回條集合（`(drain 目標, 是否收斂)`，含在途 attach 的
    /// `attach:<by_id>`）。
    DrainPhase2 { stalled: Vec<String>, drained: Vec<(String, bool)> },
    /// 5 `flush_shutdown`：本次停機新增的 `FLUSHED_BY_SHUTDOWN` 命令與未回條目標。
    SessionsDrained { flushed: Vec<(String, String)>, stalled: Vec<String> },
    /// 5a `engine.stop`：未回收的 event handler（rule id）。
    EngineStopped { unreaped: Vec<String> },
    /// 6 `wal.sync_close`。
    WalShutdown { ok: bool },
    /// 7 `lock.release`。
    LockReleased,
}

#[cfg(feature = "test-fakes")]
impl TraceEvent {
    /// 停止序事件 → 計畫 Task 12 的步驟名（啟動序事件回 `None`）。
    pub fn shutdown_step(&self) -> Option<&'static str> {
        Some(match self {
            TraceEvent::ServerStopAccept => "server.stop_accept",
            TraceEvent::ShutdownGate => "manager.begin_shutdown",
            TraceEvent::WatcherStopped => "watcher.stop",
            TraceEvent::EngineIntakeClosed => "engine.close_intake",
            TraceEvent::FlashStopped { .. } => "flash.stop",
            TraceEvent::DrainPhase1 => "drain.phase1",
            TraceEvent::HandlersJoined { .. } => "server.join_handlers",
            TraceEvent::DrainPhase2 { .. } => "drain.phase2",
            TraceEvent::SessionsDrained { .. } => "flush_shutdown",
            TraceEvent::EngineStopped { .. } => "engine.stop",
            TraceEvent::WalShutdown { .. } => "wal.sync_close",
            TraceEvent::LockReleased => "lock.release",
            TraceEvent::InitialScan
            | TraceEvent::Rank
            | TraceEvent::UpdateDevices
            | TraceEvent::BootstrapAttach
            | TraceEvent::WatcherStart
            | TraceEvent::Bound
            | TraceEvent::EndpointWritten => return None,
        })
    }
}

#[cfg(feature = "test-fakes")]
impl From<Stage> for TraceEvent {
    fn from(s: Stage) -> TraceEvent {
        match s {
            Stage::InitialScan => TraceEvent::InitialScan,
            Stage::Rank => TraceEvent::Rank,
            Stage::UpdateDevices => TraceEvent::UpdateDevices,
            Stage::BootstrapAttach => TraceEvent::BootstrapAttach,
            Stage::WatcherStart => TraceEvent::WatcherStart,
            Stage::Bound => TraceEvent::Bound,
            Stage::EndpointWritten => TraceEvent::EndpointWritten,
            Stage::ServerStopAccept => TraceEvent::ServerStopAccept,
            Stage::ShutdownGate => TraceEvent::ShutdownGate,
            Stage::WatcherStopped => TraceEvent::WatcherStopped,
            Stage::EngineIntakeClosed => TraceEvent::EngineIntakeClosed,
            Stage::FlashStopped { joined, unlinked } => TraceEvent::FlashStopped { joined, unlinked },
            Stage::DrainPhase1 => TraceEvent::DrainPhase1,
            Stage::HandlersJoined { pending } => TraceEvent::HandlersJoined { pending },
            Stage::DrainPhase2 { stalled, drained } => TraceEvent::DrainPhase2 { stalled, drained },
            Stage::SessionsDrained { flushed, stalled } => TraceEvent::SessionsDrained { flushed, stalled },
            Stage::EngineStopped { unreaped } => TraceEvent::EngineStopped { unreaped },
            Stage::WalShutdown { ok } => TraceEvent::WalShutdown { ok },
            Stage::LockReleased => TraceEvent::LockReleased,
        }
    }
}

/// 測試掛鉤（僅 `test-fakes` 編譯）。
///
/// 兩個 commit hook 掛在 **release 持久化**的 commit 前後（與 Python Stage 0 鉤子 `_save_release_state` 同一點），
/// 而非 `StateStore` 的每一次 commit：Rust 與 Python 一樣在啟動時（建構子尾端）就寫一次 `state.json`，
/// 若掛在每次 commit，`restart_after_commit` 的子程序會在收到 release 請求前就於啟動存檔中止。
///
/// P8 Task 12：`block_flash_endpoint_stop` 使 `serialwrap-ttyMCU` thread 自停止要求起忽略 `EndpointShutdown`
/// （超過 `FlashEndpoint::stop` 的 2.0 s join 上限才結束）；`rpc_call` 於每筆 RPC 分派前以 method 名呼叫
/// （測試以此注入不回應取消的 handler）。
#[cfg(feature = "test-fakes")]
#[derive(Default)]
pub struct DaemonHooks {
    pub before_state_commit: Option<Box<dyn Fn() + Send + Sync>>,
    pub after_state_commit: Option<Box<dyn Fn() + Send + Sync>>,
    pub after_handoff_grant: Option<Box<dyn Fn() + Send + Sync>>,
    pub before_handoff_stop_accept: Option<Box<dyn Fn() + Send + Sync>>,
    pub before_server_stop_accept: Option<Box<dyn Fn() + Send + Sync>>,
    pub trace: Option<Box<dyn Fn(TraceEvent) + Send + Sync>>,
    pub block_flash_endpoint_stop: bool,
    pub rpc_call: Option<Box<dyn Fn(&str) + Send + Sync>>,
    /// `SessionManager` 建立後（任何 attach 之前）呼叫一次，供停止序測試直接注入 watcher 事件與 control 事件。
    pub on_manager: Option<Box<dyn Fn(Arc<SessionManager>) + Send + Sync>>,
}

/// in-process 執行 daemon（僅 `test-fakes` 編譯）；語意與 `run` 相同（含未攔截 panic → 1），另接受測試掛鉤。
#[cfg(feature = "test-fakes")]
pub fn run_with_hooks(argv: Vec<String>, platform: Platform, hooks: DaemonHooks) -> i32 {
    let DaemonHooks {
        before_state_commit,
        after_state_commit,
        after_handoff_grant,
        before_handoff_stop_accept,
        before_server_stop_accept,
        trace,
        block_flash_endpoint_stop,
        rpc_call,
        on_manager,
    } = hooks;
    let mut platform = platform;
    if block_flash_endpoint_stop {
        platform.console = Arc::new(stall::StallConsole(platform.console.clone()));
    }
    let inner = Hooks {
        before_release_commit: before_state_commit.map(Arc::from),
        after_release_commit: after_state_commit.map(Arc::from),
        after_handoff_grant: after_handoff_grant.map(Arc::from),
        before_handoff_stop_accept: before_handoff_stop_accept.map(Arc::from),
        before_server_stop_accept: before_server_stop_accept.map(Arc::from),
        trace: trace.map(|t| -> Box<dyn Fn(Stage) + Send + Sync> { Box::new(move |s| t(TraceEvent::from(s))) }),
        rpc_call: rpc_call.map(Arc::from),
        on_manager,
        // in-process 測試不改全域記錄器（等級與記錄檔只由產品 `run()` 設定）。
        install_log: false,
    };
    let rc = run_guarded(argv, platform, inner);
    // 與 `run()` 相同：回傳前有界等記錄檔與非同步 stderr 佇列寫完（FR-io-04）。child 測試隨即
    // `std::process::exit`，不等就會丟掉 `shutdown incomplete` 等最後幾行（stderr 整段為空）。
    let _ = daemon_log::flush(LOG_FLUSH);
    rc
}

/// `DaemonHooks::block_flash_endpoint_stop` 的 console 包裝（僅 test-fakes）：`create_pty` 產生的 master 在
/// `EndpointShutdown` 喚醒後仍再阻塞 [`stall::STALL_AFTER_WAKE`] 才返回，使 `FlashEndpoint::stop` 的 2.0 s join 逾時
/// （端點 thread 隨後自行結束，不外洩）。其餘行為全部委派。
#[cfg(feature = "test-fakes")]
mod stall {
    use std::collections::HashSet;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use sw_pal::console_mux::{ConsoleMux, MuxHandle};
    use sw_pal::console_pty::{
        ConsoleIo, ConsoleListener, ConsoleTransportFactory, ConsoleWriteHalf, PtyPair, PtySlaveRef, Readiness,
        TermSpeed,
    };
    use sw_pal::traits::{IoWaker, PalResult, ReadOutcome};
    use sw_pal::ConsoleKind;

    /// 喚醒後的額外阻塞（> `ENDPOINT_JOIN` 2.0 s）。
    pub(super) const STALL_AFTER_WAKE: Duration = Duration::from_millis(3_000);

    pub(super) struct StallConsole(pub(super) Arc<dyn ConsoleTransportFactory>);

    impl ConsoleTransportFactory for StallConsole {
        fn kind(&self) -> ConsoleKind {
            self.0.kind()
        }
        fn create_pty(&self) -> PalResult<PtyPair> {
            let mut pair = self.0.create_pty()?;
            let woken = Arc::new(Mutex::new(None));
            pair.master = Box::new(StallMaster {
                inner: pair.master,
                woken: woken.clone(),
                waker: Arc::new(StallWaker(woken)),
            });
            Ok(pair)
        }
        fn bind_tcp_console(&self) -> PalResult<Box<dyn ConsoleListener>> {
            self.0.bind_tcp_console()
        }
        fn open_com0com_console(&self, port: &str) -> PalResult<Box<dyn ConsoleIo>> {
            self.0.open_com0com_console(port)
        }
        fn held_slave_paths(&self) -> Option<HashSet<String>> {
            self.0.held_slave_paths()
        }
        fn new_mux(&self) -> PalResult<Box<dyn ConsoleMux>> {
            self.0.new_mux()
        }
        fn slave_path_exists(&self, path: &str) -> bool {
            self.0.slave_path_exists(path)
        }
        fn link(&self, slave_path: &str, link: &Path) -> PalResult<()> {
            self.0.link(slave_path, link)
        }
        fn unlink(&self, link: &Path) -> PalResult<()> {
            self.0.unlink(link)
        }
        fn tty_setraw(&self, slave: &PtySlaveRef) -> PalResult<()> {
            self.0.tty_setraw(slave)
        }
        fn tcgetattr_speed(&self, slave: &PtySlaveRef) -> PalResult<TermSpeed> {
            self.0.tcgetattr_speed(slave)
        }
    }

    struct StallWaker(Arc<Mutex<Option<Instant>>>);

    impl IoWaker for StallWaker {
        fn wake(&self) {
            let mut at = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if at.is_none() {
                *at = Some(Instant::now());
            }
        }
    }

    struct StallMaster {
        inner: Box<dyn ConsoleIo>,
        woken: Arc<Mutex<Option<Instant>>>,
        waker: Arc<StallWaker>,
    }

    impl ConsoleIo for StallMaster {
        fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> PalResult<ReadOutcome> {
            self.inner.read(buf, timeout)
        }
        fn try_write(&mut self, data: &[u8]) -> PalResult<usize> {
            self.inner.try_write(data)
        }
        fn waker(&self) -> Arc<dyn IoWaker> {
            self.waker.clone()
        }
        fn has_external_peer(&self, held: Option<&HashSet<String>>) -> bool {
            self.inner.has_external_peer(held)
        }
        fn close(self: Box<Self>) {
            self.inner.close()
        }
        fn mux_handle(&self) -> MuxHandle {
            self.inner.mux_handle()
        }
        fn clone_writer(&self) -> PalResult<Box<dyn ConsoleWriteHalf>> {
            self.inner.clone_writer()
        }
        /// 未喚醒前如常逾時（不回報可讀：測試期間沒有 flasher）；喚醒後忽略停止旗標，阻塞到喚醒時刻 + 3 s。
        fn wait_readable(&mut self, timeout: Option<Duration>) -> PalResult<Readiness> {
            let start = Instant::now();
            loop {
                let woken = *self.woken.lock().unwrap_or_else(|e| e.into_inner());
                match woken {
                    Some(at) if Instant::now() >= at + STALL_AFTER_WAKE => return Ok(Readiness::Woken),
                    Some(_) => {}
                    None if timeout.is_some_and(|t| start.elapsed() >= t) => return Ok(Readiness::TimedOut),
                    None => {}
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoTestHome;

    impl HomeLookup for NoTestHome {
        fn current_user_home(&self) -> Option<String> {
            None
        }

        fn user_home(&self, _: &str) -> Option<String> {
            None
        }
    }

    #[test]
    fn spool_follows_wal_only_when_wal_is_relocated() {
        let state = Path::new("/state/serialwrap");
        assert_eq!(super::spool_parent(state, &state.join("wal")), state, "預設：放在 state 目錄");
        let wal = Path::new("/mnt/encrypted/sw-wal");
        assert_eq!(super::spool_parent(state, wal), wal, "WAL 改放別處時跟著 WAL");
    }

    #[test]
    fn system_config_copy_resolves_cross_drive_wal_dir_before_restart() {
        let env = EnvSnapshot::from_pairs(Vec::<(String, String)>::new());
        let home = NoTestHome;
        let copied_wal_dir = system_config_copy_wal_dir(
            r"D:archive\wal",
            r"C:\ProgramData\serialwrap\config.yaml",
            PathFlavor::Windows,
            &env,
            &home,
            |path| match path {
                r"D:archive\wal" => Some(r"D:\one\archive\wal".to_string()),
                _ => Some(path.to_string()),
            },
        )
        .expect("解析 system fallback 的 WAL 路徑");
        assert_eq!(
            copied_wal_dir.as_deref(),
            Some(r"D:\one\archive\wal"),
            "跨磁碟的 Windows drive-relative wal_dir 必須在複製時解析成絕對路徑"
        );

        let user_config = RuntimeConfig::from_text(Some(&format!(
            "wal_dir: '{}'\n",
            copied_wal_dir.expect("system config wal_dir 應被固化")
        )))
        .expect("解析持久化的 user config");
        let first_start = resolve_wal_dir(
            &env,
            PathFlavor::Windows,
            &home,
            r"D:\one\service-state",
            r"C:\Users\operator\.config\serialwrap\config.yaml",
            &user_config,
        );
        let second_start = resolve_wal_dir(
            &env,
            PathFlavor::Windows,
            &home,
            r"D:\two\service-state",
            r"C:\Users\operator\.config\serialwrap\config.yaml",
            &user_config,
        );
        assert_eq!(first_start, r"D:\one\archive\wal");
        assert_eq!(
            second_start, first_start,
            "重啟時工作目錄改變也不得讓 WAL 目錄分流"
        );
        assert!(
            system_config_copy_wal_dir(
                r"D:archive\wal",
                r"C:\ProgramData\serialwrap\config.yaml",
                PathFlavor::Windows,
                &env,
                &home,
                |path| match path {
                    r"C:\ProgramData\serialwrap\config.yaml" => Some(path.to_string()),
                    _ => None,
                },
            )
            .is_err(),
            "無法解析 drive-relative 路徑時不得回傳可寫入複本的相對值"
        );
    }

    #[test]
    fn windows_loopback_bind_failure_has_actionable_reserved_port_hint() {
        let endpoint = EndpointSpec::Tcp {
            host: "127.0.0.1".to_string(),
            port: 48_700,
        };
        let message = rpc_bind_error_with_windows_hint("bind failed", &endpoint, BackendKind::Win);
        assert!(message.contains("bind failed"));
        assert!(message.contains("netsh int ipv4 show excludedportrange protocol=tcp"));
        assert!(message.contains("config.yaml 的 socket_path"));
        assert!(message.contains("SERIALWRAP_TCP_PORT"));
        assert!(message.contains("daemon 執行期不會自動換埠"));
    }

    #[test]
    fn usage_wraps_like_argparse() {
        // Python 3.12 實測（COLUMNS 未設＝80；COLUMNS=40）。
        assert_eq!(
            format_usage(78),
            "usage: serialwrapd [-h] [--profile-dir PROFILE_DIR] [--socket SOCKET]\n                   [--lock LOCK]\n"
        );
        assert_eq!(
            format_usage(38),
            "usage: serialwrapd [-h]\n                   [--profile-dir PROFILE_DIR]\n                   [--socket SOCKET]\n                   [--lock LOCK]\n"
        );
    }

    #[test]
    fn help_matches_argparse_at_default_width() {
        assert_eq!(
            format_help(78),
            "usage: serialwrapd [-h] [--profile-dir PROFILE_DIR] [--socket SOCKET]\n                   [--lock LOCK]\n\nserialwrap daemon\n\noptions:\n  -h, --help            show this help message and exit\n  --profile-dir PROFILE_DIR\n  --socket SOCKET\n  --lock LOCK\n"
        );
    }

    #[test]
    fn yaml_exception_names_follow_pyyaml_classes() {
        assert_eq!(yaml_exc_name("recursion limit exceeded"), "RecursionError");
        assert_eq!(yaml_exc_name("month out of range"), "ValueError");
        assert_eq!(yaml_exc_name("while parsing a flow sequence, expected ',' or ']'"), "ParserError");
        assert_eq!(yaml_exc_name("found character '\\t' that cannot start any token"), "ScannerError");
    }

    #[test]
    fn negative_numbers_are_values_not_options() {
        assert!(!looks_negative_number("123"));
        assert!(!is_optional_like("-1"));
        assert!(!is_optional_like("-.5"));
        assert!(is_optional_like("-x"));
        assert!(!is_optional_like("-"));
        assert!(!is_optional_like("-a b"));
    }

    #[test]
    fn parse_args_and_option_matching_cover_errors_abbreviations_and_help_widths() {
        assert_eq!(opt_display(Opt::Help), "-h/--help");
        assert_eq!(opt_display(Opt::ProfileDir), "--profile-dir");
        assert_eq!(opt_display(Opt::Socket), "--socket");
        assert_eq!(opt_display(Opt::Lock), "--lock");

        // match_option 涵蓋精確、= 顯式值、唯一前綴、歧義前綴與未知選項。
        assert!(matches!(match_option("-h"), Match::Found(Opt::Help, None)));
        assert!(matches!(match_option("-h=foo"), Match::Found(Opt::Help, Some(v)) if v == "foo"));
        assert!(matches!(match_option("--help=bar"), Match::Found(Opt::Help, Some(v)) if v == "bar"));
        assert!(matches!(match_option("--socket=/tmp/a.sock"), Match::Found(Opt::Socket, Some(v)) if v == "/tmp/a.sock"));
        assert!(matches!(match_option("--soc=/tmp/b.sock"), Match::Found(Opt::Socket, Some(v)) if v == "/tmp/b.sock"));
        assert!(matches!(match_option("--pr"), Match::Found(Opt::ProfileDir, None)));
        assert!(matches!(match_option("--unknown"), Match::Unknown));
        assert!(matches!(match_option("-z"), Match::Unknown));
        assert!(matches!(match_option("--"), Match::Ambiguous(msg) if msg.contains("--help")));

        let env = EnvSnapshot::from_pairs(vec![("HOME".into(), "/srv/op".into())]);
        let paths = RuntimePaths::resolve(
            &env,
            NativeTraits {
                default_endpoint_is_tcp: false,
                path_flavor: PathFlavor::Posix,
            },
            &NoTestHome,
        )
        .unwrap();

        let parsed = parse_args(
            &[
                "serialwrapd".into(),
                "--profile-dir".into(),
                "/opt/p".into(),
                "--soc=/tmp/s.sock".into(),
                "--lock".into(),
                "/tmp/l.lock".into(),
            ],
            &paths,
        )
        .unwrap();
        assert_eq!(parsed.profile_dir, PathBuf::from("/opt/p"));
        assert_eq!(parsed.socket, "/tmp/s.sock");
        assert_eq!(parsed.lock, PathBuf::from("/tmp/l.lock"));

        // -h 回 (0, help)；-h=x 回 rc 2；--=x 歧義回 rc 2；缺參數回 rc 2；-- 與未知選項回 unrecognized。
        let (rc, help) = parse_args(&["serialwrapd".into(), "-h".into()], &paths).unwrap_err();
        assert_eq!(rc, 0);
        assert!(help.contains("show this help message and exit"));

        let (rc, err) = parse_args(&["serialwrapd".into(), "-h=1".into()], &paths).unwrap_err();
        assert_eq!(rc, 2);
        assert!(err.contains("ignored explicit argument '1'"));

        let (rc, err) = parse_args(&["serialwrapd".into(), "--=x".into()], &paths).unwrap_err();
        assert_eq!(rc, 2);
        assert!(err.contains("ambiguous option"));

        for flag in ["--profile-dir", "--socket", "--lock"] {
            let (rc, err) = parse_args(&["serialwrapd".into(), flag.into()], &paths).unwrap_err();
            assert_eq!(rc, 2);
            assert!(err.contains(&format!("argument {flag}: expected one argument")));
        }

        let (rc, err) = parse_args(
            &["serialwrapd".into(), "--".into(), "--socket".into(), "extra".into()],
            &paths,
        )
        .unwrap_err();
        assert_eq!(rc, 2);
        assert!(err.contains("unrecognized arguments: -- --socket extra"));

        let (rc, err) = parse_args(&["serialwrapd".into(), "--nope".into(), "pos".into()], &paths).unwrap_err();
        assert_eq!(rc, 2);
        assert!(err.contains("unrecognized arguments: --nope pos"));

        // format_usage（單行與極窄）與 format_help（極窄換行）與 wrap_words。
        assert_eq!(
            format_usage(120),
            "usage: serialwrapd [-h] [--profile-dir PROFILE_DIR] [--socket SOCKET] [--lock LOCK]\n"
        );
        let narrow_usage = format_usage(20);
        assert!(narrow_usage.starts_with("usage: serialwrapd\n       [-h]\n"));
        let narrow_help = format_help(20);
        assert!(narrow_help.contains("  -h, --help\n"));
        assert_eq!(wrap_words("alpha beta gamma", 10), vec!["alpha beta", "gamma"]);
    }

    #[test]
    fn locate_code_manifest_and_verbatim_prefix_cover_posix_and_windows_paths() {
        use sw_pal::fakes::{platform, real_fs, FakeSysEnv, FaultFs};

        assert_eq!(
            without_verbatim_prefix(Path::new(r"\\?\UNC\srv\share\bin\serialwrapd.exe")),
            PathBuf::from(r"\\srv\share\bin\serialwrapd.exe")
        );
        assert_eq!(
            without_verbatim_prefix(Path::new(r"\\?\C:\sw\bin\serialwrapd.exe")),
            PathBuf::from(r"C:\sw\bin\serialwrapd.exe")
        );

        let tmp = tempfile::tempdir().unwrap();
        let fs = FaultFs::wrap(real_fs());

        // 1) SERIALWRAP_RELEASE_MANIFEST 指向既有檔（含 ~ 展開）。
        let home_dir = tmp.path().join("op");
        let env_manifest = home_dir.join("custom-manifest.json");
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::write(&env_manifest, b"{}").unwrap();
        let sys_env = FakeSysEnv::builder()
            .var("HOME", home_dir.to_string_lossy().as_ref())
            .var("SERIALWRAP_RELEASE_MANIFEST", "~/custom-manifest.json")
            .build();
        let p = platform().env(sys_env.clone()).fs(fs.clone()).build();
        let snap = snapshot_of(&p.caps, p.env.vars());
        let paths = resolve_paths(&p).unwrap();
        assert_eq!(
            locate_code_manifest(&p, &snap, &paths, None),
            Some(env_manifest.clone())
        );

        // SysEnvHome 委派驗證。
        let sh = SysEnvHome(&*sys_env);
        assert_eq!(sh.current_user_home().as_deref(), Some(home_dir.to_string_lossy().as_ref()));
        assert_eq!(sh.user_home("missing-user"), None);

        // 2) executable 上兩層的 release-manifest.json。
        let ver_dir = tmp.path().join("ver");
        let bin_dir = ver_dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bundle_manifest = ver_dir.join("release-manifest.json");
        std::fs::write(&bundle_manifest, b"{}").unwrap();
        let exe_path = bin_dir.join("serialwrapd");
        std::fs::write(&exe_path, b"").unwrap();
        let sys_env_no_var = FakeSysEnv::builder()
            .var("HOME", home_dir.to_string_lossy().as_ref())
            .current_exe(&exe_path)
            .build();
        let p2 = platform().env(sys_env_no_var).fs(fs.clone()).build();
        let snap2 = snapshot_of(&p2.caps, p2.env.vars());
        let paths2 = resolve_paths(&p2).unwrap();
        assert_eq!(
            locate_code_manifest(&p2, &snap2, &paths2, Some(&exe_path)),
            Some(bundle_manifest.clone())
        );
        let ident = load_code_identity(&p2, &snap2, &paths2);
        assert_eq!(ident.code_path.as_deref(), Some(ver_dir.to_string_lossy().as_ref()));

        // 3) Windows：SERIALWRAP_INSTALL_ROOT + bin/current-release.json（相對 dir）。
        let install_root = tmp.path().join("win-install");
        std::fs::create_dir_all(install_root.join("bin")).unwrap();
        std::fs::create_dir_all(install_root.join("versions/0.5.3")).unwrap();
        let rel_manifest = install_root.join("versions/0.5.3/release-manifest.json");
        std::fs::write(&rel_manifest, b"{}").unwrap();
        std::fs::write(
            install_root.join("bin/current-release.json"),
            br#"{"bundle_version":"0.5.3","dir":"versions/0.5.3"}"#,
        )
        .unwrap();
        let win_env = FakeSysEnv::builder()
            .var("SERIALWRAP_INSTALL_ROOT", install_root.to_string_lossy().as_ref())
            .build();
        let p_win = platform()
            .caps(sw_pal::fakes::windows_caps())
            .env(win_env)
            .fs(fs.clone())
            .build();
        let win_snap = snapshot_of(&p_win.caps, p_win.env.vars());
        let win_paths = resolve_paths(&p_win).unwrap();
        assert_eq!(
            locate_code_manifest(&p_win, &win_snap, &win_paths, None),
            Some(rel_manifest)
        );

        // 4) Windows：無 SERIALWRAP_INSTALL_ROOT 時改走 local_appdata()/Programs/serialwrap；dir 為絕對路徑。
        let local_app = tmp.path().join("localappdata");
        let prog_root = local_app.join("Programs").join("serialwrap");
        let abs_ver = tmp.path().join("abs-ver");
        std::fs::create_dir_all(prog_root.join("bin")).unwrap();
        std::fs::create_dir_all(&abs_ver).unwrap();
        let abs_manifest = abs_ver.join("release-manifest.json");
        std::fs::write(&abs_manifest, b"{}").unwrap();
        let abs_dir_str = abs_ver.to_string_lossy().replace('\\', "/");
        std::fs::write(
            prog_root.join("bin/current-release.json"),
            format!(r#"{{"bundle_version":"0.5.3","dir":"{abs_dir_str}"}}"#),
        )
        .unwrap();
        let win_env_app = FakeSysEnv::builder()
            .local_appdata(&local_app)
            .build();
        let p_win2 = platform()
            .caps(sw_pal::fakes::windows_caps())
            .env(win_env_app)
            .fs(fs)
            .build();
        let win_snap2 = snapshot_of(&p_win2.caps, p_win2.env.vars());
        let win_paths2 = resolve_paths(&p_win2).unwrap();
        assert_eq!(
            locate_code_manifest(&p_win2, &win_snap2, &win_paths2, None),
            Some(abs_manifest)
        );
    }

    #[test]
    fn windows_passthrough_and_profile_fs_and_allowlist_helpers_work() {
        use sw_pal::fakes::{platform, real_fs, FakeSysEnv, FaultFs};
        use sw_pal::traits::PalErrorKind;

        // 啟動警告看使用者的檔案，不受快照補上的內建範本影響。
        let mut load = sw_proto::config_types::LoadResult { profiles: Vec::new(), templates: Vec::new(), max_sessions: sw_proto::pyjson::PyInt::Small(16) };
        let mut snapshot = load.clone();
        inject_windows_passthrough(&mut snapshot.templates);
        let candidate = sw_core::profile_catalog::ProfileCandidate { load: snapshot, refs: Vec::new() };
        assert!(adopt_initial_candidate(&mut load, Some(&candidate)), "空目錄必須警告");
        assert_eq!(load.templates.len(), 1);
        assert!(!adopt_initial_candidate(&mut load, None), "已有範本時不警告");
        // inject_windows_passthrough：空清單插入、已有 passthrough 不重複。
        let mut templates = Vec::new();
        inject_windows_passthrough(&mut templates);
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].profile_name, "windows-default-passthrough");
        assert_eq!(templates[0].platform, "passthrough");
        assert_eq!(templates[0].ready_probe, "");
        inject_windows_passthrough(&mut templates);
        assert_eq!(templates.len(), 1);

        // rpc_bind_error_with_windows_hint：Unix、POSIX 後端與非 loopback 不加提示；localhost 與 ::1 加提示。
        let unix_ep = EndpointSpec::Unix(std::ffi::OsString::from("/tmp/sw.sock"));
        assert_eq!(rpc_bind_error_with_windows_hint("err", &unix_ep, BackendKind::Win), "err");
        let loopback = EndpointSpec::Tcp { host: "localhost".into(), port: 48_700 };
        assert_eq!(rpc_bind_error_with_windows_hint("err", &loopback, BackendKind::Posix), "err");
        assert!(rpc_bind_error_with_windows_hint("err", &loopback, BackendKind::Win).contains("netsh"));
        let v6_loop = EndpointSpec::Tcp { host: "::1".into(), port: 48_700 };
        assert!(rpc_bind_error_with_windows_hint("err", &v6_loop, BackendKind::Win).contains("netsh"));
        let non_loop = EndpointSpec::Tcp { host: "192.0.2.1".into(), port: 48_700 };
        assert_eq!(rpc_bind_error_with_windows_hint("err", &non_loop, BackendKind::Win), "err");

        // normalize_path 相對路徑與 Windows 大小寫摺疊 + isolation_defaults Windows 鍵摺疊。
        let win_env = FakeSysEnv::builder()
            .var("serialwrap_state_dir", r"C:\iso\state")
            .var("USERPROFILE", r"C:\Users\Op")
            .build();
        let win_caps = sw_pal::fakes::windows_caps();
        assert!(isolation_defaults(&*win_env, &win_caps).is_some());
        let win_snap = snapshot_of(&win_caps, win_env.vars());
        assert_eq!(
            normalize_path(PathFlavor::Windows, "C:/Mix/Sub/../A", &win_snap, &NoTestHome),
            r"c:\mix\a"
        );
        // 相對路徑接的是本行程目前目錄；POSIX 寫法只在 POSIX 主機上有意義。
        if std::path::MAIN_SEPARATOR == '/' {
            let rel_norm = normalize_path(PathFlavor::Posix, "rel/sub/..", &EnvSnapshot::from_pairs(vec![]), &NoTestHome);
            assert!(rel_norm.starts_with('/') && rel_norm.ends_with("/rel"));
        }

        // resolve_allowlist_with_caps：只有逗號的 env allowlist 視為空 → none。
        let comma_env = FakeSysEnv::builder()
            .var("SERIALWRAP_TEST_DEVICE_ALLOWLIST", " , , ")
            .build();
        let posix_caps = sw_pal::fakes::posix_caps();
        let def = isolation_defaults(&*comma_env, &posix_caps).unwrap();
        let dec = resolve_allowlist_with_caps(&*comma_env, &posix_caps, None, &def);
        assert!(!dec.enabled);
        assert_eq!(dec.source, "none");
        assert!(dec.rejected_reason.is_none());

        // config_read_path / config_write_path 空白 SERIALWRAP_CONFIG 與 system fallback。
        let tmp = tempfile::tempdir().unwrap();
        let fs = FaultFs::wrap(real_fs());
        let ws_env = FakeSysEnv::builder()
            .var("HOME", tmp.path().to_string_lossy().as_ref())
            .var("SERIALWRAP_CONFIG", "   ")
            .build();
        let p = platform().env(ws_env).fs(fs.clone()).build();
        let snap = snapshot_of(&p.caps, p.env.vars());
        let mut paths = resolve_paths(&p).unwrap();
        let sys_cfg = tmp.path().join("sys-config.yaml");
        std::fs::write(&sys_cfg, b"supervision_mode: on-demand\n").unwrap();
        paths.system_config_path = sys_cfg.to_string_lossy().into_owned();
        assert_eq!(config_read_path(&snap, &paths, &p), paths.system_config_path);
        assert_eq!(config_write_path(&snap, &paths, PathFlavor::Posix, &NoTestHome), paths.config_yaml);

        // os_error_text / os_exc_name / yaml_exc_name / load_config_for_allowlist / RedactedError。
        let plain = PalError::plain(PalErrorKind::Io, "plain failure");
        assert_eq!(os_error_text(&plain, "/tmp/x"), "plain failure");
        assert_eq!(os_exc_name(&PalError::from_errno(21)), "IsADirectoryError");
        assert_eq!(os_exc_name(&PalError::from_errno(20)), "NotADirectoryError");
        assert_eq!(yaml_exc_name("unacceptable character #x0000"), "ReaderError");
        let list_yaml = tmp.path().join("not-mapping.yaml");
        std::fs::write(&list_yaml, b"- item1\n- item2\n").unwrap();
        let (_, cfg_err) = load_config_for_allowlist(&list_yaml.to_string_lossy(), &*fs);
        assert_eq!(cfg_err, None, "非 mapping YAML 在 RuntimeConfig::from_text 中視為空設定");
        let redacted = RedactedError::from(ConfigError::Value("bad field".into()));
        assert_eq!(redacted.text, redacted.file_text);
        assert!(redacted.text.contains("bad field"));

        // pal_os_error 與 DaemonProfileFs::expanduser／list_dir／read_bytes 錯誤對映。
        let pal_e = PalError::new(PalErrorKind::PermissionDenied, Some(13), None, "Permission denied", "[Errno 13] Permission denied");
        let py_os = pal_os_error(pal_e, "/opt/p");
        assert_eq!(py_os.errno, Some(13));
        assert_eq!(py_os.filename.as_deref(), Some("/opt/p"));
        let env_home = FakeSysEnv::builder().var("HOME", "/srv/op").build();
        let snap_home = EnvSnapshot::from_pairs(env_home.vars());
        let pfs = DaemonProfileFs {
            fs: &*fs,
            flavor: PathFlavor::Posix,
            env: &snap_home,
            home: SysEnvHome(&*env_home),
        };
        assert_eq!(pfs.expanduser("~/profiles"), "/srv/op/profiles");
        assert!(pfs.list_dir(&tmp.path().join("missing-dir").to_string_lossy()).is_err());
        assert!(pfs.read_bytes(&tmp.path().join("missing-file").to_string_lossy()).is_err());

        // system_config_copy_wal_dir：空字串、已絕對、以及回傳非絕對路徑的錯誤。
        assert_eq!(
            system_config_copy_wal_dir("   ", "/etc/sw/config.yaml", PathFlavor::Posix, &snap_home, &NoTestHome, |_| None).unwrap(),
            None
        );
        assert_eq!(
            system_config_copy_wal_dir("/var/wal", "/etc/sw/config.yaml", PathFlavor::Posix, &snap_home, &NoTestHome, |_| None).unwrap(),
            None
        );
        let err = system_config_copy_wal_dir(
            "rel-wal",
            "rel-config.yaml",
            PathFlavor::Posix,
            &snap_home,
            &NoTestHome,
            |_| Some("still-relative".into()),
        )
        .unwrap_err();
        assert!(err.contains("仍不是絕對路徑"));

        // resolve_paths 遇到非整數 SERIALWRAP_TCP_PORT 回 Err。
        let bad_port_env = FakeSysEnv::builder().var("SERIALWRAP_TCP_PORT", "abc").build();
        let p_bad = platform().env(bad_port_env).build();
        let err = resolve_paths(&p_bad).unwrap_err();
        assert!(err.contains("SERIALWRAP_TCP_PORT") && err.contains("'abc'"));
    }

    #[test]
    fn stage0_release_persist_point_and_hooked_handler_and_write_endpoint_errors_work() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;
        use sw_pal::fakes::{platform, real_fs, FakeSysEnv, FaultFs};
        use sw_pal::traits::PalErrorKind;
        use sw_proto::pycompat::PyErr;
        use sw_proto::pydict;
        use sw_proto::pyjson::{PyDict, PyValue};

        // with_filename：有 errno 時附路徑、無 errno 時不變。
        let e_with = with_filename(PalError::from_errno(13), Path::new("/opt/blocked"));
        assert!(e_with.py_message.ends_with(": '/opt/blocked'"));
        let e_plain = with_filename(PalError::plain(PalErrorKind::Io, "boom"), Path::new("/opt/blocked"));
        assert_eq!(e_plain.py_message, "boom");

        // Stage0Hooks::release_persist_point：非隔離略過、mkdirs 失敗、write 失敗、既有 go 正常寫 arrived 返回。
        let tmp = tempfile::tempdir().unwrap();
        let fs = FaultFs::wrap(real_fs());
        let warns: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let warn_fn: Arc<dyn Fn(String) + Send + Sync> = {
            let warns = Arc::clone(&warns);
            Arc::new(move |m| warns.lock().unwrap().push(m))
        };

        let non_iso = Stage0Hooks {
            kill: false,
            pause_dir: Some(tmp.path().join("ignored").to_string_lossy().into_owned()),
            isolation: Some("not isolated".into()),
            warn: warn_fn.clone(),
            pid: 777,
            fs: fs.clone(),
            before_release: None,
            after_release: None,
        };
        non_iso.release_persist_point().unwrap();
        assert!(!tmp.path().join("ignored").exists());
        assert!(warns.lock().unwrap().iter().any(|w| w.contains("已忽略")));

        // mkdirs 失敗：往回找到第一個不存在的祖先目錄並附到錯誤訊息。
        fs.fail_mkdirs_when_path_ends_with("nested/deep");
        let fail_mk = Stage0Hooks {
            kill: false,
            pause_dir: Some(tmp.path().join("nested/deep").to_string_lossy().into_owned()),
            isolation: None,
            warn: warn_fn.clone(),
            pid: 777,
            fs: fs.clone(),
            before_release: None,
            after_release: None,
        };
        assert!(fail_mk.release_persist_point().is_err());

        // write_file 寫 arrived 失敗。
        let fs2 = FaultFs::wrap(real_fs());
        let pause_fail = tmp.path().join("pause-fail");
        fs2.fail_writes_to_suffix("arrived");
        let fail_wr = Stage0Hooks {
            kill: false,
            pause_dir: Some(pause_fail.to_string_lossy().into_owned()),
            isolation: None,
            warn: warn_fn.clone(),
            pid: 777,
            fs: fs2,
            before_release: None,
            after_release: None,
        };
        assert!(fail_wr.release_persist_point().is_err());

        // 預先放置 go → 立刻寫入 arrived（含 pid）並返回 Ok，不等待。
        let pause_ok = tmp.path().join("pause-ok");
        std::fs::create_dir_all(&pause_ok).unwrap();
        std::fs::write(pause_ok.join("go"), b"1").unwrap();
        let ok_hook = Stage0Hooks {
            kill: false,
            pause_dir: Some(pause_ok.to_string_lossy().into_owned()),
            isolation: None,
            warn: warn_fn,
            pid: 777,
            fs: FaultFs::wrap(real_fs()),
            before_release: None,
            after_release: None,
        };
        ok_hook.release_persist_point().unwrap();
        assert_eq!(std::fs::read_to_string(pause_ok.join("arrived")).unwrap(), "pid=777\n");

        // HookedHandler::handoff_stop 與 request_stop_after 委派驗證。
        struct InnerHandler {
            stop_after: AtomicUsize,
            read_back: AtomicUsize,
        }
        impl RpcHandler for InnerHandler {
            fn call(&self, _m: &str, _p: &PyDict) -> Result<PyDict, PyErr> { Ok(pydict! { "ok" => true }) }
            fn request_stop(&self) {}
            fn handoff_stop(&self, _p: &PyDict) -> Result<PyDict, PyErr> { Ok(pydict! { "ok" => true, "from" => "inner" }) }
            fn request_stop_after(&self, _d: Duration) { self.stop_after.fetch_add(1, Ordering::SeqCst); }
            fn read_back_released(&self) { self.read_back.fetch_add(1, Ordering::SeqCst); }
        }
        let seen_methods: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let inner = Arc::new(InnerHandler { stop_after: AtomicUsize::new(0), read_back: AtomicUsize::new(0) });
        let hooked = HookedHandler {
            inner: inner.clone(),
            #[cfg(feature = "test-fakes")]
            after_handoff_grant: None,
            hook: {
                let seen = Arc::clone(&seen_methods);
                Arc::new(move |m| seen.lock().unwrap().push(m.to_string()))
            },
        };
        let res = hooked.handoff_stop(&PyDict::new()).unwrap();
        assert_eq!(res.get("from"), Some(&PyValue::from("inner")));
        assert_eq!(seen_methods.lock().unwrap().as_slice(), ["daemon.handoff_stop"]);
        hooked.request_stop_after(Duration::from_secs(1));
        assert_eq!(inner.stop_after.load(Ordering::SeqCst), 1);
        hooked.read_back_released();
        assert_eq!(inner.read_back.load(Ordering::SeqCst), 1);

        // write_endpoint 在 system fallback 複製失敗（無法固化 wal_dir）時非致命回返且不寫 user config。
        // `D:rel` 在真正的 Windows 上可由系統解析成絕對路徑，因此這個失敗只在其他主機上成立。
        if std::path::MAIN_SEPARATOR == '/' {
            let sys_rel_wal = tmp.path().join("sys-rel-wal.yaml");
            std::fs::write(&sys_rel_wal, b"wal_dir: 'D:rel\\wal'\n").unwrap();
            let user_cfg_dir = tmp.path().join("win-user-cfg");
            let env_win_ep = FakeSysEnv::builder()
                .var("SERIALWRAP_CONFIG_DIR", user_cfg_dir.to_string_lossy().as_ref())
                .build();
            let p_win_ep = platform()
                .caps(sw_pal::fakes::windows_caps())
                .env(env_win_ep)
                .fs(FaultFs::wrap(real_fs()))
                .build();
            let snap_win_ep = snapshot_of(&p_win_ep.caps, p_win_ep.env.vars());
            let mut paths_win_ep = resolve_paths(&p_win_ep).unwrap();
            paths_win_ep.system_config_path = sys_rel_wal.to_string_lossy().into_owned();
            write_endpoint(&snap_win_ep, &paths_win_ep, &p_win_ep, "tcp://127.0.0.1:48700");
            assert!(!user_cfg_dir.join("config.yaml").exists());
        }

        // write_endpoint 在 mkdirs 失敗時非致命回返、不 panic。
        let fs_mk = FaultFs::wrap(real_fs());
        fs_mk.fail_mkdirs_when_path_ends_with("cfg-fail-dir");
        let env_ep = FakeSysEnv::builder()
            .var("SERIALWRAP_CONFIG_DIR", tmp.path().join("cfg-fail-dir").to_string_lossy().as_ref())
            .build();
        let p_ep = platform().env(env_ep).fs(fs_mk).build();
        let snap_ep = snapshot_of(&p_ep.caps, p_ep.env.vars());
        let paths_ep = resolve_paths(&p_ep).unwrap();
        write_endpoint(&snap_ep, &paths_ep, &p_ep, "/tmp/ep.sock");
        assert!(!tmp.path().join("cfg-fail-dir/config.yaml").exists());
    }

    #[test]
    fn run_inner_covers_early_errors_lock_failures_engine_failure_and_windows_console_excludes() {
        use std::sync::Mutex;
        use sw_pal::fakes::{
            platform, real_fs, windows_caps, FakeClock, FakeConsoleFactory, FakeDeviceSource,
            FakeHandlerSpawner, FakeProcScan, FakeSysEnv, FaultFs,
        };
        use sw_pal::traits::{
            DeviceSelection, DeviceSource, InstanceLockError, InstanceLockFactory,
            InstanceLockGuard, ListenOptions, PalErrorKind, RpcListener, RpcListenerFactory,
            RpcServerStream, SignalWait,
        };

        // 1) SERIALWRAP_TCP_PORT 非法 → rc 1。
        let p_bad_port = platform()
            .env(FakeSysEnv::builder().var("SERIALWRAP_TCP_PORT", "bad").build())
            .build();
        assert_eq!(run_inner(vec!["serialwrapd".into()], p_bad_port, &Hooks::default()), 1);

        // 2) --help → rc 0。
        let p_help = platform().env(FakeSysEnv::builder().build()).build();
        assert_eq!(
            run_inner(vec!["serialwrapd".into(), "--help".into()], p_help, &Hooks::default()),
            0
        );

        // 3) InstanceLockError::SocketUnavailable → rc 2；InstanceLockError::Io → rc 1。
        struct ErrLockFactory(fn() -> InstanceLockError);
        impl InstanceLockFactory for ErrLockFactory {
            fn acquire(&self, _: &Path, _: &EndpointSpec) -> Result<Box<dyn InstanceLockGuard>, InstanceLockError> {
                Err((self.0)())
            }
        }
        let make_isolated_env = |root: &Path| {
            FakeSysEnv::builder()
                .var("HOME", root.join("h").to_string_lossy().as_ref())
                .var("SERIALWRAP_STATE_DIR", root.join("state").to_string_lossy().as_ref())
                .var("SERIALWRAP_RUN_DIR", root.join("run").to_string_lossy().as_ref())
                .var("SERIALWRAP_CONFIG_DIR", root.join("config").to_string_lossy().as_ref())
                .var("SERIALWRAP_WAL_DIR", root.join("wal").to_string_lossy().as_ref())
                .var("SERIALWRAP_EVENTS_DIR", root.join("events.d").to_string_lossy().as_ref())
                .var("SERIALWRAP_EVENTS_RUNTIME_DIR", root.join("events-rt").to_string_lossy().as_ref())
                .var("SERIALWRAP_BY_ID_DIR", root.join("by-id").to_string_lossy().as_ref())
                .var("SERIALWRAP_BY_PATH_DIR", root.join("by-path").to_string_lossy().as_ref())
                .var("SERIALWRAP_ENDPOINT", root.join("run/s.sock").to_string_lossy().as_ref())
                .build()
        };

        let tmp = tempfile::tempdir().unwrap();
        let fs = FaultFs::wrap(real_fs());
        let p_sock_unavail = platform()
            .env(make_isolated_env(tmp.path()))
            .fs(fs.clone())
            .instance_lock(Arc::new(ErrLockFactory(|| InstanceLockError::SocketUnavailable)))
            .build();
        assert_eq!(run_inner(vec!["serialwrapd".into()], p_sock_unavail, &Hooks::default()), 2);

        let p_lock_io = platform()
            .env(make_isolated_env(tmp.path()))
            .fs(fs.clone())
            .instance_lock(Arc::new(ErrLockFactory(|| {
                InstanceLockError::Io(PalError::plain(PalErrorKind::Io, "lock io boom"))
            })))
            .build();
        assert_eq!(run_inner(vec!["serialwrapd".into()], p_lock_io, &Hooks::default()), 1);

        // 4) EventEngine::new 失敗 → 清理並回 rc 1。
        struct OkLockGuard;
        impl InstanceLockGuard for OkLockGuard {
            fn release(self: Box<Self>) {}
        }
        struct OkLockFactory;
        impl InstanceLockFactory for OkLockFactory {
            fn acquire(&self, _: &Path, _: &EndpointSpec) -> Result<Box<dyn InstanceLockGuard>, InstanceLockError> {
                Ok(Box::new(OkLockGuard))
            }
        }
        let tmp_eng = tempfile::tempdir().unwrap();
        let bad_ev_dir = tmp_eng.path().join("events.d");
        std::fs::create_dir_all(&bad_ev_dir).unwrap();
        struct FailEventsDirFs {
            inner: Arc<FaultFs>,
            fail_dir: PathBuf,
        }
        impl sw_pal::traits::FsRead for FailEventsDirFs {
            fn read(&self, p: &Path) -> PalResult<Vec<u8>> { self.inner.read(p) }
            fn exists(&self, p: &Path) -> bool { self.inner.exists(p) }
            fn is_dir(&self, p: &Path) -> bool { self.inner.is_dir(p) }
            fn is_file(&self, p: &Path) -> bool { self.inner.is_file(p) }
            fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> {
                if p == self.fail_dir {
                    return Err(PalError::plain(PalErrorKind::PermissionDenied, "events dir denied"));
                }
                self.inner.list_dir(p)
            }
        }
        impl FsOps for FailEventsDirFs {
            fn atomic_write(&self, p: &Path, d: &[u8], m: Option<u32>) -> PalResult<()> { self.inner.atomic_write(p, d, m) }
            fn write_file(&self, p: &Path, d: &[u8]) -> PalResult<()> { self.inner.write_file(p, d) }
            fn mkdirs(&self, p: &Path) -> PalResult<()> { self.inner.mkdirs(p) }
            fn replace(&self, a: &Path, b: &Path) -> PalResult<()> { self.inner.replace(a, b) }
            fn remove_file(&self, p: &Path) -> PalResult<()> { self.inner.remove_file(p) }
            fn remove_dir(&self, p: &Path) -> PalResult<()> { self.inner.remove_dir(p) }
            fn copy_preserving(&self, a: &Path, b: &Path) -> PalResult<()> { self.inner.copy_preserving(a, b) }
            fn sync_file(&self, p: &Path) -> PalResult<()> { self.inner.sync_file(p) }
            fn copy_tree(&self, a: &Path, b: &Path) -> PalResult<()> { self.inner.copy_tree(a, b) }
            fn remove_tree(&self, p: &Path) -> PalResult<()> { self.inner.remove_tree(p) }
            fn read_link(&self, p: &Path) -> PalResult<Option<PathBuf>> { self.inner.read_link(p) }
            fn set_mode(&self, p: &Path, m: u32) -> PalResult<()> { self.inner.set_mode(p, m) }
            fn sync_dir(&self, p: &Path) -> PalResult<()> { self.inner.sync_dir(p) }
            fn symlink_file(&self, a: &Path, b: &Path) -> PalResult<()> { self.inner.symlink_file(a, b) }
            fn symlink_or_copy_dir(&self, a: &Path, b: &Path) -> PalResult<sw_pal::traits::LinkKind> { self.inner.symlink_or_copy_dir(a, b) }
            fn file_lock_exclusive(&self, p: &Path, b: bool) -> PalResult<sw_pal::traits::FileLockGuard> { self.inner.file_lock_exclusive(p, b) }
        }
        let fail_ev_fs = Arc::new(FailEventsDirFs {
            inner: FaultFs::wrap(real_fs()),
            fail_dir: bad_ev_dir,
        });
        let p_eng_fail = platform()
            .env(make_isolated_env(tmp_eng.path()))
            .fs(fail_ev_fs)
            .clock(Arc::new(FakeClock::default()))
            .instance_lock(Arc::new(OkLockFactory))
            .console(Arc::new(FakeConsoleFactory::new(ConsoleKind::Pty)))
            .handlers(Arc::new(FakeHandlerSpawner::default()))
            // 啟動先做一次裝置掃描（issue 435），事件引擎在其後才建立。
            .devices(Box::new(|_: DeviceSelection| -> Box<dyn DeviceSource> { Box::new(FakeDeviceSource::new(Vec::new()).0) }))
            .build();
        assert_eq!(run_inner(vec!["serialwrapd".into()], p_eng_fail, &Hooks::default()), 1);

        // 5) Windows caps 完整啟動至立即停止：驗證注入 windows-default-passthrough、windows_serial_console 與 serial_console_excludes。
        struct ImmediateStop;
        impl SignalWait for ImmediateStop {
            fn install(&self) -> PalResult<()> { Ok(()) }
            fn wait_stop(&self, _rx: crossbeam_channel::Receiver<()>) {}
        }
        struct IdleListener;
        impl RpcListener for IdleListener {
            fn accept(&mut self, _t: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> { Ok(None) }
            fn close(self: Box<Self>) {}
        }
        struct IdleListenerFactory;
        impl RpcListenerFactory for IdleListenerFactory {
            fn bind(&self, _: &EndpointSpec, _: &ListenOptions) -> PalResult<Box<dyn RpcListener>> {
                Ok(Box::new(IdleListener))
            }
        }
        let tmp_win = tempfile::tempdir().unwrap();
        let win_cfg_dir = tmp_win.path().join("config");
        std::fs::create_dir_all(&win_cfg_dir).unwrap();
        std::fs::write(
            win_cfg_dir.join("config.yaml"),
            "windows:\n  exclude_coms:\n    - COM22\n  serial_console:\n    usb-dut:\n      console_port: COM22\n      peer_port: COM23\n",
        )
        .unwrap();
        let captured_excludes: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let excludes_out = Arc::clone(&captured_excludes);
        let win_env = FakeSysEnv::builder()
            .var("USERPROFILE", tmp_win.path().join("h").to_string_lossy().as_ref())
            .var("SERIALWRAP_STATE_DIR", tmp_win.path().join("state").to_string_lossy().as_ref())
            .var("SERIALWRAP_RUN_DIR", tmp_win.path().join("run").to_string_lossy().as_ref())
            .var("SERIALWRAP_CONFIG_DIR", win_cfg_dir.to_string_lossy().as_ref())
            .var("SERIALWRAP_CONFIG", win_cfg_dir.join("config.yaml").to_string_lossy().as_ref())
            .var("SERIALWRAP_WAL_DIR", tmp_win.path().join("wal").to_string_lossy().as_ref())
            .var("SERIALWRAP_EVENTS_DIR", tmp_win.path().join("events.d").to_string_lossy().as_ref())
            .var("SERIALWRAP_EVENTS_RUNTIME_DIR", tmp_win.path().join("events-rt").to_string_lossy().as_ref())
            .var("SERIALWRAP_BY_ID_DIR", tmp_win.path().join("by-id").to_string_lossy().as_ref())
            .var("SERIALWRAP_BY_PATH_DIR", tmp_win.path().join("by-path").to_string_lossy().as_ref())
            .var("SERIALWRAP_ENDPOINT", "tcp://127.0.0.1:48799")
            .build();
        let p_win_run = platform()
            .caps(windows_caps())
            .env(win_env)
            .fs(FaultFs::wrap(real_fs()))
            .clock(Arc::new(FakeClock::default()))
            .procs(FakeProcScan::new(Vec::new()))
            .instance_lock(Arc::new(OkLockFactory))
            .rpc_listen(Arc::new(IdleListenerFactory))
            .console(Arc::new(FakeConsoleFactory::new(ConsoleKind::TcpTelnet)))
            .signals(Arc::new(ImmediateStop))
            .handlers(Arc::new(FakeHandlerSpawner::default()))
            .devices(Box::new(move |sel: DeviceSelection| -> Box<dyn DeviceSource> {
                *excludes_out.lock().unwrap() = sel.exclude_coms;
                Box::new(FakeDeviceSource::new(Vec::new()).0)
            }))
            .build();
        let rc = run_inner(vec!["serialwrapd".into()], p_win_run, &Hooks::default());
        assert_eq!(rc, 0);
        let excludes = captured_excludes.lock().unwrap().clone();
        assert_eq!(excludes, vec!["COM22", "COM23"], "serial_console 兩端都須排除且不重複");
    }
}

/// P6 D-12：`windows.serial_console` 的 console／peer 埠（只在 `caps.com0com_console` 時生效）。
pub fn serial_console_excludes(cfg: &RuntimeConfig, caps: &Capabilities, warn: &dyn Fn(String)) -> Vec<String> {
    cfg.windows_console_excludes(caps.com0com_console, warn)
}
