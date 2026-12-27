//! `doctor` 子命令（P4-T13 原生承接；SC-25 `version_pairing`）。
//!
//! 逐項照 Python 基線 `sw_core/doctor_cmd.py`（P1 修正後）與 `inventory/07-platform-mgmt.md` §7.3 的
//! ok 判準、detail、fix 字串；清單順序與 advisory 集合見 [`run_doctor`]。
//! `python`／`pyyaml`／`pyserial` 的檢查對象改為 release manifest 的 daemon runtime（Rust CLI 本身不是 Python；
//! 登記為 SC-25 附註，見 `contracts/behavior_changes.yaml`）。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::argparse::Namespace;
use crate::assets::PROFILE_ASSETS;
use crate::client;
use crate::ctx::CliCtx;
use crate::endpoint_resolve::{self, EndpointArgs};
use crate::install_layout::{self, LayoutError};
use crate::output;
use crate::pairing::{pairing_item, safe_component_path};
use sw_pal::device_source::windows_model::{read_bt_ports, SERIALCOMM_KEY};
use sw_pal::device_source::windows_usb::{UsbExclusion, WindowsUsbFilter};
use sw_pal::{PalErrorKind, PalPathFlavor};
use sw_proto::config_types::RuntimeConfig;
use sw_proto::pycompat::py_strip;
use sw_proto::pyfmt::py_str;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::pypath::{self, HomeLookup, PathFlavor};
use sw_proto::release_manifest::ReleaseManifest;
use sw_proto::runtime_paths::resolve_wal_dir;
use sw_proto::yaml11::{self, py_str_of, py_truthy_of, YValue};

/// 單一 doctor 項目（輸出形狀：`check`、`ok`、`detail`、`fix`、`advisory`，外加 `extra` 的額外鍵）。
pub struct Check {
    pub check: &'static str,
    pub ok: bool,
    pub detail: String,
    /// `ok` 時為空字串（輸出 `""`）；不 ok 時為修復提示。
    pub fix: Option<String>,
    pub advisory: bool,
    pub extra: PyDict,
}

/// Linux advisory 集合（`DOCTOR_ADVISORY_CHECKS`，逐字對照 Python 基線）。
pub const DOCTOR_ADVISORY_CHECKS: &[&str] = &[
    "systemd",
    "wsl_systemd",
    "devices",
    "other_serialwrap_installs",
    "wal_dir",
    "serialwrap_minicom_on_path",
    "jq_on_path",
    "minicom_on_path",
    "profile_bootloader_prompts",
    "profile_template_fields",
    "daemon_code_current",
];

/// Windows advisory 集合（`DOCTOR_ADVISORY_CHECKS_WIN`，逐字對照 Python 基線）。
pub const DOCTOR_ADVISORY_CHECKS_WIN: &[&str] = &[
    "serialwrap_on_path",
    "serialwrapd_on_path",
    "daemon_endpoint",
    "devices",
    "other_serialwrap_installs",
    "wal_dir",
    "profile_bootloader_prompts",
    "profile_template_fields",
    "daemon_code_current",
];

/// Python daemon 退役 manifest 下改為 advisory 通過的 runtime 檢查（D2 (a)、BC-29）；名稱與順序不變。
const RETIRED_RUNTIME_CHECKS: &[&str] = &["python", "pyyaml"];
/// 退役 manifest 下 `python`／`pyyaml` 的 detail（BC-29）。
const DETAIL_PYTHON_DAEMON_RETIRED: &str = "python daemon retired";
/// daemon runtime 無法定位時的修復提示（python／pyyaml／pyserial 共用）。
const FIX_REINSTALL: &str = "重新安裝發佈組合（serialwrap setup）";
/// `version_pairing` 不一致的修復提示（逐字照 Python `_check_version_pairing`）。
const FIX_PAIRING: &str = "以同一發佈組合（bundle）重新安裝 CLI 與 daemon，使 release-manifest.json 與各檔案一致（detail 列出不符項）";
/// 只缺 daemon（`daemon_unreachable`）時的修復提示（逐字照 Python）。
const FIX_UNREACHABLE: &str = "serialwrap daemon start（或 service start）後重跑 doctor";
/// `daemon_code_current` 指紋不符或舊 daemon 未回報時的提示（逐字照 Python）。
const FIX_DAEMON_CODE_CURRENT: &str = "serialwrap service restart（或 serialwrap setup，指紋不符時會自動重啟 systemd 服務；on-demand 模式：serialwrap daemon stop 後 serialwrap daemon start）；serialwrap daemon status 的 code_path 可看 daemon 載入的是哪份安裝";
/// 本 CLI 目前 Python 3.10 下限（`sys.version_info >= (3, 10)`）。
const PY_MIN: (i64, i64) = (3, 10);
/// daemon runtime 的 Python 版本查詢 argv（`-I -c`，逐字）。
pub const PY_VERSION_CODE: &str = "import sys;print('%d.%d.%d'%sys.version_info[:3])";
pub const PYYAML_CODE: &str = "import yaml;print(getattr(yaml,'__version__','已安裝'))";
pub const PYSERIAL_CODE: &str = "import serial;print(getattr(serial,'__version__','已安裝'))";
/// `health.status` 的固定逾時（秒）；doctor 不讀 `--timeout`／`--retries`（01 §4.6）。
const HEALTH_TIMEOUT_S: f64 = 2.0;

// ---- 07 §7.3 固定字串常數（逐列對照；detail／fix 逐字不得改動，A/B 與單元測試已鎖字串）----
/// `python`：版本低於 3.10 的 fix（07 §7.3）。
const FIX_PY_VERSION: &str = "需 Python ≥ 3.10";
/// `pyyaml`：匯入失敗的 fix（07 §7.3）。
const FIX_PYYAML: &str = "安裝 PyYAML（pipx 安裝會自動帶入）";
/// `pyserial`（win）：匯入失敗的 fix（07 §7.3）。
const FIX_PYSERIAL: &str = "安裝 pyserial（pipx 於 Windows 自動帶入；release exe 已內嵌）";
/// `pyyaml`／`pyserial`：匯入失敗的 detail（07 §7.3）。
const DETAIL_NOT_INSTALLED: &str = "未安裝";
/// `<name>_on_path`：找不到時的 detail（07 §7.3）。
const DETAIL_NOT_FOUND: &str = "找不到";
/// `<name>_on_path`：Windows fix（07 §7.3）。
const FIX_PATH_WINDOWS: &str = "將 serialwrap.exe / serialwrapd.exe 所在目錄加入 PATH";
/// `<name>_on_path`：Linux 預設 fix（07 §7.3）。
const FIX_PATH_LINUX: &str = "確認 ~/.local/bin 在 PATH（pipx ensurepath）";
/// `other_serialwrap_installs`：無安裝（07 §7.3）。
const DETAIL_OTHER_NONE: &str = "PATH 上找不到 serialwrap（可能以絕對路徑呼叫）";
/// `other_serialwrap_installs`：單一安裝（07 §7.3）。
const DETAIL_OTHER_SINGLE: &str = "僅偵測到目前這份";
/// `other_serialwrap_installs`：--version 取得失敗（07 §7.3）。
const DETAIL_VERSION_UNAVAILABLE: &str = "無法取得";
/// `other_serialwrap_installs`：多版本不一致 fix（07 §7.3）。
const FIX_OTHER_INSTALLS: &str = "確認各安裝版本一致，或統一改呼叫同一份（建議 pipx 系統安裝／以絕對路徑或 SERIALWRAP_ENDPOINT 釘住）";
/// `dialout`：ok detail（07 §7.3）。
const DETAIL_DIALOUT_OK: &str = "已在 dialout 群組";
/// `dialout`：not ok detail（07 §7.3）。
const DETAIL_DIALOUT_NO: &str = "不在 dialout 群組";
/// `dialout`：fix（07 §7.3）。
const FIX_DIALOUT: &str = "sudo usermod -aG dialout $USER（之後重新登入）";
/// `systemd`：ok detail（07 §7.3）。
const DETAIL_SYSTEMD_OK: &str = "systemd 為 init";
/// `systemd`：not ok detail（07 §7.3）。
const DETAIL_SYSTEMD_NONE: &str = "未偵測到 systemd";
/// `systemd`：fix（07 §7.3）。
const FIX_SYSTEMD: &str =
    "WSL 可於 /etc/wsl.conf 設 [boot] systemd=true 後 wsl --shutdown（on-demand 模式可忽略）";
/// `single_daemon`：fix（07 §7.3）。
const FIX_SINGLE_DAEMON: &str =
    "停掉多餘 daemon（serialwrap service stop；並檢查 systemd-user 與 system 是否同時在跑）";
/// `single_daemon`：多開後綴（07 §7.3）。
const DETAIL_MULTI_OPEN: &str = "（偵測到多開）";
/// `endpoint_reachable`：解析失敗（07 §7.3）。
const DETAIL_ENDPOINT_NOT_RESOLVED: &str = "無法解析本 client 的 endpoint（解析失敗），略過";
/// `endpoint_reachable`：未知 socket（07 §7.3）。
const DETAIL_SOCKET_UNKNOWN: &str = "未知（無法從 /proc 讀出 --socket）";
/// `endpoint_reachable`：預設來源標籤（07 §7.3）。
const DETAIL_SOURCE_DEFAULT: &str = "預設（SOCKET_PATH，受 SERIALWRAP_STATE_DIR/XDG 環境變數影響）";
/// `endpoint_reachable`：連不上 fix（07 §7.3）。
const FIX_ENDPOINT_UNREACHABLE: &str = "確認本 client 的 SERIALWRAP_STATE_DIR/config.yaml 是否與該 daemon 一致（可用 --socket/--endpoint 明確指定該路徑繞過解析；daemon 若為 #173 修正後版本，重啟一次即會把實際 socket 同步寫回 config.yaml）";
/// `daemon_endpoint`：可連（07 §7.3）。
const DETAIL_REACHABLE: &str = "可連";
/// `daemon_endpoint`：未在跑（07 §7.3）。
const DETAIL_NOT_RUNNING: &str = "未在跑";
/// `daemon_endpoint`：fix（07 §7.3）。
const FIX_DAEMON_ENDPOINT: &str =
    "serialwrap daemon start（或 serialwrapd.exe --socket tcp://127.0.0.1:48700）";
/// `wal_writable`：略過 detail（07 §7.3）。
const DETAIL_WAL_NOT_REPORTED: &str =
    "daemon 未在跑、無法連線，或為不回報 wal 健康欄位的舊版 daemon；略過";
/// `wal_writable`：目錄不存在原因（07 §7.3）。
const REASON_DIR_MISSING: &str = "目錄不存在";
/// `wal_writable`：目錄不可寫原因（07 §7.3）。
const REASON_DIR_NOT_WRITABLE: &str = "目錄不可寫";
/// `wal_writable`：原因未知（07 §7.3）。
const REASON_UNKNOWN: &str = "未知";
/// `profile_bootloader_prompts`：資產不可讀（07 §7.3）。
const DETAIL_ASSET_UNREADABLE: &str = "資產不可讀，略過";
/// `profile_bootloader_prompts`：一致（07 §7.3）。
const DETAIL_MATCHES_ASSET: &str = "與出貨資產一致";
/// `devices`（Linux）：目錄無法讀取（07 §7.3）。
const DETAIL_UNREADABLE_DIR: &str = "無法讀取";
/// `devices`（Linux）：fix（07 §7.3）。
const FIX_DEVICES_LINUX: &str =
    "確認 USB-serial 已接上且有 /dev/serial/by-id/* （或設 SERIALWRAP_BY_ID_DIR）";
/// `devices`（Windows）：登錄讀取失敗（07 §7.3）。
const DETAIL_SERIALCOMM_FAILED: &str = "無法讀取 SERIALCOMM";
/// `devices`（Windows）：fix（ok 與 not ok 共用）（07 §7.3）。
const FIX_DEVICES_WINDOWS: &str =
    "確認 USB-serial 已接上並出現在裝置管理員（藍牙 COM 會被自動排除）";
/// `wsl_systemd`：非 WSL（07 §7.3）。
const DETAIL_NON_WSL: &str = "非 WSL 環境";
/// `wsl_systemd`：ok detail（07 §7.3）。
const DETAIL_WSL_SYSTEMD_OK: &str = "WSL 已啟用 systemd";
/// `wsl_systemd`：not ok detail（07 §7.3）。
const DETAIL_WSL_SYSTEMD_NONE: &str = "WSL 未啟用 systemd";
/// `wsl_systemd`：fix（07 §7.3）。
const FIX_WSL_SYSTEMD: &str =
    "於 /etc/wsl.conf 設 [boot] systemd=true 後 wsl --shutdown（on-demand 模式可忽略）";
/// `serialwrap_minicom_on_path`：fix（07 §7.3）。
const FIX_MINICOM_WRAPPER: &str = "執行 `serialwrap setup` 物化 minicom wrapper 到 ~/.local/bin（並確認該目錄在 PATH，可用 pipx ensurepath）；human console 一律經 serialwrap-minicom COMx，勿直接對 tty 開 minicom（避免與 daemon two-reader 衝突）";
/// `jq_on_path`：fix（07 §7.3）。
const FIX_JQ: &str = "安裝 jq（Debian/Ubuntu/Mint: sudo apt install jq）——serialwrap-minicom wrapper 解析 session 狀態需要";
/// `minicom_on_path`：fix（07 §7.3）。
const FIX_MINICOM: &str = "安裝 minicom（Debian/Ubuntu/Mint: sudo apt install minicom）";
/// `wal_dir`：daemon 與有效 config WAL_DIR 不一致 fix。
const FIX_WAL_DIR_MISMATCH: &str = concat!(
    "請在 daemon 實際讀取的 config.yaml 設頂層 wal_dir（相對路徑以 config.yaml 所在目錄為基準，",
    "支援 ~），再重新啟動 daemon；SERIALWRAP_WAL_DIR 仍可在 daemon 啟動環境中覆寫此值。",
    "查詢一律以 `serialwrap daemon status` 的 wal_path 為準"
);
/// `wal_writable`：不可寫 fix（07 §7.3）。
const FIX_WAL_WRITABLE: &str = concat!(
    "確認沒有外部工具刪除該目錄（已知案例：testpilot 的 clean_wal() 會 rmtree ",
    "硬編路徑 /tmp/serialwrap/wal，見 hamanpaul/testpilot-core#36）。daemon 會在",
    "下一次寫入時自動重建目錄續寫，但消失期間的紀錄無法復原；需要持久稽核請在 ",
    "config.yaml 設 wal_dir 指向非 /tmp 的路徑，重啟後再以 `serialwrap daemon status` ",
    "確認 wal_path",
);
/// `profile_bootloader_prompts`：缺 bootloader_prompts fix（07 §7.3）。
const FIX_PROFILE_PROMPTS: &str = concat!(
    "重新物化資產或手動補上：備份現有檔後執行 `serialwrap setup`，",
    "或把 sw_core/assets/profiles/default.yaml 對應 template 的 bootloader_prompts 段落補進線上檔",
);
/// `profile_template_fields`：缺欄位 fix（逐字照 Python `_check_profile_template_fields`；p290 的受控補欄例外另行處理）。
const FIX_PROFILE_TEMPLATE_FIELDS: &str = concat!(
    "setup 不覆寫既有 profile，升級後新增的欄位要手動補：備份線上檔後，參照出貨資產 ",
    "sw_core/assets/profiles/default.yaml 把缺的欄位補進對應 template；p290 的受控補欄例外由 setup 處理，",
    "其餘欄位仍需手動補，再 serialwrap service restart（on-demand：daemon stop 後 daemon start）；",
    "刻意不用的欄位可忽略本項",
);
// ---- Rust 側契約字串（07 §7.3 之外）----
/// `python`／`pyyaml`／`pyserial` 共用的 daemon runtime 逐項說明前綴（07 §7.3 之外，Rust CLI 專屬）。
const DETAIL_UNLOCATABLE_PREFIX: &str = "無法定位 daemon Python runtime";
const DETAIL_UNRUNNABLE_PREFIX: &str = "無法執行 daemon Python runtime";
const REASON_NO_MANIFEST: &str = "找不到 release manifest";
const REASON_TIMEOUT: &str = "逾時（5 s）";
const RUNTIME_TIMEOUT: Duration = Duration::from_secs(5);
const KEY_RUNTIME_PATH: &str = "components.daemon.runtime.path";
/// `load_release_manifest` 無法讀取或 JSON 無效時的 key（Python 基線同形）。
const KEY_UNREADABLE: &str = "unreadable";

/// release manifest 的定位結果（`version_pairing` 與 daemon runtime 檢查共用）。
enum ManifestState {
    /// 找不到 manifest：不附加 `version_pairing`。
    Missing,
    /// 找到但驗證失敗：`key` 為 Python `invalid release manifest: <key>` 的 key。
    Invalid { key: String },
    /// 驗證通過。
    Valid {
        dir: PathBuf,
        manifest: ReleaseManifest,
    },
}

/// Stage 2 Windows daemon 是 Rust；Python runtime／PyYAML 仍供 CLI delegate 使用，pyserial 則不再是 daemon 需求。
fn stage2_rust_daemon(state: &ManifestState) -> bool {
    let ManifestState::Valid { manifest, .. } = state else {
        return false;
    };
    if manifest.stage != "rust-2" {
        return false;
    }
    let Some(PyValue::Dict(components)) = manifest.raw.get("components") else {
        return false;
    };
    let Some(PyValue::Dict(daemon)) = components.get("daemon") else {
        return false;
    };
    matches!(daemon.get("implementation"), Some(PyValue::Str(value)) if value == "rust")
}

/// `sw_proto::pypath` 所需的 home 查詢（與 `endpoint_resolve` 相同語意）。
struct EnvHome<'a>(&'a dyn sw_pal::SysEnv);

impl HomeLookup for EnvHome<'_> {
    fn current_user_home(&self) -> Option<String> {
        self.0.current_user_home()
    }
    fn user_home(&self, user: &str) -> Option<String> {
        self.0.user_home(user)
    }
}

fn flavor_of(ctx: &CliCtx) -> PathFlavor {
    match ctx.p.caps.path_flavor {
        PalPathFlavor::Posix => PathFlavor::Posix,
        PalPathFlavor::Windows => PathFlavor::Windows,
    }
}

/// Python `bool(v)`：缺值（None）與 `PyValue` 的真值判定。
fn truthy(value: Option<&PyValue>) -> bool {
    match value {
        None | Some(PyValue::Null) => false,
        Some(PyValue::Bool(b)) => *b,
        Some(PyValue::Int(sw_proto::pyjson::PyInt::Small(n))) => *n != 0,
        Some(PyValue::Int(sw_proto::pyjson::PyInt::Big(s))) => !s.is_empty() && s != "0",
        Some(PyValue::Float(f)) => *f != 0.0,
        Some(PyValue::Str(s)) => !s.is_empty(),
        Some(PyValue::List(items)) => !items.is_empty(),
        Some(PyValue::Dict(d)) => !d.0.is_empty(),
    }
}

/// Python `str(v)`；缺值（None）為 `"None"`。
fn str_of(value: Option<&PyValue>) -> String {
    match value {
        None => "None".to_string(),
        Some(v) => py_str(v),
    }
}

/// Python `int(v or 0)`：無法轉為整數者視為 0（doctor 永不拋例外）。
fn int_or_zero(value: Option<&PyValue>) -> i128 {
    match value {
        Some(PyValue::Int(PyInt::Small(n))) => *n,
        Some(PyValue::Bool(b)) => i128::from(*b),
        Some(PyValue::Float(f)) => *f as i128,
        Some(PyValue::Str(s)) => s.trim().parse::<i128>().unwrap_or(0),
        _ => 0,
    }
}

/// 讀取 `SERIALWRAP_BY_ID_DIR`（`_env_path` 語意：空白視為未設定，並 `expanduser`）。
fn by_id_dir(ctx: &CliCtx) -> String {
    let raw = ctx
        .env
        .get("SERIALWRAP_BY_ID_DIR")
        .filter(|value| !py_strip(value).is_empty())
        .unwrap_or("/dev/serial/by-id");
    pypath::expanduser(flavor_of(ctx), raw, &ctx.env, &EnvHome(ctx.p.env.as_ref()))
}

/// config.yaml 的 `socket_path`（非空字串才採用；Python `cfg_sock` 的 truthy 語意）。
fn cfg_socket(ctx: &CliCtx) -> Option<String> {
    let rc = endpoint_resolve::safe_runtime_config(ctx)?;
    match rc.socket_path() {
        Some(YValue::Str(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// `endpoint = cfg_sock or _local_default_endpoint()`（`wal_dir`、`wal_writable` 共用，無 dangling fallback）。
fn plain_endpoint(ctx: &CliCtx) -> String {
    cfg_socket(ctx).unwrap_or_else(|| endpoint_resolve::local_default_endpoint(ctx))
}

/// `health.status`（2 s 固定逾時）；失敗一律回空字典（doctor 永不拋例外）。
fn health_status(ctx: &CliCtx, endpoint: &str) -> PyDict {
    client::call(
        ctx,
        endpoint,
        "health.status",
        &PyValue::Dict(PyDict::new()),
        HEALTH_TIMEOUT_S,
        &PyInt::Small(0),
    )
    .map(|outcome| outcome.resp)
    .unwrap_or_else(|_| PyDict::new())
}

/// `daemon_code_current`（advisory）：以本機 bundle manifest 指紋比對 daemon `health.ping`。
fn check_daemon_code_current(ctx: &mut CliCtx, state: &ManifestState) -> Check {
    // 比照 Python `_resolve_default_endpoint_with_source`：不套用 CLI 的 --bench，並沿用
    // config socket 失聯時的 canonical fallback 與 Windows 非 TCP endpoint 過濾。
    let endpoint = endpoint_resolve::resolve_endpoint_info(
        ctx,
        &EndpointArgs {
            endpoint: None,
            socket: None,
            bench: None,
        },
    )
    .ok()
    .map(|resolved| resolved.endpoint);
    let response = endpoint.and_then(|endpoint| {
        client::call(
            ctx,
            &endpoint,
            "health.ping",
            &PyValue::Dict(PyDict::new()),
            HEALTH_TIMEOUT_S,
            &PyInt::Small(0),
        )
        .ok()
        .map(|outcome| outcome.resp)
    });
    let Some(response) = response.filter(|response| truthy(response.get("ok"))) else {
        return Check {
            check: "daemon_code_current",
            ok: true,
            detail: "daemon 未在跑或無法連線，略過".to_string(),
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    };

    let installed = match state {
        ManifestState::Valid { manifest, .. } => manifest.code_fingerprint().map(str::to_string),
        // 執行檔被複製離開 manifest 時，仍用編譯期印入的同一份 bundle 指紋。
        // 開發建置沒有該指紋，維持「無法計算」。manifest 損壞不改用編譯期值。
        ManifestState::Missing => install_layout::embedded_bundle_fingerprint(),
        ManifestState::Invalid { .. } => None,
    };
    let Some(installed) = installed.filter(|fingerprint| !fingerprint.is_empty()) else {
        return Check {
            check: "daemon_code_current",
            ok: true,
            detail: "本行程無法計算程式碼指紋，略過".to_string(),
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    };

    let daemon_fingerprint = match response.get("code_fingerprint") {
        Some(PyValue::Str(fingerprint)) => Some(fingerprint.as_str()),
        _ => None,
    };
    if daemon_fingerprint == Some(installed.as_str()) {
        return Check {
            check: "daemon_code_current",
            ok: true,
            detail: format!("daemon 與目前安裝的程式碼相同（code {installed}）"),
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    }

    let shown = daemon_fingerprint
        .filter(|fingerprint| !fingerprint.is_empty())
        .unwrap_or("未回報（升級前的舊版 daemon）");
    Check {
        check: "daemon_code_current",
        ok: false,
        detail: format!("daemon 載入的程式碼（code {shown}）與目前安裝的（code {installed}）不同"),
        fix: Some(FIX_DAEMON_CODE_CURRENT.to_string()),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// 掃描本機 serialwrapd（依 pid 排序；掃描失敗視為無行程，與 `detect_multi_open` 的 OSError 分支一致）。
fn daemon_instances(ctx: &CliCtx) -> Vec<sw_pal::DaemonProc> {
    let mut daemons = ctx.p.procs.serialwrapd_instances().unwrap_or_default();
    daemons.sort_by_key(|daemon| daemon.pid);
    daemons
}

/// 定位並驗證 release manifest（`find_release_manifest` + `load_release_manifest`）。
fn manifest_state(ctx: &CliCtx) -> ManifestState {
    match install_layout::locate_manifest(ctx) {
        Ok((path, manifest)) => match validate_manifest(&manifest.raw) {
            Ok(()) => ManifestState::Valid {
                dir: manifest_dir(&path),
                manifest,
            },
            Err(key) => ManifestState::Invalid { key },
        },
        Err(LayoutError::ManifestNotFound(_)) => ManifestState::Missing,
        Err(LayoutError::Parse { path, .. }) => ManifestState::Invalid {
            key: parse_failure_key(ctx, &path),
        },
        // 路徑存在但讀取失敗（權限、I/O）：Python 基線為 invalid release manifest: unreadable，不得視為未找到。
        Err(_) => ManifestState::Invalid {
            key: KEY_UNREADABLE.to_string(),
        },
    }
}

/// 解析失敗的 Python 同形 key：以位元組重跑 `load_release_manifest` 的結構驗證。
///
/// Windows 的 `current-release.json` 解析失敗不是 manifest，不可拿來重驗（否則會誤報 `schema_version`）。
fn parse_failure_key(ctx: &CliCtx, path: &Path) -> String {
    if path.file_name().and_then(|name| name.to_str()) == Some("current-release.json") {
        return KEY_UNREADABLE.to_string();
    }
    let Ok(bytes) = ctx.p.fs.read(path) else {
        return KEY_UNREADABLE.to_string();
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return KEY_UNREADABLE.to_string();
    };
    match sw_proto::pyjson::loads(&text) {
        Err(_) => KEY_UNREADABLE.to_string(),
        Ok(PyValue::Dict(root)) => match validate_manifest(&root) {
            Err(key) => key,
            // 結構驗證通過、僅 sw_proto 嚴格解析拒絕：回報該可選欄位的 key（與 parse_manifest 同序）。
            Ok(()) => parse_only_rejection_key(&root),
        },
        Ok(_) => "root".to_string(),
    }
}

/// `sw_proto::parse_manifest` 比 Python 基線多出的嚴格規則（Python `load_release_manifest` 不檢查這些可選欄位）。
///
/// 回傳第一個違規欄位的 dotted key；無違規時回 `unreadable`（僅在解析失敗但無對應規則時出現，屬防禦性後備）。
fn parse_only_rejection_key(root: &PyDict) -> String {
    let state_schema = lookup(root, "components.daemon.state_schema");
    if matches!(state_schema, Some(value) if !matches!(value, PyValue::Str(_))) {
        return "components.daemon.state_schema".to_string();
    }
    // 與 parse_manifest 相同順序：code_fingerprint 在 task_xml 之前，且只用自己的 dotted key。
    let fingerprint = lookup(root, "components.daemon.code_fingerprint");
    if fingerprint_rejected(fingerprint) {
        return "components.daemon.code_fingerprint".to_string();
    }
    let task_xml = lookup(root, "components.supervisor.task_xml_template_sha256");
    let task_xml_bad = match task_xml {
        None => false,
        Some(PyValue::Str(digest)) => !is_lower_sha256_hex(digest),
        Some(_) => true,
    };
    if task_xml_bad {
        return "components.supervisor.task_xml_template_sha256".to_string();
    }
    KEY_UNREADABLE.to_string()
}

/// 64 位小寫十六進位（與 `sw_proto::release_manifest` 的 `is_sha256_hex` 相同）。
fn is_lower_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 12 位小寫十六進位；缺欄為合法（舊 manifest），型別錯誤或格式不符才拒絕。
fn fingerprint_rejected(value: Option<&PyValue>) -> bool {
    match value {
        None => false,
        Some(PyValue::Str(fingerprint)) => {
            fingerprint.len() != 12
                || !fingerprint
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
        Some(_) => true,
    }
}

fn manifest_dir(path: &Path) -> PathBuf {
    path.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// 巢狀字典取值（dotted path；中間節點非字典則為 None）。
fn lookup<'a>(root: &'a PyDict, dotted: &str) -> Option<&'a PyValue> {
    let mut parts = dotted.split('.');
    let mut node = root.get(parts.next()?)?;
    for part in parts {
        match node {
            PyValue::Dict(d) => node = d.get(part)?,
            _ => return None,
        }
    }
    Some(node)
}

fn is_nonempty_str(value: Option<&PyValue>) -> bool {
    matches!(value, Some(PyValue::Str(s)) if !s.trim().is_empty())
}

/// `sw_core/release_manifest.py` `load_release_manifest` 的結構驗證（逐步對照；回傳第一個不合法的 key）。
///
/// 帶 `retirement` 或 `stage == "3"` 的 manifest 改走 Stage 3 退役形狀（`validate_retired_manifest`，
/// 與 `contracts/release_manifest.schema.json` 的條件分支相同）；其餘 manifest 的驗證逐字不變。
fn validate_manifest(root: &PyDict) -> Result<(), String> {
    let retired_shape = root.get("retirement").is_some()
        || matches!(root.get("stage"), Some(PyValue::Str(stage)) if stage == "3");
    if retired_shape {
        return validate_retired_manifest(root);
    }
    const REQUIRED: &[(&str, &[&str])] = &[
        (
            "",
            &[
                "schema_version",
                "bundle_version",
                "stage",
                "created_at",
                "target",
                "git_revision",
                "contract_revision",
                "components",
                "pairing",
            ],
        ),
        (
            "components",
            &[
                "cli",
                "daemon",
                "python_cli_delegate",
                "assets",
                "supervisor",
            ],
        ),
        (
            "components.cli",
            &[
                "implementation",
                "version",
                "git_revision",
                "path",
                "sha256",
            ],
        ),
        (
            "components.daemon",
            &[
                "implementation",
                "version",
                "git_revision",
                "launcher",
                "entry",
                "runtime",
                "package",
            ],
        ),
        ("components.daemon.launcher", &["path", "sha256"]),
        (
            "components.daemon.runtime",
            &["path", "python_version", "sha256"],
        ),
        (
            "components.daemon.package",
            &["name", "version", "wheel_sha256", "tree_sha256"],
        ),
        ("components.python_cli_delegate", &["entry", "tree_sha256"]),
        (
            "components.assets",
            &["skill_sha256", "skill_windows_sha256", "profiles_sha256"],
        ),
        (
            "components.supervisor",
            &["default_mode", "definition_sha256"],
        ),
        ("pairing", &["rule", "cli_version", "daemon_version"]),
    ];
    const STR_LEAVES: &[&str] = &[
        "bundle_version",
        "stage",
        "created_at",
        "target",
        "git_revision",
        "contract_revision",
        "components.cli.implementation",
        "components.cli.version",
        "components.cli.git_revision",
        "components.cli.path",
        "components.cli.sha256",
        "components.daemon.implementation",
        "components.daemon.version",
        "components.daemon.git_revision",
        "components.daemon.launcher.path",
        "components.daemon.launcher.sha256",
        "components.daemon.runtime.path",
        "components.daemon.runtime.python_version",
        "components.daemon.runtime.sha256",
        "components.daemon.package.name",
        "components.daemon.package.version",
        "components.daemon.package.tree_sha256",
        "components.python_cli_delegate.tree_sha256",
        "components.assets.skill_sha256",
        "components.assets.skill_windows_sha256",
        "components.assets.profiles_sha256",
        "components.supervisor.default_mode",
        "components.supervisor.definition_sha256",
        "pairing.rule",
        "pairing.cli_version",
        "pairing.daemon_version",
    ];
    const LIST_LEAVES: &[&str] = &[
        "components.daemon.entry",
        "components.python_cli_delegate.entry",
    ];

    match root.get("schema_version") {
        Some(PyValue::Int(PyInt::Small(1))) => {}
        Some(PyValue::Float(f)) if *f == 1.0 => {}
        _ => return Err("schema_version".to_string()),
    }
    for (prefix, keys) in REQUIRED {
        let node: Option<&PyDict> = if prefix.is_empty() {
            Some(root)
        } else {
            match lookup(root, prefix) {
                Some(PyValue::Dict(d)) => Some(d),
                _ => None,
            }
        };
        let Some(node) = node else {
            return Err((*prefix).to_string());
        };
        for key in *keys {
            if !node.0.contains_key(*key) {
                return Err(if prefix.is_empty() {
                    (*key).to_string()
                } else {
                    format!("{prefix}.{key}")
                });
            }
        }
    }
    for dotted in STR_LEAVES {
        if !is_nonempty_str(lookup(root, dotted)) {
            return Err((*dotted).to_string());
        }
    }
    for dotted in LIST_LEAVES {
        let valid = match lookup(root, dotted) {
            Some(PyValue::List(items)) => {
                !items.is_empty() && items.iter().all(|item| is_nonempty_str(Some(item)))
            }
            _ => false,
        };
        if !valid {
            return Err((*dotted).to_string());
        }
    }
    let wheel = lookup(root, "components.daemon.package.wheel_sha256");
    if !matches!(wheel, None | Some(PyValue::Null)) && !is_nonempty_str(wheel) {
        return Err("components.daemon.package.wheel_sha256".to_string());
    }
    if !matches!(lookup(root, "pairing.rule"), Some(PyValue::Str(rule)) if rule == "exact") {
        return Err("pairing.rule".to_string());
    }
    Ok(())
}

/// Stage 3 Python daemon 退役形狀的結構驗證（T16A-8；回傳第一個不合法的 key）。
///
/// 必帶 `retirement`（恰為 `{"python_daemon":"removed"}`）且 `stage == "3"`；daemon 為 rust 且只有 launcher；
/// 不得有 `components.python_cli_delegate` 或 daemon 的 `entry`／`runtime`／`package`。
fn validate_retired_manifest(root: &PyDict) -> Result<(), String> {
    const REQUIRED: &[(&str, &[&str])] = &[
        (
            "",
            &[
                "schema_version",
                "bundle_version",
                "stage",
                "created_at",
                "target",
                "git_revision",
                "contract_revision",
                "retirement",
                "components",
                "pairing",
            ],
        ),
        ("retirement", &["python_daemon"]),
        ("components", &["cli", "daemon", "assets", "supervisor"]),
        (
            "components.cli",
            &[
                "implementation",
                "version",
                "git_revision",
                "path",
                "sha256",
            ],
        ),
        (
            "components.daemon",
            &["implementation", "version", "git_revision", "launcher"],
        ),
        ("components.daemon.launcher", &["path", "sha256"]),
        (
            "components.assets",
            &["skill_sha256", "skill_windows_sha256", "profiles_sha256"],
        ),
        (
            "components.supervisor",
            &["default_mode", "definition_sha256"],
        ),
        ("pairing", &["rule", "cli_version", "daemon_version"]),
    ];
    const FORBIDDEN: &[(&str, &str)] = &[
        ("components", "python_cli_delegate"),
        ("components.daemon", "entry"),
        ("components.daemon", "runtime"),
        ("components.daemon", "package"),
    ];
    const STR_LEAVES: &[&str] = &[
        "bundle_version",
        "stage",
        "created_at",
        "target",
        "git_revision",
        "contract_revision",
        "components.cli.implementation",
        "components.cli.version",
        "components.cli.git_revision",
        "components.cli.path",
        "components.cli.sha256",
        "components.daemon.implementation",
        "components.daemon.version",
        "components.daemon.git_revision",
        "components.daemon.launcher.path",
        "components.daemon.launcher.sha256",
        "components.assets.skill_sha256",
        "components.assets.skill_windows_sha256",
        "components.assets.profiles_sha256",
        "components.supervisor.default_mode",
        "components.supervisor.definition_sha256",
        "pairing.rule",
        "pairing.cli_version",
        "pairing.daemon_version",
    ];

    match root.get("schema_version") {
        Some(PyValue::Int(PyInt::Small(1))) => {}
        Some(PyValue::Float(f)) if *f == 1.0 => {}
        _ => return Err("schema_version".to_string()),
    }
    for (prefix, keys) in REQUIRED {
        let node: Option<&PyDict> = if prefix.is_empty() {
            Some(root)
        } else {
            match lookup(root, prefix) {
                Some(PyValue::Dict(d)) => Some(d),
                _ => None,
            }
        };
        let Some(node) = node else {
            return Err((*prefix).to_string());
        };
        for key in *keys {
            if !node.0.contains_key(*key) {
                return Err(if prefix.is_empty() {
                    (*key).to_string()
                } else {
                    format!("{prefix}.{key}")
                });
            }
        }
    }
    match lookup(root, "retirement") {
        Some(PyValue::Dict(marker)) if marker.0.len() == 1 => {}
        _ => return Err("retirement".to_string()),
    }
    if !matches!(lookup(root, "retirement.python_daemon"), Some(PyValue::Str(value)) if value == "removed")
    {
        return Err("retirement.python_daemon".to_string());
    }
    if !matches!(lookup(root, "stage"), Some(PyValue::Str(stage)) if stage == "3") {
        return Err("stage".to_string());
    }
    if !matches!(lookup(root, "components.daemon.implementation"), Some(PyValue::Str(value)) if value == "rust")
    {
        return Err("components.daemon.implementation".to_string());
    }
    for (prefix, key) in FORBIDDEN {
        if let Some(PyValue::Dict(node)) = lookup(root, prefix) {
            if node.0.contains_key(*key) {
                return Err(format!("{prefix}.{key}"));
            }
        }
    }
    for dotted in STR_LEAVES {
        if !is_nonempty_str(lookup(root, dotted)) {
            return Err((*dotted).to_string());
        }
    }
    if !matches!(lookup(root, "pairing.rule"), Some(PyValue::Str(rule)) if rule == "exact") {
        return Err("pairing.rule".to_string());
    }
    Ok(())
}

/// 已驗證的 manifest 帶 Python daemon 退役標記（D2 (a)）；Invalid／Missing 一律為 false（不降級為 advisory）。
fn python_daemon_retired(state: &ManifestState) -> bool {
    matches!(state, ManifestState::Valid { manifest, .. } if manifest.python_daemon_retired())
}

/// 退役 manifest 下的 `python`／`pyyaml`（BC-29）：不查 runtime，ok、advisory，detail 固定。
fn retired_runtime_check(name: &'static str) -> Check {
    Check {
        check: name,
        ok: true,
        detail: DETAIL_PYTHON_DAEMON_RETIRED.to_string(),
        fix: Some(String::new()),
        advisory: true,
        extra: PyDict::new(),
    }
}

/// daemon runtime 的定位結果：可執行路徑（字串），或無法定位的原因。
fn daemon_runtime(ctx: &CliCtx, state: &ManifestState) -> Result<String, String> {
    match state {
        ManifestState::Missing => Err(REASON_NO_MANIFEST.to_string()),
        ManifestState::Invalid { key } => Err(format!("invalid release manifest: {key}")),
        ManifestState::Valid { dir, manifest } => {
            let relative = match lookup(&manifest.raw, KEY_RUNTIME_PATH) {
                Some(PyValue::Str(s)) => s.replace('\\', "/"),
                _ => return Err(format!("invalid release manifest: {KEY_RUNTIME_PATH}")),
            };
            // 與 pairing 相同的 bundle 內相對路徑限制：絕對路徑或含 `..` 者不得執行（避免跑到 bundle 外的直譯器）。
            if !safe_component_path(&relative) {
                return Err(format!("invalid release manifest: {KEY_RUNTIME_PATH}"));
            }
            // 逐段接上（同 delegate::join_relative）：Windows 產生原生 `\\` 分隔，與 Python `Path(dir) / rel` 一致。
            let mut runtime = dir.clone();
            for segment in relative.split('/').filter(|segment| !segment.is_empty()) {
                runtime.push(segment);
            }
            if !ctx.p.fs.exists(&runtime) {
                return Err(format!("daemon runtime 不存在：{}", runtime.display()));
            }
            Ok(runtime.to_string_lossy().into_owned())
        }
    }
}

/// `-I -B -c <code>` 的執行結果；區分「有執行但 rc≠0」、「無法執行或逾時」（對應 07 §7.3 不同的 detail）。
#[derive(Clone)]
enum RuntimeRun {
    /// rc 0：stdout 去尾端空白。
    Output(String),
    /// 有執行但 rc≠0（例如模組匯入失敗）。
    NonZero(i32),
    /// spawn 失敗或逾時。
    Unrunnable(String),
}

/// 以 daemon runtime 執行 `-I -B -c <code>`（5 s），避免診斷時在 bundle 留下 pyc。
fn run_runtime(ctx: &CliCtx, runtime: &str, code: &str) -> RuntimeRun {
    run_probe(ctx.p.env.as_ref(), runtime, code, RUNTIME_TIMEOUT)
}

fn run_probe(env: &dyn sw_pal::SysEnv, runtime: &str, code: &str, timeout: Duration) -> RuntimeRun {
    let argv = vec![
        runtime.to_string(),
        "-I".to_string(),
        "-B".to_string(),
        "-c".to_string(),
        code.to_string(),
    ];
    match env.run(&argv, Some(timeout)) {
        Ok(out) if out.rc == 0 => RuntimeRun::Output(py_strip(&out.stdout).to_string()),
        // 逾時：POSIX／Windows 的 run 慣例為 rc -1 且 stderr 為 TIMEOUT。
        Ok(out) if out.rc == -1 && out.stderr == sw_pal::RUN_TIMEOUT_STDERR => {
            RuntimeRun::Unrunnable(REASON_TIMEOUT.to_string())
        }
        Ok(out) => RuntimeRun::NonZero(out.rc),
        Err(error) => RuntimeRun::Unrunnable(error.py_message),
    }
}

/// `python`：daemon runtime 的 Python 版本（`>= 3.10`）。
fn python_result(result: RuntimeRun) -> Check {
    match result {
        RuntimeRun::Output(version) => {
            let ok = version_at_least(&version, PY_MIN);
            Check {
                check: "python",
                ok,
                detail: version,
                fix: Some(if ok {
                    String::new()
                } else {
                    FIX_PY_VERSION.to_string()
                }),
                advisory: false,
                extra: PyDict::new(),
            }
        }
        RuntimeRun::NonZero(rc) => unrunnable("python", &format!("rc={rc}")),
        RuntimeRun::Unrunnable(reason) => unrunnable("python", &reason),
    }
}

/// `python` 等三項共用：daemon runtime 無法定位時的統一回報。
fn unlocatable(name: &'static str, reason: &str) -> Check {
    Check {
        check: name,
        ok: false,
        detail: format!("{DETAIL_UNLOCATABLE_PREFIX}（{reason}）"),
        fix: Some(FIX_REINSTALL.to_string()),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// daemon runtime 存在但無法執行（spawn 失敗、逾時或 python 版本查詢 rc≠0）。
fn unrunnable(name: &'static str, reason: &str) -> Check {
    Check {
        check: name,
        ok: false,
        detail: format!("{DETAIL_UNRUNNABLE_PREFIX}（{reason}）"),
        fix: Some(FIX_REINSTALL.to_string()),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// `pyyaml`／`pyserial`：以 daemon runtime 匯入模組；匯入失敗（rc≠0）回 `未安裝` 與 07 §7.3 安裝提示。
fn check_module(
    ctx: &CliCtx,
    state: &ManifestState,
    name: &'static str,
    code: &str,
    fix_hint: &'static str,
) -> Check {
    let runtime = match daemon_runtime(ctx, state) {
        Ok(runtime) => runtime,
        Err(reason) => return unlocatable(name, &reason),
    };
    module_result(name, run_runtime(ctx, &runtime, code), fix_hint)
}

fn module_result(name: &'static str, result: RuntimeRun, fix_hint: &str) -> Check {
    match result {
        RuntimeRun::Output(detail) => Check {
            check: name,
            ok: true,
            detail,
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        },
        RuntimeRun::NonZero(_) => Check {
            check: name,
            ok: false,
            detail: DETAIL_NOT_INSTALLED.to_string(),
            fix: Some(fix_hint.to_string()),
            advisory: false,
            extra: PyDict::new(),
        },
        RuntimeRun::Unrunnable(reason) => unrunnable(name, &reason),
    }
}

/// YD1：每項回傳自己的 rc／stdout／stderr；查版本失敗仍執行匯入。
pub const RUNTIME_PROBE_CODE: &str = include_str!("doctor_probe.py");

fn decode_probe(value: &PyValue) -> Option<RuntimeRun> {
    let PyValue::List(parts) = value else { return None; };
    let [PyValue::Int(PyInt::Small(rc)), PyValue::Str(out), PyValue::Str(err)] = parts.as_slice() else { return None; };
    let rc = i32::try_from(*rc).ok()?;
    Some(if rc == 0 { RuntimeRun::Output(py_strip(out).to_string()) }
        else if rc == -1 && err == sw_pal::RUN_TIMEOUT_STDERR { RuntimeRun::Unrunnable(REASON_TIMEOUT.to_string()) }
        else { RuntimeRun::NonZero(rc) })
}

#[inline(never)]
fn runtime_results(env: &dyn sw_pal::SysEnv, runtime: Result<String, String>) -> [Check; 2] {
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(reason) => return [unlocatable("python", &reason), unlocatable("pyyaml", &reason)],
    };
    let argv = vec![runtime, "-I".into(), "-B".into(), "-c".into(), RUNTIME_PROBE_CODE.into()];
    // 合併擷取保留逾時前已 flush 的快照；未完成的項目仍用原來五秒逾時結果。
    let (text, fallback) = match env.run_merged(&argv, Some(RUNTIME_TIMEOUT)) {
        Ok(out) if out.rc == 0 => (out.stdout, RuntimeRun::Unrunnable("invalid runtime probe output".into())),
        Ok(out) if out.rc == -1 && out.stderr == sw_pal::RUN_TIMEOUT_STDERR =>
            (out.stdout, RuntimeRun::Unrunnable(REASON_TIMEOUT.into())),
        Ok(out) => (String::new(), RuntimeRun::NonZero(out.rc)),
        Err(error) => (String::new(), RuntimeRun::Unrunnable(error.py_message)),
    };
    let pair = text.lines().rev().find_map(|line| {
        let PyValue::List(rows) = sw_proto::pyjson::loads(line).ok()? else { return None; };
        let [python, yaml] = rows.as_slice() else { return None; };
        Some([decode_probe(python).unwrap_or_else(|| fallback.clone()),
              decode_probe(yaml).unwrap_or_else(|| fallback.clone())])
    }).unwrap_or_else(|| [fallback.clone(), fallback]);
    let [python, yaml] = pair;
    [python_result(python), module_result("pyyaml", yaml, FIX_PYYAML)]
}

/// 解析 `"主.次.修"`（或以點分隔的前綴）是否 ≥ `min`。
fn version_at_least(text: &str, min: (i64, i64)) -> bool {
    let mut parts = text.split('.').map(|part| part.trim().parse::<i64>());
    let major = parts.next().and_then(Result::ok);
    let minor = parts.next().and_then(Result::ok);
    match (major, minor) {
        (Some(major), Some(minor)) => (major, minor) >= min,
        _ => false,
    }
}

/// `<name>_on_path`：`which(name)` 命中即 ok（detail 為路徑或 `找不到`）。
fn check_on_path(ctx: &CliCtx, name: &str, check: &'static str, fix_hint: &str) -> Check {
    let path = ctx.p.env.which(name);
    let ok = path.is_some();
    Check {
        check,
        ok,
        detail: path
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| DETAIL_NOT_FOUND.to_string()),
        fix: Some(if ok {
            String::new()
        } else {
            fix_hint.to_string()
        }),
        advisory: false,
        extra: PyDict::new(),
    }
}

fn check_serialwrap_on_path(ctx: &CliCtx, windows: bool) -> Check {
    check_on_path(ctx, "serialwrap", "serialwrap_on_path", path_hint(windows))
}

fn check_serialwrapd_on_path(ctx: &CliCtx, windows: bool) -> Check {
    check_on_path(
        ctx,
        "serialwrapd",
        "serialwrapd_on_path",
        path_hint(windows),
    )
}

fn path_hint(windows: bool) -> &'static str {
    if windows {
        FIX_PATH_WINDOWS
    } else {
        FIX_PATH_LINUX
    }
}

/// `other_serialwrap_installs`：多份安裝且版本不一致時 not ok（不同版本以 `；` 串接）。
fn check_other_installs(ctx: &CliCtx) -> Check {
    let paths = ctx.p.env.which_all("serialwrap");
    if paths.len() <= 1 {
        let detail = if paths.is_empty() {
            DETAIL_OTHER_NONE.to_string()
        } else {
            DETAIL_OTHER_SINGLE.to_string()
        };
        return Check {
            check: "other_serialwrap_installs",
            ok: true,
            detail,
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    }
    let mut versions: Vec<String> = Vec::new();
    let mut entries: Vec<String> = Vec::new();
    for path in &paths {
        let program = path.to_string_lossy().into_owned();
        let argv = vec![program.clone(), "--version".to_string()];
        let version = match ctx.p.env.run(&argv, Some(Duration::from_secs(2))) {
            Ok(out) if out.rc == 0 && !py_strip(&out.stdout).is_empty() => {
                py_strip(&out.stdout).to_string()
            }
            _ => DETAIL_VERSION_UNAVAILABLE.to_string(),
        };
        entries.push(format!("{program}={version}"));
        versions.push(version);
    }
    let distinct: HashSet<&String> = versions.iter().collect();
    let ok = distinct.len() == 1;
    Check {
        check: "other_serialwrap_installs",
        ok,
        detail: entries.join("；"),
        fix: Some(if ok {
            String::new()
        } else {
            FIX_OTHER_INSTALLS.to_string()
        }),
        advisory: false,
        extra: PyDict::new(),
    }
}

fn check_dialout(ctx: &CliCtx) -> Check {
    let ok = ctx.p.env.user_in_group("dialout");
    Check {
        check: "dialout",
        ok,
        detail: if ok {
            DETAIL_DIALOUT_OK.to_string()
        } else {
            DETAIL_DIALOUT_NO.to_string()
        },
        fix: Some(if ok {
            String::new()
        } else {
            FIX_DIALOUT.to_string()
        }),
        advisory: false,
        extra: PyDict::new(),
    }
}

fn check_systemd(ctx: &CliCtx) -> Check {
    let ok = ctx.p.env.has_systemd();
    Check {
        check: "systemd",
        ok,
        detail: if ok {
            DETAIL_SYSTEMD_OK.to_string()
        } else {
            DETAIL_SYSTEMD_NONE.to_string()
        },
        fix: Some(if ok {
            String::new()
        } else {
            FIX_SYSTEMD.to_string()
        }),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// `supervision_mode`：恆 ok；detail 為 config.yaml 的 `supervision_mode`，缺省為 `on-demand`。
fn check_supervision_mode(ctx: &CliCtx) -> Check {
    let mode = endpoint_resolve::safe_runtime_config(ctx)
        .and_then(|rc| rc.mode().cloned())
        .filter(py_truthy_of)
        .map(|value| py_str_of(&value))
        .unwrap_or_else(|| "on-demand".to_string());
    Check {
        check: "supervision_mode",
        ok: true,
        detail: mode,
        fix: Some(String::new()),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// `single_daemon`：同機 serialwrapd 多開（>1）即 not ok。
fn check_single_daemon(ctx: &CliCtx) -> Check {
    let mut pids = daemon_instances(ctx).into_iter().map(|d| d.pid).collect::<Vec<_>>();
    pids.extend(ctx.p.procs.stopping_serialwrapd());
    pids.sort_unstable();
    pids.dedup();
    let probes = pids.into_iter().map(|pid| (pid, ctx.p.procs.stop_probe(pid)))
        .filter(|(_, probe)| probe.status != "stopped").collect::<Vec<_>>();
    let stuck = probes.iter().filter(|(_, probe)| probe.stuck_after_kill()).collect::<Vec<_>>();
    let count = probes.len() - stuck.len();
    let multi_open = count > 1;
    let mut extra = PyDict::new();
    let mut detail = format!("{count} 個 serialwrapd 在跑{}", if multi_open { DETAIL_MULTI_OPEN } else { "" });
    let fix = if stuck.is_empty() {
        if multi_open { FIX_SINGLE_DAEMON.to_string() } else { String::new() }
    } else {
        let messages = stuck.iter().map(|(pid, probe)| format!("PID {pid}：{}", crate::stop_diagnostics::message(probe))).collect::<Vec<_>>().join("；");
        detail.push_str(&format!("；殘留行程停止卡住：{messages}"));
        extra.insert("stop_diagnostics", PyValue::List(stuck.iter().map(|(pid, probe)| crate::stop_diagnostics::entry(Some(*pid), probe)).collect()));
        format!("復原：{}", crate::stop_diagnostics::RECOVERY)
    };
    Check {
        check: "single_daemon",
        ok: !multi_open && stuck.is_empty(),
        detail,
        fix: Some(fix),
        advisory: false,
        extra,
    }
}

/// `endpoint_reachable`：本 client 解析到的 endpoint 與實際執行中的 daemon 是否一致且可連（#173）。
fn check_endpoint_reachable(ctx: &mut CliCtx) -> Check {
    let resolved = endpoint_resolve::resolve_endpoint_info(
        ctx,
        &EndpointArgs {
            endpoint: None,
            socket: None,
            bench: None,
        },
    );
    let (endpoint, source) = match resolved {
        Ok(found) => (found.endpoint.clone(), source_label(ctx, found.source)),
        Err(_) => {
            return Check {
                check: "endpoint_reachable",
                ok: true,
                detail: DETAIL_ENDPOINT_NOT_RESOLVED.to_string(),
                fix: Some(String::new()),
                advisory: false,
                extra: PyDict::new(),
            };
        }
    };
    let daemons = daemon_instances(ctx);
    if daemons.is_empty() {
        return Check {
            check: "endpoint_reachable",
            ok: true,
            detail: format!(
                "未偵測到執行中的 serialwrapd（on-demand 模式正常）；本 client 解析到 {endpoint}（來源：{source}）"
            ),
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    }
    if endpoint_resolve::endpoint_alive(ctx, &endpoint) {
        return Check {
            check: "endpoint_reachable",
            ok: true,
            detail: format!("本 client 解析到 {endpoint}（來源：{source}），可連上執行中 daemon"),
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    }
    let mut sockets: Vec<String> = daemons
        .iter()
        .map(|daemon| {
            daemon
                .socket
                .clone()
                .unwrap_or_else(|| DETAIL_SOCKET_UNKNOWN.to_string())
        })
        .collect();
    sockets.sort();
    sockets.dedup();
    Check {
        check: "endpoint_reachable",
        ok: false,
        detail: format!(
            "本 client 解析到 {endpoint}（來源：{source}）連不上；目前執行中 daemon 綁在 {}",
            sockets.join("、")
        ),
        fix: Some(FIX_ENDPOINT_UNREACHABLE.to_string()),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// 來源標籤（Python `_resolve_default_endpoint_with_source` 的文字）。
fn source_label(ctx: &CliCtx, source: &str) -> String {
    match source {
        "config.yaml" => "config.yaml".to_string(),
        "config.yaml -> canonical fallback" => format!(
            "config.yaml（記錄 {} 不可連，#108 dangling fallback 改用 canonical）",
            cfg_socket(ctx).unwrap_or_default()
        ),
        _ => DETAIL_SOURCE_DEFAULT.to_string(),
    }
}

/// `daemon_endpoint`（Windows，advisory）：cfg 僅採用 `tcp://` 值，否則本機 canonical。
fn check_daemon_endpoint(ctx: &CliCtx) -> Check {
    let endpoint = cfg_socket(ctx)
        .filter(|value| value.starts_with("tcp://"))
        .unwrap_or_else(|| endpoint_resolve::local_default_endpoint(ctx));
    let ok = endpoint_resolve::endpoint_alive(ctx, &endpoint);
    Check {
        check: "daemon_endpoint",
        ok,
        detail: format!(
            "{endpoint}（{}）",
            if ok {
                DETAIL_REACHABLE
            } else {
                DETAIL_NOT_RUNNING
            }
        ),
        fix: Some(if ok {
            String::new()
        } else {
            FIX_DAEMON_ENDPOINT.to_string()
        }),
        advisory: false,
        extra: PyDict::new(),
    }
}

fn comparable_wal_path(flavor: PathFlavor, path: &str) -> String {
    sw_proto::runtime_paths::normalize_wal_dir_for_compare(flavor, path)
}

fn wal_dirs_match(ctx: &CliCtx, flavor: PathFlavor, expected: &str, daemon: &str) -> bool {
    if !pypath::isabs(flavor, daemon) {
        return false;
    }
    let resolved_expected = ctx.p.env.realpath(Path::new(expected));
    let resolved_daemon = ctx.p.env.realpath(Path::new(daemon));
    if let (Ok(expected), Ok(daemon)) = (resolved_expected, resolved_daemon) {
        return comparable_wal_path(flavor, &expected.to_string_lossy())
            == comparable_wal_path(flavor, &daemon.to_string_lossy());
    }
    comparable_wal_path(flavor, expected) == comparable_wal_path(flavor, daemon)
}

/// `wal_dir`（advisory）：daemon 實際 WAL 路徑與共用解析器的有效值是否一致。
fn check_wal_dir(ctx: &CliCtx) -> Check {
    let flavor = flavor_of(ctx);
    let home = EnvHome(ctx.p.env.as_ref());
    let config_path = endpoint_resolve::config_read_path(ctx);
    let cfg = endpoint_resolve::safe_runtime_config(ctx)
        .unwrap_or_else(|| RuntimeConfig::from_text(None).expect("空 config 必可解析"));
    let expected_dir = resolve_wal_dir(
        &ctx.env,
        flavor,
        &home,
        &ctx.paths.state_dir,
        &config_path,
        &cfg,
    );
    let endpoint = plain_endpoint(ctx);
    let resp = health_status(ctx, &endpoint);
    let wal_path = resp.get("wal_path");
    if !truthy(resp.get("ok")) || !truthy(wal_path) {
        return Check {
            check: "wal_dir",
            ok: true,
            detail: format!(
                "daemon 未在跑或無法連線，僅顯示本地端解析值：WAL_DIR={}",
                expected_dir
            ),
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    }
    let daemon_dir = pypath::dirname(flavor, &str_of(wal_path));
    let shell_override = py_strip(ctx.env.get("SERIALWRAP_WAL_DIR").unwrap_or("")).to_string();
    let mismatch = !wal_dirs_match(ctx, flavor, &expected_dir, &daemon_dir);
    if mismatch {
        let detail = if shell_override.is_empty() {
            format!(
                "daemon 實際生效 WAL_DIR={daemon_dir}，與 config.yaml wal_dir 解析值 {expected_dir} 不一致"
            )
        } else {
            format!(
                "daemon 實際生效 WAL_DIR={daemon_dir}，與 shell SERIALWRAP_WAL_DIR={shell_override} 不一致"
            )
        };
        return Check {
            check: "wal_dir",
            ok: false,
            detail,
            fix: Some(FIX_WAL_DIR_MISMATCH.to_string()),
            advisory: false,
            extra: PyDict::new(),
        };
    }
    Check {
        check: "wal_dir",
        ok: true,
        detail: format!("daemon 實際生效 WAL_DIR={daemon_dir}"),
        fix: Some(String::new()),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// `wal_writable`（非 advisory）：daemon 回報的 WAL 目錄是否真的存在且可寫（#189）。
fn check_wal_writable(ctx: &CliCtx) -> Check {
    let endpoint = plain_endpoint(ctx);
    let resp = health_status(ctx, &endpoint);
    let wal = match resp.get("wal") {
        Some(PyValue::Dict(wal)) if truthy(resp.get("ok")) => wal,
        _ => {
            return Check {
                check: "wal_writable",
                ok: true,
                detail: DETAIL_WAL_NOT_REPORTED.to_string(),
                fix: Some(String::new()),
                advisory: false,
                extra: PyDict::new(),
            };
        }
    };
    if truthy(wal.get("healthy")) {
        let mut detail = format!(
            "WAL 目錄可寫：{}（current_seq={}）",
            str_of(wal.get("wal_dir")),
            str_of(wal.get("current_seq"))
        );
        if truthy(wal.get("recreated_count")) {
            detail.push_str(&format!(
                "；曾自癒重建 {} 次（消失期間的紀錄無法復原）",
                str_of(wal.get("recreated_count"))
            ));
        }
        return Check {
            check: "wal_writable",
            ok: true,
            detail,
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    }
    let mut reasons: Vec<String> = Vec::new();
    if !truthy(wal.get("wal_dir_exists")) {
        reasons.push(REASON_DIR_MISSING.to_string());
    } else if !truthy(wal.get("wal_dir_writable")) {
        reasons.push(REASON_DIR_NOT_WRITABLE.to_string());
    }
    if int_or_zero(wal.get("current_seq")) > 0 && !truthy(wal.get("wal_file_exists")) {
        reasons.push(format!(
            "已寫過 {} 筆紀錄但現行 WAL 檔不存在",
            str_of(wal.get("current_seq"))
        ));
    }
    if truthy(wal.get("write_failures")) {
        reasons.push(format!(
            "append 失敗 {} 次（最後一次：{}）",
            str_of(wal.get("write_failures")),
            str_of(wal.get("last_write_error"))
        ));
    }
    let reason_text = if reasons.is_empty() {
        REASON_UNKNOWN.to_string()
    } else {
        reasons.join("；")
    };
    Check {
        check: "wal_writable",
        ok: false,
        detail: format!(
            "WAL 目錄 {} 異常：{reason_text}",
            str_of(wal.get("wal_dir"))
        ),
        fix: Some(FIX_WAL_WRITABLE.to_string()),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// `profiles` 下的 template 名單（Python：缺省或假值視為空；非字典即 None）。
fn profiles_entries(root: &YValue) -> Option<Vec<(YValue, YValue)>> {
    let YValue::Map(map) = root else {
        return None;
    };
    match map.get_str("profiles") {
        None => Some(Vec::new()),
        Some(value) if !py_truthy_of(value) => Some(Vec::new()),
        Some(YValue::Map(profiles)) => Some(profiles.0.clone()),
        Some(_) => None,
    }
}

/// 新版欄位比較要求 `profiles` 若存在就必須是 mapping；不改既有 bootloader helper 的假值語意。
fn profile_templates_for_field_comparison(root: &YValue) -> Option<Vec<(YValue, YValue)>> {
    let YValue::Map(map) = root else {
        return None;
    };
    match map.get_str("profiles") {
        None => Some(Vec::new()),
        Some(YValue::Map(profiles)) => Some(profiles.0.clone()),
        Some(_) => None,
    }
}

/// 純函式：出貨資產有 `bootloader_prompts` 而線上檔沒有的 template 名單（排序後）。
fn profile_templates_missing_bootloader_prompts(asset_text: &str, live_text: &str) -> Vec<String> {
    let (Ok(asset), Ok(live)) = (yaml11::safe_load(asset_text), yaml11::safe_load(live_text))
    else {
        return Vec::new();
    };
    let (Some(asset_profiles), Some(live_profiles)) =
        (profiles_entries(&asset), profiles_entries(&live))
    else {
        return Vec::new();
    };
    let mut drifted: Vec<String> = Vec::new();
    for (name, template) in &asset_profiles {
        let YValue::Map(template) = template else {
            continue;
        };
        if !template
            .get_str("bootloader_prompts")
            .is_some_and(py_truthy_of)
        {
            continue;
        }
        let Some((_, YValue::Map(live_template))) =
            live_profiles.iter().find(|(key, _)| key == name)
        else {
            continue;
        };
        if !live_template
            .get_str("bootloader_prompts")
            .is_some_and(py_truthy_of)
        {
            drifted.push(py_str_of(name));
        }
    }
    drifted.sort();
    drifted
}

/// `profile_bootloader_prompts`（advisory）：線上 profile 是否漏了出貨資產的 `bootloader_prompts`（#162 C4）。
fn check_profile_bootloader_prompts(ctx: &CliCtx) -> Check {
    let asset_bytes = PROFILE_ASSETS
        .iter()
        .find(|asset| asset.rel == "profiles/default.yaml")
        .map(|asset| asset.bytes);
    let live_path = pypath::join(flavor_of(ctx), &ctx.paths.profile_dir, &["default.yaml"]);
    let asset_text = asset_bytes.and_then(|bytes| String::from_utf8(bytes.to_vec()).ok());
    let Some(asset_text) = asset_text else {
        return Check {
            check: "profile_bootloader_prompts",
            ok: true,
            detail: DETAIL_ASSET_UNREADABLE.to_string(),
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    };
    let live_text = ctx
        .p
        .fs
        .read(Path::new(&live_path))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let Some(live_text) = live_text else {
        return Check {
            check: "profile_bootloader_prompts",
            ok: true,
            detail: format!("線上 profile 未物化（{live_path}），略過"),
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    };
    let drifted = profile_templates_missing_bootloader_prompts(&asset_text, &live_text);
    if drifted.is_empty() {
        return Check {
            check: "profile_bootloader_prompts",
            ok: true,
            detail: DETAIL_MATCHES_ASSET.to_string(),
            fix: Some(String::new()),
            advisory: false,
            extra: PyDict::new(),
        };
    }
    Check {
        check: "profile_bootloader_prompts",
        ok: false,
        detail: format!(
            "線上 {live_path} 的 {} 缺 bootloader_prompts（出貨資產有）",
            drifted.join(", ")
        ),
        fix: Some(FIX_PROFILE_PROMPTS.to_string()),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// 比較狀態，限制為 doctor 公開契約定義的五種結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileTemplateComparisonStatus {
    Matched,
    MissingFields,
    NotMaterialized,
    Unavailable,
    NoCommonTemplates,
}

impl ProfileTemplateComparisonStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::MissingFields => "missing_fields",
            Self::NotMaterialized => "not_materialized",
            Self::Unavailable => "unavailable",
            Self::NoCommonTemplates => "no_common_templates",
        }
    }
}

/// 共同 template 頂層欄位比較結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileTemplateComparison {
    comparison_status: ProfileTemplateComparisonStatus,
    missing_fields: BTreeMap<String, Vec<String>>,
    compared_templates: Vec<String>,
    reason: Option<&'static str>,
}

impl ProfileTemplateComparison {
    fn with_status(
        comparison_status: ProfileTemplateComparisonStatus,
        missing_fields: BTreeMap<String, Vec<String>>,
        compared_templates: Vec<String>,
        reason: Option<&'static str>,
    ) -> Self {
        Self {
            comparison_status,
            missing_fields,
            compared_templates,
            reason,
        }
    }

    pub fn comparison_status(&self) -> &str {
        self.comparison_status.as_str()
    }

    pub fn missing_fields(&self) -> &BTreeMap<String, Vec<String>> {
        &self.missing_fields
    }

    pub fn compared_templates(&self) -> &[String] {
        &self.compared_templates
    }

    pub fn reason(&self) -> Option<&str> {
        self.reason
    }

    fn to_extra(&self) -> PyDict {
        let mut extra = PyDict::new();
        extra.insert(
            "comparison_status",
            PyValue::Str(self.comparison_status.as_str().to_string()),
        );
        extra.insert(
            "missing_fields",
            match self.comparison_status {
                ProfileTemplateComparisonStatus::Matched => PyValue::Dict(PyDict::new()),
                ProfileTemplateComparisonStatus::MissingFields => {
                    PyValue::Dict(PyDict::from_pairs(
                        self.missing_fields
                            .iter()
                            .map(|(name, fields)| {
                                (
                                    name.clone(),
                                    PyValue::List(
                                        fields.iter().cloned().map(PyValue::Str).collect(),
                                    ),
                                )
                            })
                            .collect(),
                    ))
                }
                ProfileTemplateComparisonStatus::NotMaterialized
                | ProfileTemplateComparisonStatus::Unavailable
                | ProfileTemplateComparisonStatus::NoCommonTemplates => PyValue::Null,
            },
        );
        extra.insert(
            "compared_templates",
            PyValue::List(
                self.compared_templates
                    .iter()
                    .cloned()
                    .map(PyValue::Str)
                    .collect(),
            ),
        );
        extra.insert(
            "reason",
            match self.reason {
                Some(reason) => PyValue::Str(reason.to_string()),
                None => PyValue::Null,
            },
        );
        extra
    }
}

/// 純函式：出貨資產 template 有、線上同名 template 沒有的頂層欄位（依名稱排序）。
///
/// 只比對兩邊都存在的 template、只看欄位是否存在（值為空或 null 算有設定），不比對值也不看
/// 巢狀欄位；YAML 解析失敗、讀取失敗或結構不是 mapping 時以型別比較結果包住，不回空清單。
pub fn compare_profile_template_fields(
    asset_text: Option<&str>,
    live_text: Option<&str>,
) -> ProfileTemplateComparison {
    let Some(asset_text) = asset_text else {
        return ProfileTemplateComparison::with_status(
            ProfileTemplateComparisonStatus::Unavailable,
            BTreeMap::new(),
            Vec::new(),
            Some("asset_missing"),
        );
    };
    let parsed_asset = match yaml11::safe_load(asset_text) {
        Ok(value) => value,
        Err(_) => {
            return ProfileTemplateComparison::with_status(
                ProfileTemplateComparisonStatus::Unavailable,
                BTreeMap::new(),
                Vec::new(),
                Some("asset_yaml"),
            );
        }
    };
    let Some(asset_profiles) = profile_templates_for_field_comparison(&parsed_asset) else {
        return ProfileTemplateComparison::with_status(
            ProfileTemplateComparisonStatus::Unavailable,
            BTreeMap::new(),
            Vec::new(),
            Some("asset_structure"),
        );
    };
    let Some(live_text) = live_text else {
        return ProfileTemplateComparison::with_status(
            ProfileTemplateComparisonStatus::NotMaterialized,
            BTreeMap::new(),
            Vec::new(),
            Some("live_not_found"),
        );
    };
    let parsed_live = match yaml11::safe_load(live_text) {
        Ok(value) => value,
        Err(_) => {
            return ProfileTemplateComparison::with_status(
                ProfileTemplateComparisonStatus::Unavailable,
                BTreeMap::new(),
                Vec::new(),
                Some("live_yaml"),
            );
        }
    };
    let Some(live_profiles) = profile_templates_for_field_comparison(&parsed_live) else {
        return ProfileTemplateComparison::with_status(
            ProfileTemplateComparisonStatus::Unavailable,
            BTreeMap::new(),
            Vec::new(),
            Some("live_structure"),
        );
    };
    let common_names = asset_profiles
        .iter()
        .map(|(name, _)| py_str_of(name))
        .collect::<HashSet<_>>()
        .intersection(
            &live_profiles
                .iter()
                .map(|(name, _)| py_str_of(name))
                .collect::<HashSet<_>>(),
        )
        .cloned()
        .collect::<Vec<_>>();
    let mut common_names_sorted = common_names;
    common_names_sorted.sort();
    if common_names_sorted.is_empty() {
        return ProfileTemplateComparison::with_status(
            ProfileTemplateComparisonStatus::NoCommonTemplates,
            BTreeMap::new(),
            Vec::new(),
            Some("no_common_templates"),
        );
    }

    let mut drifted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut compared_templates: Vec<String> = Vec::new();
    for name in &common_names_sorted {
        compared_templates.push(name.clone());
        let Some((_, asset_template)) = asset_profiles
            .iter()
            .find(|(template_name, _)| py_str_of(template_name) == *name)
        else {
            continue;
        };
        let YValue::Map(asset_map) = asset_template else {
            return ProfileTemplateComparison::with_status(
                ProfileTemplateComparisonStatus::Unavailable,
                BTreeMap::new(),
                Vec::new(),
                Some("asset_structure"),
            );
        };
        let Some((_, live_template)) = live_profiles
            .iter()
            .find(|(template_name, _)| py_str_of(template_name) == *name)
        else {
            continue;
        };
        let YValue::Map(live_map) = live_template else {
            return ProfileTemplateComparison::with_status(
                ProfileTemplateComparisonStatus::Unavailable,
                BTreeMap::new(),
                Vec::new(),
                Some("live_structure"),
            );
        };
        let mut missing: Vec<String> = asset_map
            .0
            .iter()
            .filter_map(|(key, _)| match key {
                YValue::Str(key) if !live_map.contains_str(key) => Some(key.clone()),
                _ => None,
            })
            .collect();
        if missing.is_empty() {
            continue;
        }
        missing.sort();
        drifted.insert(name.clone(), missing);
    }
    if drifted.is_empty() {
        return ProfileTemplateComparison::with_status(
            ProfileTemplateComparisonStatus::Matched,
            BTreeMap::new(),
            compared_templates,
            None,
        );
    }
    ProfileTemplateComparison::with_status(
        ProfileTemplateComparisonStatus::MissingFields,
        drifted,
        compared_templates,
        None,
    )
}

fn profile_asset_text(asset_bytes: Option<&[u8]>) -> Result<&str, &'static str> {
    let Some(bytes) = asset_bytes else {
        return Err("asset_missing");
    };
    std::str::from_utf8(bytes).map_err(|_| "asset_encoding")
}

pub fn profile_template_asset_errors_are_unavailable(asset_bytes: Option<&[u8]>) -> bool {
    let Ok(asset_text) = profile_asset_text(asset_bytes) else {
        return true;
    };
    matches!(
        compare_profile_template_fields(
            Some(asset_text),
            Some("profiles:\n  prpl-template: {}\n  template: {}\n"),
        )
        .comparison_status,
        ProfileTemplateComparisonStatus::Unavailable
    )
}

/// `profile_template_fields`（advisory）：線上 profile 的 template 是否缺出貨資產已有的欄位。
fn check_profile_template_fields(ctx: &CliCtx) -> Check {
    let asset_bytes = PROFILE_ASSETS
        .iter()
        .find(|asset| asset.rel == "profiles/default.yaml")
        .map(|asset| asset.bytes);
    let raw_live_path = pypath::join(flavor_of(ctx), &ctx.paths.profile_dir, &["default.yaml"]);
    let mut live_path = raw_live_path.clone();
    let asset_text = match profile_asset_text(asset_bytes) {
        Ok(text) => text,
        Err(reason) => {
            let result = ProfileTemplateComparison::with_status(
                ProfileTemplateComparisonStatus::Unavailable,
                BTreeMap::new(),
                Vec::new(),
                Some(reason),
            );
            return Check {
                check: "profile_template_fields",
                ok: false,
                detail: format!("線上 {live_path} 的模板欄位不可比較（{reason}），略過"),
                fix: Some(String::new()),
                advisory: true,
                extra: result.to_extra(),
            };
        }
    };
    let asset_validation = compare_profile_template_fields(Some(asset_text), None);
    if asset_validation.comparison_status == ProfileTemplateComparisonStatus::Unavailable {
        let reason = asset_validation.reason.unwrap_or("asset_unavailable");
        return Check {
            check: "profile_template_fields",
            ok: false,
            detail: format!("出貨 profile 資產不可比較（{reason}），略過"),
            fix: Some(String::new()),
            advisory: true,
            extra: asset_validation.to_extra(),
        };
    }
    let mut live_path_candidates = vec![PathBuf::from(raw_live_path.as_str())];
    let alt_live_path = raw_live_path.replace('\\', "/");
    if alt_live_path != raw_live_path {
        live_path_candidates.push(PathBuf::from(alt_live_path));
    }
    let mut live_bytes = None;
    for candidate in live_path_candidates {
        match ctx.p.fs.read(&candidate) {
            Ok(bytes) => {
                live_path = candidate.to_string_lossy().into_owned();
                live_bytes = Some(bytes);
                break;
            }
            Err(error) if error.kind == PalErrorKind::NotFound => {}
            Err(_) => {
                live_path = candidate.to_string_lossy().into_owned();
                let result = ProfileTemplateComparison::with_status(
                    ProfileTemplateComparisonStatus::Unavailable,
                    BTreeMap::new(),
                    Vec::new(),
                    Some("live_unreadable"),
                );
                return Check {
                    check: "profile_template_fields",
                    ok: false,
                    detail: format!("線上 {live_path} 的模板欄位不可比較（live_unreadable），略過"),
                    fix: Some(String::new()),
                    advisory: true,
                    extra: result.to_extra(),
                };
            }
        }
    }
    let comparison = match live_bytes {
        None => ProfileTemplateComparison::with_status(
            ProfileTemplateComparisonStatus::NotMaterialized,
            BTreeMap::new(),
            Vec::new(),
            Some("live_not_found"),
        ),
        Some(bytes) => match String::from_utf8(bytes) {
            Ok(live_text) => compare_profile_template_fields(Some(asset_text), Some(&live_text)),
            Err(_) => ProfileTemplateComparison::with_status(
                ProfileTemplateComparisonStatus::Unavailable,
                BTreeMap::new(),
                Vec::new(),
                Some("live_encoding"),
            ),
        },
    };
    let detail = match comparison.comparison_status {
        ProfileTemplateComparisonStatus::Matched => "共同 template 的頂層欄位無缺漏".to_string(),
        ProfileTemplateComparisonStatus::MissingFields => {
            let listed = comparison
                .missing_fields
                .iter()
                .map(|(name, keys)| format!("{name}（{}）", keys.join("、")))
                .collect::<Vec<_>>()
                .join("；");
            format!("線上 {live_path} 的共同 template 缺出貨資產已有的頂層欄位：{listed}")
        }
        ProfileTemplateComparisonStatus::NotMaterialized => {
            format!("線上 profile 未物化（{live_path}），略過")
        }
        ProfileTemplateComparisonStatus::NoCommonTemplates => {
            format!("線上 {live_path} 與出貨資產沒有共同 template，略過")
        }
        ProfileTemplateComparisonStatus::Unavailable => format!(
            "線上 {live_path} 的模板欄位不可比較（{}），略過",
            comparison.reason.unwrap_or("unknown")
        ),
    };
    let fix = if comparison.comparison_status == ProfileTemplateComparisonStatus::MissingFields {
        Some(FIX_PROFILE_TEMPLATE_FIELDS.to_string())
    } else {
        Some(String::new())
    };
    Check {
        check: "profile_template_fields",
        ok: comparison.comparison_status == ProfileTemplateComparisonStatus::Matched,
        detail,
        fix,
        advisory: true,
        extra: comparison.to_extra(),
    }
}

/// `devices`（Linux，advisory）：by-id 目錄條目數（含 dangling 項）；目錄不存在為 `0`。
fn check_devices_linux(ctx: &CliCtx) -> Check {
    let dir = PathBuf::from(by_id_dir(ctx));
    let (ok, detail) = if ctx.p.fs.is_dir(&dir) {
        match ctx.p.fs.list_dir(&dir) {
            Ok(entries) => (!entries.is_empty(), entries.len().to_string()),
            Err(_) => (false, DETAIL_UNREADABLE_DIR.to_string()),
        }
    } else {
        (false, "0".to_string())
    };
    Check {
        check: "devices",
        ok,
        detail,
        fix: Some(if ok {
            String::new()
        } else {
            FIX_DEVICES_LINUX.to_string()
        }),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// Windows 裝置設定由 RuntimeConfig 共用解析；不在 doctor 重做 exclude_coms 的型別邏輯。
fn load_windows_device_config(ctx: &CliCtx) -> RuntimeConfig {
    let path = PathBuf::from(endpoint_resolve::config_read_path(ctx));
    let text = ctx.p.fs.read(&path).ok().and_then(|b| String::from_utf8(b).ok());
    RuntimeConfig::from_text(text.as_deref()).unwrap_or_else(|_| RuntimeConfig::from_text(None).unwrap())
}

/// `devices`（Windows，advisory）：SERIALCOMM 扣除藍牙與 `windows.exclude_coms`。
fn check_devices_windows(ctx: &CliCtx) -> Check {
    let cfg = load_windows_device_config(ctx);
    let (rules, warnings) = cfg.windows_exclude_usb();
    let mut extra = PyDict::new();
    extra.0.insert("usb_warnings".into(), PyValue::List(warnings.into_iter().map(PyValue::from).collect()));
    let Ok(serialcomm) = ctx.p.registry.enum_values(SERIALCOMM_KEY) else {
        return Check {
            check: "devices",
            ok: false,
            detail: DETAIL_SERIALCOMM_FAILED.to_string(),
            fix: Some(FIX_DEVICES_WINDOWS.to_string()),
            advisory: false,
            extra,
        };
    };
    let bt_ports = read_bt_ports(&*ctx.p.registry);
    let manual = cfg.windows_device_excludes(ctx.p.caps.com0com_console, &|_| {}).into_iter().collect();
    let console = cfg.windows_console_excludes(ctx.p.caps.com0com_console, &|_| {});
    let explicit = cfg.windows_exclude_coms();
    let console_excluded = serialcomm.iter().any(|(device, com)| {
        console.contains(com) && !explicit.contains(com)
            && !bt_ports.contains(com) && !device.to_ascii_lowercase().contains("bthmodem")
    });
    let mut filter = WindowsUsbFilter::default();
    filter.rules = rules.into_iter().map(|r| UsbExclusion {
        vid_pid: r.vid_pid, serial: r.serial, location: r.location,
    }).collect();
    let devices = filter.scan(&*ctx.p.registry, &serialcomm, &bt_ports, &manual, None);
    let kept: Vec<_> = devices.iter().map(|(com, _)| com.clone()).collect();
    let mut identified = Vec::new();
    let mut unknown = Vec::new();
    for (com, info) in &devices {
        if let Some(usb) = &info.usb {
            let mut row = PyDict::new();
            row.0.insert("com".into(), com.clone().into());
            row.0.insert("vid_pid".into(), usb.vid_pid.clone().into());
            row.0.insert("instance".into(), usb.instance.clone().into());
            row.0.insert("serial".into(), usb.serial.clone().into());
            row.0.insert("location".into(), usb.location.clone().into());
            identified.push(PyValue::Dict(row));
        } else { unknown.push(PyValue::from(com.clone())); }
    }
    extra.0.insert("usb_devices".into(), PyValue::List(identified));
    extra.0.insert("usb_unknown".into(), PyValue::List(unknown));
    extra.0.insert("usb_excluded".into(), PyValue::List(filter.excluded.iter().cloned().map(PyValue::from).collect()));
    extra.0.insert("usb_identity_note".into(), "USB 識別查不到（含權限不足、非 USB 或登錄歧義）時不套用 exclude_usb，維持自動接管；serial／location 未知時不匹配該條件".into());
    let excluded = serialcomm.len().saturating_sub(kept.len());
    let ok = !kept.is_empty();
    let mut detail = if ok {
        let mut sorted = kept.clone();
        sorted.sort();
        format!("{}（{}）", kept.len(), sorted.join(", "))
    } else {
        "0".to_string()
    };
    if excluded > 0 {
        let mut reason = "藍牙/exclude_coms".to_string();
        if console_excluded { reason.push_str("/serial_console"); }
        if !filter.excluded.is_empty() { reason.push_str("/exclude_usb"); }
        detail.push_str(&format!("；排除 {excluded}（{reason}）"));
    }
    Check {
        check: "devices",
        ok,
        detail,
        fix: Some(if ok {
            String::new()
        } else {
            FIX_DEVICES_WINDOWS.to_string()
        }),
        advisory: false,
        extra,
    }
}

/// `wsl_systemd`（Linux，advisory）：非 WSL 恆 ok；WSL 需 systemd。
fn check_wsl_systemd(ctx: &CliCtx) -> Check {
    let is_wsl = ctx.p.env.is_wsl();
    let ok = !is_wsl || ctx.p.env.has_systemd();
    let detail = if !is_wsl {
        DETAIL_NON_WSL
    } else if ok {
        DETAIL_WSL_SYSTEMD_OK
    } else {
        DETAIL_WSL_SYSTEMD_NONE
    };
    Check {
        check: "wsl_systemd",
        ok,
        detail: detail.to_string(),
        fix: Some(if ok {
            String::new()
        } else {
            FIX_WSL_SYSTEMD.to_string()
        }),
        advisory: false,
        extra: PyDict::new(),
    }
}

/// `version_pairing`（SC-25，非 advisory；只在找到 manifest 時附加）。
fn check_version_pairing(ctx: &mut CliCtx, state: &ManifestState) -> Option<Check> {
    let (dir, manifest) = match state {
        ManifestState::Missing => return None,
        ManifestState::Invalid { key } => {
            let mut extra = PyDict::new();
            extra.insert("mismatches", PyValue::List(Vec::new()));
            return Some(Check {
                check: "version_pairing",
                ok: false,
                detail: format!("invalid release manifest: {key}"),
                fix: Some(FIX_PAIRING.to_string()),
                advisory: false,
                extra,
            });
        }
        ManifestState::Valid { dir, manifest } => (dir, manifest),
    };
    let daemon_version = probe_daemon_version(ctx);
    let item = pairing_item(manifest, dir, ctx.cli_version, daemon_version.as_deref());
    let ok = matches!(item.get("ok"), Some(PyValue::Bool(true)));
    let detail = match item.get("detail") {
        Some(PyValue::Str(s)) => s.clone(),
        _ => String::new(),
    };
    let mismatches = match item.get("mismatches") {
        Some(PyValue::List(items)) => items.clone(),
        _ => Vec::new(),
    };
    let only_unreachable = matches!(
        mismatches.as_slice(),
        [PyValue::Str(only)] if only == "daemon_unreachable"
    );
    let fix = if ok {
        String::new()
    } else if only_unreachable {
        FIX_UNREACHABLE.to_string()
    } else {
        FIX_PAIRING.to_string()
    };
    let mut extra = PyDict::new();
    extra.insert("mismatches", PyValue::List(mismatches));
    Some(Check {
        check: "version_pairing",
        ok,
        detail,
        fix: Some(fix),
        advisory: false,
        extra,
    })
}

/// daemon 版本以 `health.status` 唯讀探測（endpoint 與 CLI 相同解析，含 #108 fallback）；不可達回 None。
fn probe_daemon_version(ctx: &mut CliCtx) -> Option<String> {
    let endpoint = endpoint_resolve::resolve_endpoint_info(
        ctx,
        &EndpointArgs {
            endpoint: None,
            socket: None,
            bench: None,
        },
    )
    .ok()?
    .endpoint;
    let resp = health_status(ctx, &endpoint);
    if !truthy(resp.get("ok")) {
        return None;
    }
    match resp.get("version") {
        Some(PyValue::Str(version)) if !version.trim().is_empty() => Some(version.clone()),
        _ => None,
    }
}

fn check_to_dict(check: &Check) -> PyDict {
    let mut dict = PyDict::new();
    dict.insert("advisory", PyValue::Bool(check.advisory));
    dict.insert("check", PyValue::Str(check.check.to_string()));
    dict.insert("detail", PyValue::Str(check.detail.clone()));
    dict.insert("fix", PyValue::Str(check.fix.clone().unwrap_or_default()));
    dict.insert("ok", PyValue::Bool(check.ok));
    for (key, value) in check.extra.0.iter() {
        dict.insert(key, value.clone());
    }
    dict
}

/// SC-40 P1／P3：設定錯誤與 runtime fallback 使用同一項 doctor 診斷。
pub fn console_ports_check(cfg: &RuntimeConfig, rpc_port: Option<u16>, sessions: Option<&[PyValue]>) -> Option<Check> {
    let parsed = cfg.windows_console_ports(rpc_port);
    if parsed.ports.is_empty() && parsed.warnings.is_empty() { return None; }
    let mut problems = parsed.warnings;
    if let Some(sessions) = sessions {
        for session in sessions {
            let PyValue::Dict(row) = session else { continue; };
            if row.get("console_port_fallback").and_then(PyValue::as_bool) == Some(true) {
                problems.push(format!("{}：設定的 port 沒綁到：{}；目前端點 {}",
                    row.get("com").map(py_str).unwrap_or_default(),
                    row.get("console_port_error").map(py_str).unwrap_or_default(),
                    row.get("console_port_endpoint").or_else(|| row.get("console_endpoint"))
                        .filter(|v| !matches!(v, PyValue::Null)).map(py_str).unwrap_or_else(|| "尚無 listener".into())));
            }
        }
    } else if !parsed.ports.is_empty() {
        problems.push("尚未取得 daemon session 清單，無法確認設定的 port 是否綁到".into());
    }
    let ok = problems.is_empty();
    Some(Check { check: "console_ports", ok,
        detail: if ok { "固定 console port 設定有效；已取得 session 清單".into() } else { problems.join("；") },
        fix: Some(if ok { String::new() } else { "修正 windows.console_ports 或排除占用／系統保留埠後重啟 daemon".into() }),
        advisory: false, extra: PyDict::new() })
}

fn check_console_ports(ctx: &mut CliCtx) -> Option<Check> {
    let cfg = endpoint_resolve::safe_runtime_config(ctx)?;
    // SC-40 P2：完全未設定時，不額外探測 endpoint 或呼叫 RPC。
    let configured = cfg.windows_console_ports(None);
    if configured.ports.is_empty() && configured.warnings.is_empty() { return None; }
    let endpoint = endpoint_resolve::resolve_endpoint_info(ctx, &EndpointArgs { endpoint: None, socket: None, bench: None })
        .ok().map(|r| r.endpoint).unwrap_or_else(|| plain_endpoint(ctx));
    let port = match sw_proto::endpoint::parse_endpoint(&endpoint).ok() {
        Some(sw_proto::endpoint::Endpoint::Tcp { port, .. }) => Some(port),
        _ => None,
    };
    // 沒有設定時維持原有 doctor 表面，也不增加 RPC。
    let parsed = cfg.windows_console_ports(port);
    if parsed.ports.is_empty() && parsed.warnings.is_empty() { return None; }
    let response = client::call(ctx, &endpoint, "session.list", &PyValue::Dict(PyDict::new()),
        30.0, &PyInt::Small(0)).ok().map(|out| out.resp);
    let sessions = response.as_ref().filter(|r| truthy(r.get("ok")))
        .and_then(|r| r.get("sessions")).and_then(PyValue::as_array);
    console_ports_check(&cfg, port, sessions.map(Vec::as_slice))
}

/// 執行全部檢查（平台清單以 `caps.path_flavor` 選擇；只有找到 manifest 時才附加 `version_pairing`）。
#[inline(never)]
pub fn run_doctor(ctx: &mut CliCtx) -> Vec<Check> {
    let windows = ctx.p.caps.path_flavor == PalPathFlavor::Windows;
    let state = manifest_state(ctx);
    let retired = python_daemon_retired(&state);
    let env = ctx.p.env.clone();
    let runtime = if retired { None } else { Some(daemon_runtime(ctx, &state)) };
    // worker 只持有可共享的環境；不借用 CLI 上下文，固定清單仍在主執行緒收集。
    let worker = runtime.map(|runtime| std::thread::spawn(move || runtime_results(env.as_ref(), runtime)));
    let mut checks = Vec::new();
    if windows && !stage2_rust_daemon(&state) {
        checks.push(guard_check("pyserial", &mut || check_module(ctx, &state, "pyserial", PYSERIAL_CODE, FIX_PYSERIAL)));
    }
    for (index, &(name, platforms)) in DOCTOR_CHECKS.iter().enumerate() {
        if platforms & (if windows { 2 } else { 1 }) != 0 {
            checks.push(guard_check(name, &mut || doctor_action(ctx, &state, index)));
        }
    }
    if let Some(check) = guard_optional("console_ports", &mut || check_console_ports(ctx)) { checks.push(check); }
    if let Some(check) = guard_optional("version_pairing", &mut || check_version_pairing(ctx, &state)) { checks.push(check); }
    let runtime = worker.map(|worker| worker.join().unwrap_or_else(|_| [
        unrunnable("python", "runtime probe panicked"), unrunnable("pyyaml", "runtime probe panicked")
    ])).unwrap_or_else(|| [retired_runtime_check("python"), retired_runtime_check("pyyaml")]);
    for check in runtime.into_iter().rev() { checks.insert(0, check); }
    let advisory = if windows { DOCTOR_ADVISORY_CHECKS_WIN } else { DOCTOR_ADVISORY_CHECKS };
    for check in &mut checks {
        check.advisory = advisory.contains(&check.check)
            || (retired && RETIRED_RUNTIME_CHECKS.contains(&check.check));
    }
    checks
}

// 平台位元 1＝POSIX、2＝Windows；順序逐項沿用既有清單，完成先後不參與排序。
const DOCTOR_CHECKS: &[(&str, u8)] = &[
    ("serialwrap_on_path", 3), ("serialwrapd_on_path", 3),
    ("other_serialwrap_installs", 3), ("dialout", 1),
    ("serialwrap_minicom_on_path", 1), ("jq_on_path", 1), ("minicom_on_path", 1),
    ("systemd", 1), ("supervision_mode", 3), ("single_daemon", 1),
    ("endpoint_reachable", 1), ("daemon_endpoint", 2), ("daemon_code_current", 3),
    ("wal_dir", 3), ("wal_writable", 3), ("profile_bootloader_prompts", 3),
    ("profile_template_fields", 3), ("devices", 1), ("devices", 2), ("wsl_systemd", 1),
];

// 單一分派入口讓各項共用 unwind 邊界與清理碼，避免每個函式指標各保留一份包裝。
#[inline(never)]
fn doctor_action(c: &mut CliCtx, state: &ManifestState, index: usize) -> Check {
    match index {
        0 => check_serialwrap_on_path(c, c.p.caps.path_flavor == PalPathFlavor::Windows),
        1 => check_serialwrapd_on_path(c, c.p.caps.path_flavor == PalPathFlavor::Windows),
        2 => check_other_installs(c),
        3 => check_dialout(c),
        4 => check_on_path(c, "serialwrap-minicom", "serialwrap_minicom_on_path", FIX_MINICOM_WRAPPER),
        5 => check_on_path(c, "jq", "jq_on_path", FIX_JQ),
        6 => check_on_path(c, "minicom", "minicom_on_path", FIX_MINICOM),
        7 => check_systemd(c),
        8 => check_supervision_mode(c),
        9 => check_single_daemon(c),
        10 => check_endpoint_reachable(c),
        11 => check_daemon_endpoint(c),
        12 => check_daemon_code_current(c, state),
        13 => check_wal_dir(c),
        14 => check_wal_writable(c),
        15 => check_profile_bootloader_prompts(c),
        16 => check_profile_template_fields(c),
        17 => check_devices_linux(c),
        18 => check_devices_windows(c),
        19 => check_wsl_systemd(c),
        _ => unreachable!("固定檢查清單的索引"),
    }
}

fn guard_optional(name: &'static str, action: &mut dyn FnMut() -> Option<Check>) -> Option<Check> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(action))
        .unwrap_or_else(|_| Some(unrunnable(name, "check panicked")))
}

fn guard_check(name: &'static str, action: &mut dyn FnMut() -> Check) -> Check {
    guard_optional(name, &mut || Some(action())).expect("單項檢查必定有結果")
}

/// `serialwrap doctor`：印出 `{"checks":[…],"ok":overall}`；exit 恆為 0。
pub fn run_doctor_cmd(_ns: &Namespace, ctx: &mut CliCtx) -> i32 {
    let checks = run_doctor(ctx);
    let overall = checks.iter().all(|check| check.ok || check.advisory);
    let mut doc = PyDict::new();
    doc.insert(
        "checks",
        PyValue::List(
            checks
                .iter()
                .map(|check| PyValue::Dict(check_to_dict(check)))
                .collect(),
        ),
    );
    doc.insert("ok", PyValue::Bool(overall));
    let _ = output::print_json(&mut ctx.io, &doc);
    0
}

#[cfg(test)]
mod profile_template_fields_tests {
    use super::profile_template_asset_errors_are_unavailable as asset_errors_are_unavailable;

    #[test]
    fn profile_template_asset_errors_are_unavailable() {
        assert!(asset_errors_are_unavailable(None));
        assert!(asset_errors_are_unavailable(Some(&[0xff, 0xfe])));
        assert!(asset_errors_are_unavailable(Some(b"profiles: [\n")));
        assert!(asset_errors_are_unavailable(Some(
            b"profiles:\n  prpl-template: null\n"
        )));
        assert!(!asset_errors_are_unavailable(Some(b"profiles: {}\n")));
    }
}
