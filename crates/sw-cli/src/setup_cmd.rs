//! `setup` 的資產物化、WSL systemd 準備與監管 reconcile（P4-T10）。

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::argparse::{ArgValue, Namespace};
use crate::ctx::CliCtx;
use crate::endpoint_resolve::{self, EndpointArgs};
pub use crate::graceful_stop::DaemonIdentity;
use crate::graceful_stop::{self, StopFailure};
use crate::install_layout;
use crate::output;
use crate::supervisor_defs;
use sw_pal::fs_ops::LinkKind as PalLinkKind;
use sw_pal::service_ctl::{CmdRecord, ServiceAction, SupervisorDefinition};
use sw_pal::{ConsoleKind, PalPathFlavor, SupervisionMode};
use sw_proto::config_types::RuntimeConfig;
use sw_proto::endpoint::{parse_endpoint, Endpoint};
use sw_proto::error_codes::ErrorCode;
use sw_proto::pycompat::py_strip;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::runtime_paths::EnvSnapshot;
use sw_proto::yaml11::{py_str_of, py_truthy_of, YValue};

pub struct UserDirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub agents_skill_link: PathBuf,
    pub legacy_agents_skill_link: PathBuf,
    pub bin: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupDaemonPresence {
    RunningByHealthPing,
    RunningByInstanceLock,
    StoppedByInstanceLock,
    Unknown,
}

/// ping 逾時時以注入的鎖探測結果判斷 daemon；鎖狀態未知時不得假設 daemon 已停止。
pub fn setup_daemon_presence_after_ping(
    ping_ok: bool,
    probe_lock_held: impl FnOnce() -> Result<bool, ()>,
) -> SetupDaemonPresence {
    if ping_ok {
        return SetupDaemonPresence::RunningByHealthPing;
    }
    match probe_lock_held() {
        Ok(true) => SetupDaemonPresence::RunningByInstanceLock,
        Ok(false) => SetupDaemonPresence::StoppedByInstanceLock,
        Err(()) => SetupDaemonPresence::Unknown,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsSetupEndpointSelection {
    pub endpoint: String,
    pub auto_selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsSetupEndpointError {
    InvalidLoopbackEndpoint,
    ExplicitPortUnavailable,
    NoAvailableDefaultPort,
}

/// setup 的 Windows 埠選用邏輯；bind 探測由呼叫端注入，純演算法可在 Linux 測試。
pub fn select_windows_setup_endpoint(
    endpoint: &str,
    builtin_default: bool,
    mut can_bind: impl FnMut(&str, u16) -> bool,
) -> Result<WindowsSetupEndpointSelection, WindowsSetupEndpointError> {
    let sw_proto::endpoint::Endpoint::Tcp { host, port } = parse_endpoint(endpoint)
        .map_err(|_| WindowsSetupEndpointError::InvalidLoopbackEndpoint)?
    else {
        return Err(WindowsSetupEndpointError::InvalidLoopbackEndpoint);
    };
    if !endpoint_resolve::is_local_management_endpoint(endpoint) {
        return Err(WindowsSetupEndpointError::InvalidLoopbackEndpoint);
    }
    if can_bind(&host, port) {
        return Ok(WindowsSetupEndpointSelection {
            endpoint: endpoint.to_string(),
            auto_selected: false,
        });
    }
    if !builtin_default || port != 48_700 {
        return Err(WindowsSetupEndpointError::ExplicitPortUnavailable);
    }
    for candidate in 48_701..=49_151 {
        if can_bind(&host, candidate) {
            let host = if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            };
            return Ok(WindowsSetupEndpointSelection {
                endpoint: format!("tcp://{host}:{candidate}"),
                auto_selected: true,
            });
        }
    }
    Err(WindowsSetupEndpointError::NoAvailableDefaultPort)
}

/// 透過 `ctx.p.rpc_listen` 探測並選取可用 loopback 端點。
pub fn resolve_and_bind_windows_setup_endpoint(
    ctx: &CliCtx<'_>,
    socket_path: &str,
    builtin_default: bool,
) -> Result<WindowsSetupEndpointSelection, WindowsSetupEndpointError> {
    select_windows_setup_endpoint(
        socket_path,
        builtin_default,
        |host, port| {
            sw_pal::rpc_transport::probe_loopback_tcp_bind(ctx.p.rpc_listen.as_ref(), host, port)
        },
    )
}

/// Windows 原生 loopback bind 探測；非 Windows 的模擬環境不開啟任何主機 socket。
pub fn windows_loopback_bind_probe(host: &str, port: u16) -> bool {
    sw_pal::rpc_transport::native_loopback_tcp_bind_available(host, port)
}

const DEFAULT_COM0COM_PAIR: (&str, &str) = sw_pal::com0com::DEFAULT_PAIR;
pub(crate) const INTERNAL_SYSTEM_PROFILE_MIGRATION_ENV: &str =
    "SW_INTERNAL_P290_MIGRATE_SYSTEM_PROFILES";

fn env_path(env: &EnvSnapshot, key: &str, fallback: PathBuf) -> PathBuf {
    env.get(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or(fallback)
}

pub fn user_dirs(env: &EnvSnapshot, home: &Path) -> UserDirs {
    let config = env_path(
        env,
        "SERIALWRAP_CONFIG_DIR",
        env_path(env, "XDG_CONFIG_HOME", home.join(".config")).join("serialwrap"),
    );
    let data = env_path(
        env,
        "SERIALWRAP_DATA_DIR",
        env_path(env, "XDG_DATA_HOME", home.join(".local/share")).join("serialwrap"),
    );
    UserDirs {
        config,
        data,
        agents_skill_link: home.join(".agents/skills/serialwrap"),
        legacy_agents_skill_link: home.join(".agents/skills/serialwrap-mcp"),
        bin: home.join(".local/bin"),
    }
}

pub use sw_pal::fs_ops::LinkKind;

pub struct MaterializeReport {
    pub profiles: PathBuf,
    pub skill_link: PathBuf,
    pub skill_link_kind: LinkKind,
    pub bin: Option<PathBuf>,
}

#[derive(Debug)]
pub enum SetupError {
    Io(String),
}

fn io_error(error: sw_pal::PalError) -> SetupError {
    SetupError::Io(error.py_message)
}

pub(crate) fn write_asset(ctx: &CliCtx<'_>, path: &Path, bytes: &[u8]) -> Result<(), SetupError> {
    if let Some(parent) = path.parent() {
        ctx.p.fs.mkdirs(parent).map_err(|error| {
            SetupError::Io(format!(
                "建立目錄 {} 失敗：{}",
                parent.display(),
                error.py_message
            ))
        })?;
    }
    ctx.p.fs.write_file(path, bytes).map_err(|error| {
        SetupError::Io(format!(
            "寫入檔案 {} 失敗：{}",
            path.display(),
            error.py_message
        ))
    })
}

fn asset_tail<'a>(rel: &'a str, prefix: &str) -> Option<&'a str> {
    rel.strip_prefix(prefix)
}

fn atomic_replace_profile(
    ctx: &CliCtx<'_>,
    path: &Path,
    original: &[u8],
    updated: &[u8],
) -> Result<(), SetupError> {
    let current = ctx.p.fs.read(path).map_err(|error| {
        SetupError::Io(format!(
            "重讀 profile {} 失敗：{}",
            path.display(),
            error.py_message
        ))
    })?;
    if current != original {
        return Err(SetupError::Io(format!(
            "profile {} 在遷移期間已變更，拒絕覆寫",
            path.display()
        )));
    }
    if let Err(error) = ctx
        .p
        .fs
        .atomic_replace_preserving_metadata(path, updated)
    {
        let message = if ctx.p.fs.read(path).is_ok_and(|bytes| bytes != original) {
            match ctx.p.fs.atomic_replace_preserving_metadata(path, original) {
                Ok(()) => format!("{}；原檔已回復", error.py_message),
                Err(restore) => {
                    format!("{}；原檔回復失敗：{}", error.py_message, restore.py_message)
                }
            }
        } else {
            error.py_message
        };
        return Err(SetupError::Io(format!(
            "原子寫入 profile {} 失敗：{message}",
            path.display()
        )));
    }
    Ok(())
}

fn migrate_managed_profiles(ctx: &mut CliCtx<'_>, directory: &Path) -> Result<(), SetupError> {
    let mut names = match ctx.p.fs.list_dir(directory) {
        Ok(names) => names,
        Err(error) => {
            let message = format!(
                "列舉 managed profiles {} 失敗：{}",
                directory.display(),
                error.py_message
            );
            let _ = ctx.io.err_str(&format!(
                "serialwrap setup: profile 遷移失敗：{message}；已成功處理：無\n"
            ));
            return Err(SetupError::Io(message));
        }
    };
    sw_proto::sort::stable_sort(&mut names);
    let mut migrated = Vec::new();
    for name in names {
        let path = directory.join(&name);
        if !ctx.p.fs.is_file(&path)
            || !matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("yaml" | "yml")
            )
        {
            continue;
        }
        let result = (|| {
            let original =
                ctx.p.fs.read(&path).map_err(|error| {
                    format!("讀取 {} 失敗：{}", path.display(), error.py_message)
                })?;
            let Some((updated, labels)) = crate::profile_migration::migrate_bytes(&original)?
            else {
                return Ok(None);
            };
            atomic_replace_profile(ctx, &path, &original, &updated)
                .map_err(|error| format!("{error:?}"))?;
            Ok::<_, String>(Some(labels))
        })();
        match result {
            Ok(Some(labels)) => {
                migrated.push(path.display().to_string());
                let detail = format!(
                    "serialwrap setup: 已補入 profile {} 的 timeout_recovery_keys=[CTRL_C]（{}）\n",
                    path.display(),
                    labels.join(", ")
                );
                ctx.io
                    .err_str(&detail)
                    .map_err(|error| SetupError::Io(format!("寫入 setup 遷移診斷失敗：{error}")))?;
            }
            Ok(None) => {}
            Err(error) => {
                let completed = if migrated.is_empty() {
                    "無".to_string()
                } else {
                    migrated.join(", ")
                };
                let detail = format!(
                    "serialwrap setup: profile 遷移失敗：{error}；已成功處理：{completed}\n"
                );
                let _ = ctx.io.err_str(&detail);
                return Err(SetupError::Io(detail.trim().to_string()));
            }
        }
    }
    Ok(())
}

/// systemd-system 的提權階段只呼叫本函式；只觸及 serialwrap 管理的 system profile 目錄。
pub(crate) fn migrate_system_profiles(ctx: &mut CliCtx<'_>) -> i32 {
    if ctx.p.caps.path_flavor != PalPathFlavor::Posix {
        let _ = ctx
            .io
            .err_str("serialwrap setup: system profile 遷移只支援 POSIX\n");
        return 1;
    }
    match migrate_managed_profiles(ctx, Path::new("/etc/serialwrap/profiles")) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

pub(crate) fn system_profile_migration_argv() -> Result<Vec<String>, SetupError> {
    let executable = std::env::current_exe().map_err(|error| {
        SetupError::Io(format!(
            "無法定位目前的 serialwrap 執行檔以遷移 system profiles：{error}"
        ))
    })?;
    Ok(vec![
        "sudo".to_string(),
        "env".to_string(),
        format!("{}=1", INTERNAL_SYSTEM_PROFILE_MIGRATION_ENV),
        executable.to_string_lossy().into_owned(),
    ])
}

fn relink_skill(
    ctx: &mut CliCtx<'_>,
    dirs: &UserDirs,
    skill_dir: &Path,
) -> Result<LinkKind, SetupError> {
    if let Some(parent) = dirs.agents_skill_link.parent() {
        ctx.p.fs.mkdirs(parent).map_err(|error| {
            SetupError::Io(format!(
                "建立 skill link 目錄 {} 失敗：{}",
                parent.display(),
                error.py_message
            ))
        })?;
    }
    let fs = &*ctx.p.fs;
    let mut kind = None;
    let mut build = |stage: &Path| -> Result<(), String> {
        kind = Some(
            fs.symlink_or_copy_dir(stage, skill_dir)
                .map_err(|error| error.py_message)?,
        );
        Ok(())
    };
    swap_skill_location(fs, &dirs.agents_skill_link, Some(&mut build)).map_err(|error| match error {
        SwapError::Build(message) => SetupError::Io(format!(
            "建立 skill link {} 失敗：{}",
            dirs.agents_skill_link.display(),
            message
        )),
        SwapError::Swap(message) => SetupError::Io(message),
    })?;
    Ok(match kind {
        Some(PalLinkKind::Copied) => LinkKind::Copied,
        _ => LinkKind::Symlink,
    })
}

/// 換 skill 位置的失敗：`Build` 是建立待換內容失敗，`Swap` 是清理或改名失敗。
pub(crate) enum SwapError {
    Build(String),
    Swap(String),
}

const SWAP_STAGE_NAME: &str = ".serialwrap.restore.tmp";
const SWAP_ASIDE_NAME: &str = ".serialwrap.replaced.tmp";

/// 不存在＝不是連結、也沒有檔案或目錄；目標不存在的連結算存在。
fn swap_present(fs: &dyn sw_pal::traits::FsOps, path: &Path) -> Result<bool, String> {
    match fs.read_link(path) {
        Ok(Some(_)) => Ok(true),
        Ok(None) => Ok(fs.exists(path)),
        Err(error) => Err(error.py_message),
    }
}

fn swap_remove(fs: &dyn sw_pal::traits::FsOps, path: &Path) -> Result<(), String> {
    let is_link = matches!(fs.read_link(path), Ok(Some(_)));
    let result = if is_link || fs.is_dir(path) { fs.remove_tree(path) } else { fs.remove_file(path) };
    result.map_err(|error| error.py_message)
}

/// 上次換 skill 位置中斷時留下的旁置：任何一條路處理 skill 位置（備份、判斷、讀現況）之前都要先呼叫。
/// skill 位置不存在而旁置存在就改名放回去；兩者都在表示上次已換成功只是沒刪掉，直接刪除旁置。
pub(crate) fn settle_interrupted_swap(fs: &dyn sw_pal::traits::FsOps, link: &Path) -> Result<(), String> {
    let aside = link.with_file_name(SWAP_ASIDE_NAME);
    let failed = |message: String| format!("無法處理上次中斷留下的 {}：{message}", aside.display());
    // 上次中斷在第一次改名之前會留下待換；不論這次要不要換都先清，清不掉不算失敗。
    let _ = swap_remove(fs, &link.with_file_name(SWAP_STAGE_NAME));
    if !swap_present(fs, &aside).map_err(failed)? {
        return Ok(());
    }
    if swap_present(fs, link).map_err(failed)? {
        swap_remove(fs, &aside).map_err(failed)
    } else {
        fs.replace(&aside, link).map_err(|error| failed(error.py_message))
    }
}

/// 換 skill 位置的唯一實作：先清掉殘留的待換 → 在待換位置建好新內容 → 現有內容改名成旁置 →
/// 待換改名到 skill 位置 → 刪掉旁置（刪不掉不影響結果）。任何一步失敗都保留原本的內容，旁邊不留待換與旁置。
/// `build` 為 `None` 表示換成「不存在」（沒有待換，只把現有內容移走）。
pub(crate) fn swap_skill_location(
    fs: &dyn sw_pal::traits::FsOps,
    link: &Path,
    build: Option<&mut dyn FnMut(&Path) -> Result<(), String>>,
) -> Result<(), SwapError> {
    let stage = link.with_file_name(SWAP_STAGE_NAME);
    let aside = link.with_file_name(SWAP_ASIDE_NAME);
    let clear_stage = || {
        let _ = swap_remove(fs, &stage);
    };
    let stale = |message: String| SwapError::Swap(format!("無法清掉換 {} 用的殘留 {}：{message}", link.display(), stage.display()));
    if swap_present(fs, &stage).map_err(stale)? {
        swap_remove(fs, &stage).map_err(stale)?;
    }
    let placing = build.is_some();
    if let Some(build) = build {
        if let Err(message) = build(&stage) {
            clear_stage();
            return Err(SwapError::Build(message));
        }
    }
    let moved_aside = match swap_present(fs, link) {
        Ok(present) => present,
        Err(message) => {
            clear_stage();
            return Err(SwapError::Swap(format!("無法讀取 {} 的現況：{message}", link.display())));
        }
    };
    if moved_aside {
        if let Err(error) = fs.replace(link, &aside) {
            clear_stage();
            return Err(SwapError::Swap(format!("無法把 {} 改名讓開：{}", link.display(), error.py_message)));
        }
    }
    if placing {
        if let Err(error) = fs.replace(&stage, link) {
            clear_stage();
            if moved_aside {
                if let Err(back) = fs.replace(&aside, link) {
                    return Err(SwapError::Swap(format!(
                        "無法把新內容換到 {}：{}；而且無法把原本的內容改名回來（在 {}）：{}",
                        link.display(),
                        error.py_message,
                        aside.display(),
                        back.py_message
                    )));
                }
            }
            return Err(SwapError::Swap(format!("無法把新內容換到 {}：{}", link.display(), error.py_message)));
        }
    }
    if moved_aside {
        // 新的已就位；舊的刪不掉不影響結果，下一次處理這個位置時會先清掉。
        let _ = swap_remove(fs, &aside);
    }
    Ok(())
}

/// 補上缺少的 profile 並遷移既有的；回傳 profile 目錄。
pub(crate) fn materialize_profiles(
    ctx: &mut CliCtx<'_>,
    dirs: &UserDirs,
    force: bool,
) -> Result<PathBuf, SetupError> {
    let profiles = dirs.config.join("profiles");
    ctx.p.fs.mkdirs(&profiles).map_err(|error| {
        SetupError::Io(format!(
            "建立 profiles 目錄 {} 失敗：{}",
            profiles.display(),
            error.py_message
        ))
    })?;
    for asset in crate::assets::PROFILE_ASSETS {
        let Some(name) = asset_tail(asset.rel, "profiles/") else {
            continue;
        };
        let dest = profiles.join(name);
        if ctx.p.fs.exists(&dest) {
            if !force {
                continue;
            }
            let current = ctx.p.fs.read(&dest).map_err(|error| {
                SetupError::Io(format!(
                    "讀取既有 profile {} 失敗：{}",
                    dest.display(),
                    error.py_message
                ))
            })?;
            if let Some((updated, labels)) =
                crate::profile_migration::migrate_bytes(&current).map_err(|error| {
                    SetupError::Io(format!(
                        "檢查既有 profile {} 失敗：{}",
                        dest.display(),
                        error
                    ))
                })?
            {
                atomic_replace_profile(ctx, &dest, &current, &updated)?;
                ctx.io
                    .err_str(&format!(
                        "serialwrap setup: 已補入 profile {} 的 timeout_recovery_keys=[CTRL_C]（{}）\n",
                        dest.display(),
                        labels.join(", ")
                    ))
                    .map_err(|error| {
                        SetupError::Io(format!("寫入 setup 遷移診斷失敗：{error}"))
                    })?;
                continue;
            }
            if crate::profile_migration::contains_timeout_key(&current).map_err(|error| {
                SetupError::Io(format!(
                    "檢查既有 profile {} 失敗：{}",
                    dest.display(),
                    error
                ))
            })? {
                continue;
            }
        }
        write_asset(ctx, &dest, asset.bytes)?;
    }
    migrate_managed_profiles(ctx, &profiles)?;
    Ok(profiles)
}

/// 這次要怎麼處理 agent 讀 skill 的位置（`~/.agents/skills/serialwrap`）。
pub(crate) enum SkillLinkPolicy {
    /// 同版本重跑 setup（沒有建立備份）：只在沒有使用者內容時換掉。
    ReplaceWithoutUserContent,
    /// 升級且備份已完整記下動手前的樣子：照舊換掉。
    Replace,
    /// 升級但沒有完整備份：原封不動；字串是原因。
    Keep(String),
}

/// 回傳原因表示位置上有使用者內容：不存在或是連結都沒有；是目錄時，裡面每個檔案都要能在 data 目錄的 skill
/// （這次改寫之前的內容）或內嵌的 skill 找到同名同內容的檔案才算沒有（空目錄、少了檔案也算）。
fn user_content_reason(ctx: &CliCtx<'_>, link: &Path, data_skill: &Path) -> Option<String> {
    match ctx.p.fs.read_link(link) {
        Ok(Some(_)) => return None,
        Ok(None) => {}
        Err(error) => return Some(format!("無法讀取 {}：{}", link.display(), error.py_message)),
    }
    if !ctx.p.fs.exists(link) {
        return None;
    }
    if !ctx.p.fs.is_dir(link) {
        return Some(format!("{} 是一般檔案，不是 serialwrap 放的 skill", link.display()));
    }
    directory_user_content(ctx, link, link, data_skill)
}

fn directory_user_content(ctx: &CliCtx<'_>, base: &Path, directory: &Path, data_skill: &Path) -> Option<String> {
    let names = match ctx.p.fs.list_dir(directory) {
        Ok(names) => names,
        Err(error) => return Some(format!("無法列出 {}：{}", directory.display(), error.py_message)),
    };
    for name in names {
        let path = directory.join(&name);
        match ctx.p.fs.read_link(&path) {
            Ok(None) => {}
            Ok(Some(_)) => return Some(format!("{} 是連結", path.display())),
            Err(error) => return Some(format!("無法讀取 {}：{}", path.display(), error.py_message)),
        }
        if !ctx.p.fs.exists(&path) {
            return Some(format!("{} 的檔名無法以 UTF-8 表示", path.display()));
        }
        if ctx.p.fs.is_dir(&path) {
            if let Some(reason) = directory_user_content(ctx, base, &path, data_skill) {
                return Some(reason);
            }
        } else if ctx.p.fs.is_file(&path) {
            let relative = path.strip_prefix(base).unwrap_or(&path);
            let embedded_name = relative.components().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            let Ok(bytes) = ctx.p.fs.read(&path) else {
                return Some(format!("{} 讀不到", path.display()));
            };
            let ours_before = ctx.p.fs.read(&data_skill.join(relative)).is_ok_and(|ours| ours == bytes);
            let ours_embedded = crate::assets::SKILL_ASSETS
                .iter()
                .any(|asset| asset.rel.strip_prefix("skill/") == Some(embedded_name.as_str()) && asset.bytes == bytes.as_slice());
            if !ours_before && !ours_embedded {
                return Some(format!("{} 的內容不是 serialwrap 放的", path.display()));
            }
        } else {
            return Some(format!("{} 不是一般檔案也不是目錄", path.display()));
        }
    }
    None
}

/// skill 位置是連結、而且目標不是 data 目錄的 skill 時，回傳連結記錄的原樣目標。
/// 相對路徑以連結所在目錄解析；兩邊指向同一個目錄（含經過別的連結）就不算。
fn foreign_link_target(ctx: &CliCtx<'_>, link: &Path, data_skill: &Path) -> Option<PathBuf> {
    let recorded = ctx.p.fs.read_link(link).ok().flatten()?;
    let resolved = link.parent().map_or_else(|| recorded.clone(), |parent| parent.join(&recorded));
    let same = match (ctx.p.env.realpath(&resolved), ctx.p.env.realpath(data_skill)) {
        (Ok(left), Ok(right)) => left == right,
        _ => resolved == data_skill,
    };
    (!same).then_some(recorded)
}

pub fn materialize_assets(
    ctx: &mut CliCtx<'_>,
    dirs: &UserDirs,
    force: bool,
) -> Result<MaterializeReport, SetupError> {
    materialize_assets_with(ctx, dirs, force, SkillLinkPolicy::ReplaceWithoutUserContent)
}

pub(crate) fn materialize_assets_with(
    ctx: &mut CliCtx<'_>,
    dirs: &UserDirs,
    force: bool,
    policy: SkillLinkPolicy,
) -> Result<MaterializeReport, SetupError> {
    let profiles = materialize_profiles(ctx, dirs, force)?;

    let skill_dir = dirs.data.join("skill");
    let plain_policy = matches!(policy, SkillLinkPolicy::ReplaceWithoutUserContent);
    // 上次中斷的換位置要先放回去（升級的備份階段已處理過），才讀現況與判斷有沒有使用者內容。
    if plain_policy {
        settle_interrupted_swap(&*ctx.p.fs, &dirs.agents_skill_link).map_err(SetupError::Io)?;
    }
    // 判斷要在改寫 data 目錄的 skill 之前做：要和「這次改寫之前的內容」比對。
    let keep_reason = match policy {
        SkillLinkPolicy::Replace => None,
        SkillLinkPolicy::Keep(reason) => Some(reason),
        SkillLinkPolicy::ReplaceWithoutUserContent => {
            user_content_reason(ctx, &dirs.agents_skill_link, &skill_dir)
        }
    };
    ctx.p.fs.mkdirs(&skill_dir).map_err(|error| {
        SetupError::Io(format!(
            "建立 skill 目錄 {} 失敗：{}",
            skill_dir.display(),
            error.py_message
        ))
    })?;
    for asset in crate::assets::SKILL_ASSETS {
        let Some(name) = asset_tail(asset.rel, "skill/") else {
            continue;
        };
        write_asset(ctx, &skill_dir.join(name), asset.bytes)?;
    }
    let skill_link_kind = match keep_reason {
        None => {
            // issue 511：沒有備份的 setup 換掉連結前，記下原本連到哪裡（連到 data 目錄的 skill 不算）。
            let replaced = if plain_policy { foreign_link_target(ctx, &dirs.agents_skill_link, &skill_dir) } else { None };
            let kind = relink_skill(ctx, dirs, &skill_dir)?;
            if let Some(target) = replaced {
                ctx.io
                    .err_str(&format!(
                        "serialwrap setup: {} 原本連到 {}，已換成新版 skill；{} 的內容沒有更動，要換回去請自行重建連結\n",
                        dirs.agents_skill_link.display(),
                        target.display(),
                        target.display()
                    ))
                    .map_err(|error| SetupError::Io(format!("寫入 setup 診斷失敗：{error}")))?;
            }
            kind
        }
        Some(reason) => {
            ctx.io
                .err_str(&format!(
                    "serialwrap setup: 保留 {}，未換成新版 skill：{reason}；要改用新版 skill，請把該目錄移走後再執行一次 serialwrap setup\n",
                    dirs.agents_skill_link.display()
                ))
                .map_err(|error| SetupError::Io(format!("寫入 setup 診斷失敗：{error}")))?;
            if ctx.p.fs.read_link(&dirs.agents_skill_link).ok().flatten().is_some() {
                LinkKind::Symlink
            } else {
                LinkKind::Copied
            }
        }
    };

    if let Ok(Some(target)) = ctx.p.fs.read_link(&dirs.legacy_agents_skill_link) {
        let target_text = target.to_string_lossy();
        if target
            .file_name()
            .is_some_and(|name| name == "serialwrap-mcp")
            || target_text.contains("custom-skills/serialwrap-mcp")
        {
            ctx.p
                .fs
                .remove_tree(&dirs.legacy_agents_skill_link)
                .map_err(|error| {
                    SetupError::Io(format!(
                        "移除舊 skill link {} 失敗：{}",
                        dirs.legacy_agents_skill_link.display(),
                        error.py_message
                    ))
                })?;
        }
    }

    let bin = if ctx.p.caps.console_kind == ConsoleKind::Pty {
        ctx.p.fs.mkdirs(&dirs.bin).map_err(|error| {
            SetupError::Io(format!(
                "建立 wrapper 目錄 {} 失敗：{}",
                dirs.bin.display(),
                error.py_message
            ))
        })?;
        for asset in crate::assets::TOOL_ASSETS {
            let Some(source_name) = asset_tail(asset.rel, "tools/") else {
                continue;
            };
            let Some((_, dest_name)) = crate::assets::WRAPPER_MAP
                .iter()
                .find(|(rel, _)| *rel == source_name)
            else {
                continue;
            };
            let dest = dirs.bin.join(dest_name);
            write_asset(ctx, &dest, asset.bytes)?;
            ctx.p.fs.set_mode(&dest, 0o755).map_err(|error| {
                SetupError::Io(format!(
                    "設定 wrapper 權限 {} 失敗：{}",
                    dest.display(),
                    error.py_message
                ))
            })?;
        }
        Some(dirs.bin.clone())
    } else {
        None
    };

    Ok(MaterializeReport {
        profiles,
        skill_link: dirs.agents_skill_link.clone(),
        skill_link_kind,
        bin,
    })
}

pub fn detect_legacy_install(ctx: &CliCtx<'_>, home: &Path) -> Option<PyDict> {
    let paul_tools = home.join(".paul_tools");
    let serialwrap = paul_tools.join("serialwrap");
    if !ctx.p.fs.exists(&serialwrap) {
        return None;
    }
    let minicom_symlink = [paul_tools.join("minicom"), home.join(".local/bin/minicom")]
        .iter()
        .any(|path| ctx.p.fs.read_link(path).ok().flatten().is_some());
    let old_state = Path::new("/tmp/serialwrap/state.json");
    let mut result = PyDict::new();
    result.insert("path", PyValue::Str(paul_tools.display().to_string()));
    result.insert("serialwrap", PyValue::Bool(true));
    result.insert("minicom_symlink", PyValue::Bool(minicom_symlink));
    result.insert(
        "state_json",
        if ctx.p.fs.exists(old_state) {
            PyValue::Str(old_state.display().to_string())
        } else {
            PyValue::Null
        },
    );
    result.insert(
        "hint",
        PyValue::Str(
            "偵測到舊版 ~/.paul_tools 安裝。建議退役步驟：1) 停掉舊 daemon（若仍在跑）；2) 移除 shadow 二進位 ~/.paul_tools/serialwrap 與 minicom 符號連結；3) 從 shell rc 移除 ~/.paul_tools 的 PATH export。新版改以 pipx 安裝（~/.local/bin）並以 XDG 路徑運作，不需 ~/.paul_tools。本指令不會自動刪除任何檔案。"
                .to_string(),
        ),
    );
    Some(result)
}

pub struct WslInfo {
    pub wsl: bool,
    pub already: bool,
    pub enabled_now: bool,
    pub needs_restart: bool,
    pub rc: Option<i32>,
    pub hint: Option<String>,
    pub pending: Vec<Vec<String>>,
}

pub fn ensure_wsl_systemd(
    ctx: &CliCtx<'_>,
    home: &Path,
    target: &SupervisionMode,
    with_sudo: bool,
) -> WslInfo {
    if !ctx.p.env.is_wsl() {
        return WslInfo {
            wsl: false,
            already: false,
            enabled_now: false,
            needs_restart: false,
            rc: None,
            hint: None,
            pending: Vec::new(),
        };
    }
    if ctx.p.env.has_systemd() {
        return WslInfo {
            wsl: true,
            already: true,
            enabled_now: false,
            needs_restart: false,
            rc: None,
            hint: None,
            pending: Vec::new(),
        };
    }

    let existing = ctx
        .p
        .fs
        .read(Path::new("/etc/wsl.conf"))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default();
    let staging = home.join(".local/share/serialwrap/wsl.conf");
    let merged = crate::wslconf::merge_wsl_conf_systemd(&existing);
    let stage_ok = write_asset(ctx, &staging, merged.as_bytes()).is_ok();
    let argv = vec![
        "sudo".to_string(),
        "install".to_string(),
        "-m".to_string(),
        "0644".to_string(),
        staging.display().to_string(),
        "/etc/wsl.conf".to_string(),
    ];
    let wants_systemd = matches!(
        target,
        SupervisionMode::SystemdUser | SupervisionMode::SystemdSystem
    );
    let run = stage_ok && wants_systemd && with_sudo;
    let output = if run {
        ctx.p.env.run(&argv, Some(Duration::from_secs(30))).ok()
    } else {
        None
    };
    let rc = output.as_ref().map(|result| result.rc);
    let enabled_now = rc == Some(0);
    let pending = if !run { vec![argv] } else { Vec::new() };
    WslInfo {
        wsl: true,
        already: false,
        enabled_now,
        needs_restart: enabled_now,
        rc,
        hint: enabled_now.then(|| {
            "已寫入 /etc/wsl.conf [boot] systemd=true；請在 Windows 端執行 `wsl --shutdown`，重新進入 WSL 後再跑一次 `serialwrap setup --system --with-sudo`。".to_string()
        }),
        pending,
    }
}

pub fn render_user_unit(exec_start: &str) -> String {
    supervisor_defs::render_user_unit(exec_start)
}

pub fn render_system_unit(exec_start: &str, run_user: &str) -> String {
    supervisor_defs::render_system_unit(exec_start, run_user)
}

fn mode_value(mode: &SupervisionMode) -> PyValue {
    PyValue::Str(mode.as_str().to_string())
}

fn available_modes(ctx: &CliCtx<'_>) -> Vec<SupervisionMode> {
    ctx.p.service.supported_modes()
}

fn invalid_mode(target: &SupervisionMode, modes: &[SupervisionMode]) -> PyDict {
    let joined = modes
        .iter()
        .map(SupervisionMode::as_str)
        .collect::<Vec<_>>()
        .join("、");
    output::error_resp(
        ErrorCode::InvalidArgs,
        Some(&format!(
            "監管模式 {} 不適用於本平台（可用：{}）",
            target.as_str(),
            joined
        )),
    )
}

fn mode_for_config(config: Option<&RuntimeConfig>) -> SupervisionMode {
    match config.and_then(RuntimeConfig::mode) {
        Some(value) if py_truthy_of(value) => SupervisionMode::parse(&py_str_of(value)),
        _ => SupervisionMode::OnDemand,
    }
}

fn flag(ns: &Namespace, key: &str) -> bool {
    matches!(ns.get(key), ArgValue::Bool(true))
}

/// `setup` 的獨立選用元件步驟；不與 serialwrap 本體安裝交易混在一起。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OptionalStep {
    InstallCom0com { pair: (String, String) },
    RemoveCom0com,
}

const COM0COM_EXPERIMENTAL_LINE: &str =
    "serialwrap: com0com 選用元件為實驗性（Spike 1 未全數通過）";

fn optional_components(com0com: PyDict) -> PyValue {
    let mut components = PyDict::new();
    components.insert("com0com", PyValue::Dict(com0com));
    PyValue::Dict(components)
}

fn com0com_result(
    installed: Option<bool>,
    removed: Option<bool>,
    left_installed: Option<bool>,
    reason: Option<&str>,
    helper_rc: Option<i32>,
    experimental: bool,
) -> PyDict {
    let mut result = PyDict::new();
    if let Some(value) = installed {
        result.insert("installed", PyValue::Bool(value));
    }
    if let Some(value) = removed {
        result.insert("removed", PyValue::Bool(value));
    }
    if let Some(value) = left_installed {
        result.insert("left_installed", PyValue::Bool(value));
    }
    result.insert(
        "reason",
        reason
            .map(|value| PyValue::Str(value.to_string()))
            .unwrap_or(PyValue::Null),
    );
    result.insert(
        "helper_rc",
        helper_rc
            .map(|value| PyValue::Int(PyInt::Small(i128::from(value))))
            .unwrap_or(PyValue::Null),
    );
    result.insert("experimental", PyValue::Bool(experimental));
    result
}

fn optional_failure(
    step: &OptionalStep,
    reason: &str,
    helper_rc: Option<i32>,
    experimental: bool,
) -> PyDict {
    let installing = matches!(step, OptionalStep::InstallCom0com { .. });
    com0com_result(
        installing.then_some(false),
        (!installing).then_some(false),
        None,
        Some(reason),
        helper_rc,
        experimental,
    )
}

fn component_from_bundle(
    ctx: &CliCtx<'_>,
    bundle: &Path,
) -> Result<Option<sw_proto::release_manifest::Com0comComponent>, ()> {
    let path = bundle.join("release-manifest.json");
    if !ctx.p.fs.exists(&path) {
        return Ok(None);
    }
    let bytes = ctx.p.fs.read(&path).map_err(|_| ())?;
    let text = String::from_utf8(bytes).map_err(|_| ())?;
    let manifest = sw_proto::release_manifest::parse_manifest(&text).map_err(|_| ())?;
    Ok(manifest.com0com())
}

fn manifest_from_bundle(
    ctx: &CliCtx<'_>,
    bundle: &Path,
) -> Result<Option<sw_proto::release_manifest::ReleaseManifest>, ()> {
    let path = bundle.join("release-manifest.json");
    if !ctx.p.fs.exists(&path) {
        return Ok(None);
    }
    let bytes = ctx.p.fs.read(&path).map_err(|_| ())?;
    let text = String::from_utf8(bytes).map_err(|_| ())?;
    sw_proto::release_manifest::parse_manifest(&text)
        .map(Some)
        .map_err(|_| ())
}

fn default_com0com_pair(ctx: &CliCtx<'_>, bundle: &Path) -> Option<(String, String)> {
    component_from_bundle(ctx, bundle)
        .ok()
        .flatten()
        .map(|component| component.default_pair)
}

fn com0com_component_absent(installing: bool) -> PyDict {
    com0com_result(
        installing.then_some(false),
        (!installing).then_some(false),
        None,
        Some("component_absent"),
        None,
        false,
    )
}

fn helper_argv(step: &OptionalStep, pair: &(String, String)) -> Vec<String> {
    let action = match step {
        OptionalStep::InstallCom0com { .. } => "install",
        OptionalStep::RemoveCom0com => "remove",
    };
    vec![
        action.into(),
        "--pair".into(),
        format!("CNCA0={},CNCB0={}", pair.0, pair.1),
    ]
}

/// 執行 bundle manifest 宣告的 com0com 步驟；任何選用元件失敗均不改變基本安裝結果。
pub fn run_optional_step(ctx: &mut CliCtx<'_>, bundle: &Path, step: OptionalStep) -> PyDict {
    let manifest = match manifest_from_bundle(ctx, bundle) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => return optional_failure(&step, "component_absent", None, false),
        Err(()) => return optional_failure(&step, "helper_failed", None, false),
    };
    let Some(component) = manifest.com0com() else {
        return optional_failure(&step, "component_absent", None, false);
    };
    if component.experimental {
        let _ = ctx.io.err_str(&format!("{COM0COM_EXPERIMENTAL_LINE}\n"));
    }
    let pair = match &step {
        OptionalStep::InstallCom0com { pair } => pair,
        OptionalStep::RemoveCom0com => &component.default_pair,
    };
    if pair != &component.default_pair {
        return optional_failure(&step, "helper_failed", None, component.experimental);
    }
    if matches!(&step, OptionalStep::InstallCom0com { .. }) {
        match sw_pal::com0com::list_pairs_from_registry(ctx.p.registry.as_ref()) {
            Ok(pairs)
                if pairs.iter().any(|installed| {
                    installed.a_name.eq_ignore_ascii_case(&pair.0)
                        && installed.b_name.eq_ignore_ascii_case(&pair.1)
                }) =>
            {
                return com0com_result(Some(true), None, None, None, None, component.experimental);
            }
            Ok(_) | Err(_) => {}
        }
    }

    // 只在即將執行提權 helper 前驗證本次使用的已安裝版本目錄。
    if install_layout::verify_bundle(ctx, bundle, &manifest).is_err() {
        return optional_failure(&step, "helper_failed", None, component.experimental);
    }

    let helper = bundle.join(&component.helper.path);
    let args = helper_argv(&step, pair);
    match ctx.p.process.spawn_elevated(&helper, &args) {
        Ok(sw_pal::ElevatedOutcome::Declined) => com0com_result(
            matches!(&step, OptionalStep::InstallCom0com { .. }).then_some(false),
            matches!(&step, OptionalStep::RemoveCom0com).then_some(false),
            None,
            Some("elevation_declined"),
            None,
            component.experimental,
        ),
        Ok(sw_pal::ElevatedOutcome::Exited(0)) => match step {
            OptionalStep::InstallCom0com { .. } => com0com_result(
                Some(true),
                None,
                None,
                None,
                Some(0),
                component.experimental,
            ),
            OptionalStep::RemoveCom0com => com0com_result(
                None,
                Some(true),
                None,
                None,
                Some(0),
                component.experimental,
            ),
        },
        Ok(sw_pal::ElevatedOutcome::Exited(rc)) => {
            optional_failure(&step, "helper_failed", Some(rc), component.experimental)
        }
        Err(_) => optional_failure(&step, "helper_failed", None, component.experimental),
    }
}

/// 回傳目前已安裝版本目錄；提權操作不採用 `SERIALWRAP_RELEASE_MANIFEST` 覆寫。
fn current_installed_bundle(ctx: &CliCtx<'_>) -> Option<PathBuf> {
    let root = install_layout::resolve_install_root(ctx);
    let current = install_layout::read_current(&root).ok()??;
    let flavor = if ctx.p.caps.path_flavor == sw_pal::PalPathFlavor::Windows {
        sw_proto::pypath::PathFlavor::Windows
    } else {
        sw_proto::pypath::PathFlavor::Posix
    };
    if sw_proto::pypath::isabs(flavor, &current.dir) {
        Some(PathBuf::from(current.dir))
    } else {
        Some(root.versions.join(current.bundle_version))
    }
}

fn add_optional_install_result(
    ctx: &mut CliCtx<'_>,
    report: &mut crate::rollback::UpdateReport,
) {
    let result = match current_installed_bundle(ctx) {
        Some(bundle) => match default_com0com_pair(ctx, &bundle) {
            Some(pair) => run_optional_step(ctx, &bundle, OptionalStep::InstallCom0com { pair }),
            None => com0com_component_absent(true),
        },
        None => com0com_component_absent(true),
    };
    report
        .detail
        .insert("optional_components", optional_components(result));
}

/// com0com 為 Windows 專屬選用元件（SC-36）；非 Windows 平台不查登錄、不輸出 `optional_components`。
fn com0com_applicable(ctx: &CliCtx<'_>) -> bool {
    ctx.p.caps.path_flavor == PalPathFlavor::Windows
}

fn installed_com0com_status(ctx: &CliCtx<'_>) -> Option<PyDict> {
    if !com0com_applicable(ctx) {
        return None;
    }
    let pairs = sw_pal::com0com::list_pairs_from_registry(ctx.p.registry.as_ref()).ok()?;
    let exists = pairs.iter().any(|pair| {
        pair.a_name.eq_ignore_ascii_case(DEFAULT_COM0COM_PAIR.0)
            && pair.b_name.eq_ignore_ascii_case(DEFAULT_COM0COM_PAIR.1)
    });
    exists.then(|| com0com_result(Some(true), None, None, None, None, true))
}

fn add_installed_com0com_status(
    ctx: &CliCtx<'_>,
    report: &mut crate::rollback::UpdateReport,
) {
    let Some(result) = installed_com0com_status(ctx) else {
        return;
    };
    report
        .detail
        .insert("optional_components", optional_components(result));
}

fn add_left_installed_report(
    ctx: &CliCtx<'_>,
    report: &mut crate::rollback::UpdateReport,
) {
    if !com0com_applicable(ctx) {
        return;
    }
    let pair_exists = sw_pal::com0com::list_pairs_from_registry(ctx.p.registry.as_ref())
        .is_ok_and(|pairs| {
            pairs.iter().any(|pair| {
                pair.a_name.eq_ignore_ascii_case(DEFAULT_COM0COM_PAIR.0)
                    && pair.b_name.eq_ignore_ascii_case(DEFAULT_COM0COM_PAIR.1)
            })
        });
    if pair_exists {
        let mut detail = PyDict::new();
        detail.insert("left_installed", PyValue::Bool(true));
        let mut components = PyDict::new();
        components.insert("com0com", PyValue::Dict(detail));
        report
            .detail
            .insert("optional_components", PyValue::Dict(components));
    }
}

pub fn resolve_target_mode(ns: &Namespace, ctx: &CliCtx<'_>) -> Result<SupervisionMode, PyDict> {
    let modes = available_modes(ctx);
    let target = if flag(ns, "user") {
        SupervisionMode::SystemdUser
    } else if flag(ns, "system") {
        SupervisionMode::SystemdSystem
    } else if flag(ns, "on_demand") {
        SupervisionMode::OnDemand
    } else if flag(ns, "windows_task") {
        SupervisionMode::WindowsTask
    } else if flag(ns, "windows_service") {
        SupervisionMode::WindowsService
    } else if modes.contains(&SupervisionMode::WindowsTask) {
        SupervisionMode::WindowsTask
    } else if ctx.p.env.has_systemd() && modes.contains(&SupervisionMode::SystemdUser) {
        SupervisionMode::SystemdUser
    } else {
        SupervisionMode::OnDemand
    };
    if modes.contains(&target) {
        Ok(target)
    } else {
        Err(invalid_mode(&target, &modes))
    }
}

fn pydict_argvs(argvs: &[Vec<String>]) -> PyValue {
    PyValue::List(
        argvs
            .iter()
            .map(|argv| PyValue::List(argv.iter().cloned().map(PyValue::Str).collect()))
            .collect(),
    )
}

fn py_strings(items: &[String]) -> PyValue {
    PyValue::List(items.iter().cloned().map(PyValue::Str).collect())
}

fn add_result_argvs(result: &mut PyDict, key: &str, records: &[CmdRecord]) {
    let argvs: Vec<Vec<String>> = records.iter().map(|record| record.argv.clone()).collect();
    result.insert(key, pydict_argvs(&argvs));
}

pub(crate) fn home_dir(ctx: &CliCtx<'_>) -> PathBuf {
    let env_home = if ctx.p.caps.path_flavor == PalPathFlavor::Windows {
        ctx.env
            .get("USERPROFILE")
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let drive = ctx.env.get("HOMEDRIVE")?;
                let path = ctx.env.get("HOMEPATH")?;
                Some(format!("{drive}{path}"))
            })
    } else {
        ctx.env
            .get("HOME")
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    env_home
        .or_else(|| ctx.p.env.current_user_home())
        .or_else(|| ctx.env.get("HOME").map(str::to_string))
        .or_else(|| ctx.env.get("USERPROFILE").map(str::to_string))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("~"))
}

fn path_join(ctx: &CliCtx<'_>, base: &Path, child: &str) -> PathBuf {
    if ctx.p.caps.path_flavor == PalPathFlavor::Windows {
        PathBuf::from(format!("{}\\{}", base.display(), child.replace('/', "\\")))
    } else {
        // `posixpath.join`：POSIX 產物（systemd unit 等）一律以 `/` 分隔，不受主機分隔符影響。
        PathBuf::from(sw_proto::pypath::join(
            sw_proto::pypath::PathFlavor::Posix,
            &base.to_string_lossy(),
            &[child],
        ))
    }
}

fn system_run_user(ctx: &CliCtx<'_>) -> String {
    ctx.p
        .env
        .var("SUDO_USER")
        .filter(|value| !value.is_empty())
        .or_else(|| ctx.p.env.var("USER").filter(|value| !value.is_empty()))
        .or_else(|| ctx.p.env.var("LOGNAME").filter(|value| !value.is_empty()))
        .unwrap_or_else(|| ctx.p.env.user_identity())
}

pub(crate) fn stage_system_unit(ctx: &CliCtx<'_>, home: &Path) -> Result<PathBuf, SetupError> {
    let staging = home.join(".local/share/serialwrap/serialwrap.service");
    let root = install_layout::resolve_install_root(ctx);
    let executable = path_join(
        ctx,
        &root.bin,
        if ctx.p.caps.path_flavor == PalPathFlavor::Windows {
            "serialwrapd.exe"
        } else {
            "serialwrapd"
        },
    );
    let exec_start = format!(
        "{} --socket /run/serialwrap/serialwrapd.sock --profile-dir /etc/serialwrap/profiles",
        executable.display()
    );
    let run_user = system_run_user(ctx);
    write_asset(
        ctx,
        &staging,
        render_system_unit(&exec_start, &run_user).as_bytes(),
    )?;
    Ok(staging)
}

pub(crate) fn stage_system_profiles(
    ctx: &mut CliCtx<'_>,
    home: &Path,
) -> Result<PathBuf, SetupError> {
    let staging = home.join(".local/share/serialwrap/system-profiles");
    ctx.p.fs.mkdirs(&staging).map_err(io_error)?;
    for asset in crate::assets::PROFILE_ASSETS {
        let Some(name) = asset_tail(asset.rel, "profiles/") else {
            continue;
        };
        let dest = staging.join(name);
        if ctx.p.fs.exists(&dest) {
            let current = ctx.p.fs.read(&dest).map_err(|error| {
                SetupError::Io(format!(
                    "讀取既有 system profile {} 失敗：{}",
                    dest.display(),
                    error.py_message
                ))
            })?;
            if crate::profile_migration::contains_timeout_key(&current).map_err(|error| {
                SetupError::Io(format!(
                    "檢查既有 system profile {} 失敗：{}",
                    dest.display(),
                    error
                ))
            })? {
                continue;
            }
            if let Some((updated, labels)) = crate::profile_migration::migrate_bytes(&current)
                .map_err(|error| {
                    SetupError::Io(format!(
                        "遷移 system profile {} 失敗：{}",
                        dest.display(),
                        error
                    ))
                })?
            {
                atomic_replace_profile(ctx, &dest, &current, &updated)?;
                let _ = ctx.io.err_str(&format!("serialwrap setup: 已補入 system profile {} 的 timeout_recovery_keys=[CTRL_C]（{}）\n", dest.display(), labels.join(", ")));
                continue;
            }
        }
        write_asset(ctx, &dest, asset.bytes)?;
    }
    migrate_managed_profiles(ctx, &staging)?;
    Ok(staging)
}

fn system_install_plan(
    ctx: &mut CliCtx<'_>,
    home: &Path,
    include_start: bool,
) -> Result<Vec<Vec<String>>, SetupError> {
    let unit = stage_system_unit(ctx, home)?;
    let profiles = stage_system_profiles(ctx, home)?;
    let mut commands = vec![
        vec![
            "sudo".to_string(),
            "install".to_string(),
            "-m".to_string(),
            "0644".to_string(),
            unit.display().to_string(),
            "/etc/systemd/system/serialwrap.service".to_string(),
        ],
        vec![
            "sudo".to_string(),
            "mkdir".to_string(),
            "-p".to_string(),
            "/etc/serialwrap/profiles".to_string(),
        ],
        system_profile_migration_argv()?,
        vec![
            "sudo".to_string(),
            "cp".to_string(),
            "-r".to_string(),
            "-n".to_string(),
            format!("{}/.", profiles.display()),
            "/etc/serialwrap/profiles".to_string(),
        ],
        vec![
            "sudo".to_string(),
            "systemctl".to_string(),
            "daemon-reload".to_string(),
        ],
        vec![
            "sudo".to_string(),
            "systemctl".to_string(),
            "enable".to_string(),
            "serialwrap".to_string(),
        ],
    ];
    if include_start {
        commands.push(vec![
            "sudo".to_string(),
            "systemctl".to_string(),
            "start".to_string(),
            "serialwrap".to_string(),
        ]);
    }
    Ok(commands)
}

fn run_command(ctx: &CliCtx<'_>, argv: &[String]) -> CmdRecord {
    let rc = ctx
        .p
        .env
        .run(argv, None)
        .map(|output| output.rc)
        .unwrap_or(-1);
    CmdRecord {
        argv: argv.to_vec(),
        rc,
    }
}

fn run_system_file_commands(ctx: &mut CliCtx<'_>, argvs: &[Vec<String>]) -> Vec<CmdRecord> {
    let mut records = Vec::with_capacity(argvs.len());
    for argv in argvs {
        let is_migration = argv
            .iter()
            .any(|arg| arg == &format!("{}=1", INTERNAL_SYSTEM_PROFILE_MIGRATION_ENV));
        let result = ctx.p.env.run(argv, None);
        let rc = match result {
            Ok(output) => {
                if is_migration && !output.stderr.is_empty() {
                    let _ = ctx.io.err_str(&output.stderr);
                }
                output.rc
            }
            Err(_) => -1,
        };
        records.push(CmdRecord {
            argv: argv.clone(),
            rc,
        });
        if is_migration && rc != 0 {
            break;
        }
    }
    records
}

fn run_records(ctx: &CliCtx<'_>, argvs: &[Vec<String>]) -> Vec<CmdRecord> {
    argvs.iter().map(|argv| run_command(ctx, argv)).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonCodeAssessment {
    pub checked: bool,
    pub stale: bool,
    pub reason: Option<String>,
    pub daemon: Option<String>,
    pub installed: Option<String>,
}

/// 純函式：依 Python `daemon_code_assessment` 的順序比較兩端指紋。
pub fn daemon_code_assessment(
    daemon_running: bool,
    daemon_fingerprint: Option<&str>,
    installed_fingerprint: Option<&str>,
) -> DaemonCodeAssessment {
    let mut assessment = DaemonCodeAssessment {
        checked: false,
        stale: false,
        reason: None,
        daemon: daemon_fingerprint
            .filter(|fingerprint| !fingerprint.is_empty())
            .map(str::to_string),
        installed: installed_fingerprint.map(str::to_string),
    };
    if !daemon_running {
        assessment.reason = Some("daemon_unreachable".to_string());
        return assessment;
    }
    if installed_fingerprint.is_none_or(str::is_empty) {
        assessment.reason = Some("installed_fingerprint_unavailable".to_string());
        return assessment;
    }

    assessment.checked = true;
    if daemon_fingerprint.is_none_or(str::is_empty) {
        assessment.stale = true;
        assessment.reason = Some("daemon_no_fingerprint".to_string());
    } else if daemon_fingerprint != installed_fingerprint {
        assessment.stale = true;
        assessment.reason = Some("fingerprint_mismatch".to_string());
    } else {
        assessment.reason = Some("match".to_string());
    }
    assessment
}

/// 只在 systemd 模式查詢服務；`active` 必須同時符合成功 rc 與精確狀態字串。
pub fn service_is_active(ctx: &CliCtx<'_>, mode: &SupervisionMode) -> bool {
    let argv = match mode {
        SupervisionMode::SystemdUser => vec![
            "systemctl".to_string(),
            "--user".to_string(),
            "is-active".to_string(),
            "serialwrap".to_string(),
        ],
        SupervisionMode::SystemdSystem => vec![
            "systemctl".to_string(),
            "is-active".to_string(),
            "serialwrap".to_string(),
        ],
        _ => return false,
    };
    ctx.p
        .env
        .run(&argv, None)
        .is_ok_and(|output| output.rc == 0 && py_strip(&output.stdout) == "active")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonRestartAction {
    NotChecked,
    None,
    SkippedNoRestartFlag,
    ModeTransition,
    ManualRestart,
    SkippedFlashing,
    ServiceInactive,
    Restart,
}

impl DaemonRestartAction {
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            Self::NotChecked => None,
            Self::None => Some("none"),
            Self::SkippedNoRestartFlag => Some("skipped_no_restart_flag"),
            Self::ModeTransition => Some("mode_transition"),
            Self::ManualRestart => Some("manual_restart"),
            Self::SkippedFlashing => Some("skipped_flashing"),
            Self::ServiceInactive => Some("service_inactive"),
            Self::Restart => Some("restart"),
        }
    }
}

/// 選擇指紋更新動作；除最後一關外不查服務，`force` 不會解除 flash 重啟護欄。
pub fn select_daemon_restart_action(
    ctx: &CliCtx<'_>,
    old_mode: &SupervisionMode,
    target_mode: &SupervisionMode,
    assessment: &DaemonCodeAssessment,
    no_restart: bool,
    any_flashing: bool,
    _force: bool,
) -> DaemonRestartAction {
    if !assessment.stale {
        return if assessment.checked {
            DaemonRestartAction::None
        } else {
            DaemonRestartAction::NotChecked
        };
    }
    if no_restart {
        return DaemonRestartAction::SkippedNoRestartFlag;
    }
    if old_mode != target_mode {
        return DaemonRestartAction::ModeTransition;
    }
    if target_mode == &SupervisionMode::OnDemand {
        return DaemonRestartAction::ManualRestart;
    }
    if any_flashing {
        return DaemonRestartAction::SkippedFlashing;
    }
    if !service_is_active(ctx, target_mode) {
        return DaemonRestartAction::ServiceInactive;
    }
    DaemonRestartAction::Restart
}

fn service_argv(mode: &SupervisionMode, action: ServiceAction, with_sudo: bool) -> Vec<String> {
    match mode {
        SupervisionMode::SystemdUser => vec![
            "systemctl".into(),
            "--user".into(),
            action.as_str().into(),
            "serialwrap".into(),
        ],
        SupervisionMode::SystemdSystem if with_sudo => vec![
            "sudo".into(),
            "systemctl".into(),
            action.as_str().into(),
            "serialwrap".into(),
        ],
        SupervisionMode::WindowsTask if action == ServiceAction::Start => vec![
            "schtasks".into(),
            "/Run".into(),
            "/TN".into(),
            "serialwrap".into(),
        ],
        SupervisionMode::WindowsService if action == ServiceAction::Start => {
            vec!["sc.exe".into(), "start".into(), "serialwrap".into()]
        }
        _ => Vec::new(),
    }
}

fn extend_records(ran: &mut Vec<Vec<String>>, records: &[CmdRecord]) {
    ran.extend(records.iter().map(|record| record.argv.clone()));
}

fn check_windows_task_install(records: &[CmdRecord]) -> Result<(), ReconcileError> {
    if let Some(failed) = records.iter().find(|record| record.rc != 0) {
        return Err(ReconcileError::Config(format!(
            "windows-task 工作註冊失敗，rc={}",
            failed.rc
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OldStop {
    Reconcile,
    /// OD-48 D2：舊 daemon 已由 legacy 路徑停止並確認結束；不得再送停止，只停用舊監管項。
    AlreadyStopped,
    HandedOff {
        token: String,
        ran: Vec<Vec<String>>,
    },
}

pub struct ReconcileRequest {
    pub old_mode: SupervisionMode,
    pub target_mode: SupervisionMode,
    pub home: PathBuf,
    pub daemon_running: bool,
    pub daemon_id: DaemonIdentity,
    pub old_endpoint: String,
    pub any_flashing: bool,
    pub with_sudo: bool,
    pub force: bool,
    pub hold_target: bool,
    pub socket_path: Option<String>,
    pub config_path: PathBuf,
    pub old_stop: OldStop,
    /// 僅由上層在同模式 systemd 刷新後明確要求時執行 daemon restart。
    pub restart_daemon: bool,
    /// 自動選 Windows 埠時以原始 YAML 文字寫回設定，避免改動其他內容。
    pub preserve_config_format: bool,
}

#[derive(Debug)]
pub enum ReconcileError {
    FlashingBusy(String),
    WaitOldExitTimeout { partial: PyDict },
    Config(String),
}

fn result_base(
    req: &ReconcileRequest,
    mode: &SupervisionMode,
    ran: &[Vec<String>],
    pending: &[Vec<String>],
) -> PyDict {
    let mut result = PyDict::new();
    result.insert("mode", mode_value(mode));
    result.insert("transitioned", PyValue::Bool(false));
    result.insert("applied", PyValue::Bool(true));
    result.insert("ran", pydict_argvs(ran));
    result.insert("pending_sudo", pydict_argvs(pending));
    let _ = req;
    result
}

fn pending_only(req: &ReconcileRequest, pending: &[Vec<String>], warning: Option<&str>) -> PyDict {
    let mut result = PyDict::new();
    result.insert("mode", mode_value(&req.old_mode));
    result.insert("requested_mode", mode_value(&req.target_mode));
    result.insert("transitioned", PyValue::Bool(false));
    result.insert("applied", PyValue::Bool(false));
    result.insert("ran", pydict_argvs(&[]));
    result.insert("pending_sudo", pydict_argvs(pending));
    if let Some(warning) = warning {
        result.insert("warnings", py_strings(&[warning.to_string()]));
    }
    result
}

fn windows_service_definition(ctx: &CliCtx<'_>, socket: &str, held: bool) -> SupervisorDefinition {
    let root = install_layout::resolve_install_root(ctx);
    let executable = path_join(ctx, &root.bin, "serialwrapd.exe");
    SupervisorDefinition {
        mode: SupervisionMode::WindowsService,
        name: "serialwrap".to_string(),
        exec: vec![
            executable.display().to_string(),
            "--socket".to_string(),
            socket.to_string(),
        ],
        working_dir: Some(root.bin),
        run_user: None,
        env: Vec::new(),
        definition_path: None,
        register_held: held,
    }
}

fn windows_task_definition(ctx: &CliCtx<'_>, socket: &str) -> SupervisorDefinition {
    let root = install_layout::resolve_install_root(ctx);
    let executable = path_join(ctx, &root.bin, "serialwrapd.exe");
    let definition_path = path_join(ctx, &root.supervisor, "serialwrap.task.xml");
    SupervisorDefinition {
        mode: SupervisionMode::WindowsTask,
        name: "serialwrap".to_string(),
        exec: vec![
            executable.display().to_string(),
            "--socket".to_string(),
            socket.to_string(),
        ],
        working_dir: Some(root.bin),
        run_user: None,
        env: Vec::new(),
        definition_path: Some(definition_path),
        register_held: false,
    }
}

fn pending_privileged(
    ctx: &mut CliCtx<'_>,
    req: &ReconcileRequest,
) -> Result<Option<PyDict>, ReconcileError> {
    let mut pending = Vec::new();
    let changes_mode = req.old_mode != req.target_mode;
    let old_system_transition = changes_mode && req.old_mode == SupervisionMode::SystemdSystem;
    let target_system = req.target_mode == SupervisionMode::SystemdSystem;
    let windows_service_transition = changes_mode
        && (req.old_mode == SupervisionMode::WindowsService
            || req.target_mode == SupervisionMode::WindowsService);

    if old_system_transition && !req.with_sudo {
        pending.push(vec![
            "sudo".into(),
            "systemctl".into(),
            "stop".into(),
            "serialwrap".into(),
        ]);
        pending.push(vec![
            "sudo".into(),
            "systemctl".into(),
            "disable".into(),
            "serialwrap".into(),
        ]);
    }
    if target_system && !req.with_sudo {
        pending.extend(
            system_install_plan(ctx, &req.home, req.old_mode != req.target_mode).map_err(
                |error| ReconcileError::Config(format!("system unit staging 失敗：{error:?}")),
            )?,
        );
    }

    let restart_pending = req.restart_daemon
        && req.old_mode == req.target_mode
        && req.target_mode == SupervisionMode::SystemdSystem
        && !req.with_sudo;
    if restart_pending {
        pending.push(service_argv(&req.target_mode, ServiceAction::Restart, true));
    }

    if windows_service_transition {
        if req.target_mode == SupervisionMode::WindowsService {
            let def =
                windows_service_definition(ctx, req.socket_path.as_deref().unwrap_or(""), false);
            pending.extend(ctx.p.service.install_plan(&def));
        }
        if req.old_mode == SupervisionMode::WindowsService {
            pending.push(vec!["sc.exe".into(), "stop".into(), "serialwrap".into()]);
            pending.push(vec![
                "sc.exe".into(),
                "config".into(),
                "serialwrap".into(),
                "start=".into(),
                "disabled".into(),
            ]);
        }
        let warning = "windows-service 依 OD-12 須完成多使用者認證／授權後才可部署；本版只列出 pending_sudo 指令，不自動安裝";
        return Ok(Some(pending_only(req, &pending, Some(warning))));
    }

    if !pending.is_empty() {
        let mut result = pending_only(req, &pending, None);
        if req.restart_daemon {
            result.insert(
                "daemon_restart",
                if restart_pending {
                    PyValue::Str("pending_sudo".into())
                } else {
                    PyValue::Null
                },
            );
        }
        return Ok(Some(result));
    }
    Ok(None)
}

pub fn reconcile_stops_old(_ctx: &CliCtx<'_>, req: &ReconcileRequest) -> bool {
    if req.old_mode == req.target_mode
        || req.old_mode == SupervisionMode::WindowsService
        || req.target_mode == SupervisionMode::WindowsService
        || (!req.with_sudo
            && (req.old_mode == SupervisionMode::SystemdSystem
                || req.target_mode == SupervisionMode::SystemdSystem))
    {
        return false;
    }
    match req.old_mode {
        SupervisionMode::OnDemand => req.daemon_running,
        SupervisionMode::SystemdUser
        | SupervisionMode::SystemdSystem
        | SupervisionMode::WindowsTask => true,
        SupervisionMode::WindowsService | SupervisionMode::Other(_) => false,
    }
}

fn stop_old(
    ctx: &mut CliCtx<'_>,
    req: &ReconcileRequest,
    ran: &mut Vec<Vec<String>>,
) -> Result<(), ReconcileError> {
    match &req.old_stop {
        OldStop::HandedOff {
            token,
            ran: handed_ran,
        } => {
            let _ = token;
            ran.extend(handed_ran.iter().cloned());
            if matches!(
                req.old_mode,
                SupervisionMode::SystemdUser | SupervisionMode::SystemdSystem
            ) {
                let commands = ctx
                    .p
                    .service
                    .set_enabled(&req.old_mode, false, req.with_sudo);
                extend_records(ran, &commands);
            }
        }
        OldStop::AlreadyStopped => {
            if matches!(
                req.old_mode,
                SupervisionMode::SystemdUser | SupervisionMode::SystemdSystem
            ) {
                let commands = ctx
                    .p
                    .service
                    .set_enabled(&req.old_mode, false, req.with_sudo);
                extend_records(ran, &commands);
            }
        }
        OldStop::Reconcile => match req.old_mode {
            SupervisionMode::OnDemand if req.daemon_running => {
                let _ = crate::client::call(
                    ctx,
                    &req.old_endpoint,
                    "daemon.stop",
                    &PyValue::Dict(PyDict::new()),
                    2.0,
                    &PyInt::Small(0),
                );
                ran.push(vec!["serialwrap".into(), "daemon".into(), "stop".into()]);
            }
            SupervisionMode::SystemdUser | SupervisionMode::SystemdSystem => {
                let stopped =
                    ctx.p
                        .service
                        .action(&req.old_mode, ServiceAction::Stop, req.with_sudo);
                if let Some(rc) = stopped.rc {
                    ran.push(service_argv(
                        &req.old_mode,
                        ServiceAction::Stop,
                        req.with_sudo,
                    ));
                    let _ = rc;
                }
                let commands = ctx
                    .p
                    .service
                    .set_enabled(&req.old_mode, false, req.with_sudo);
                extend_records(ran, &commands);
            }
            SupervisionMode::WindowsTask => {
                let report = graceful_stop::graceful_stop(
                    ctx,
                    &req.old_mode,
                    &req.old_endpoint,
                    req.with_sudo,
                    true,
                    "reconcile_wait_old_exit",
                );
                match report {
                    Ok(report) => {
                        ran.extend(report.ran);
                    }
                    Err(StopFailure::Timeout { ran: stop_ran, .. }) => {
                        ran.extend(stop_ran);
                        return Err(ReconcileError::WaitOldExitTimeout {
                            partial: partial_result(req, ran, &[]),
                        });
                    }
                    Err(error) => {
                        return Err(ReconcileError::Config(format!(
                            "停止舊 windows-task 失敗：{error:?}"
                        )));
                    }
                }
            }
            SupervisionMode::WindowsService | SupervisionMode::Other(_) => {}
            SupervisionMode::OnDemand => {}
        },
    }
    Ok(())
}

/// User unit 固定放在已解析的 HOME 下；一般設定仍依各自的 XDG／SERIALWRAP 覆寫規則。
pub(crate) fn systemd_user_unit_path(home: &Path) -> PathBuf {
    home.join(".config/systemd/user/serialwrap.service")
}

fn start_new(
    ctx: &mut CliCtx<'_>,
    req: &ReconcileRequest,
    same_mode: bool,
    ran: &mut Vec<Vec<String>>,
) -> Result<(), ReconcileError> {
    match req.target_mode {
        SupervisionMode::OnDemand => {}
        SupervisionMode::SystemdUser => {
            let unit = systemd_user_unit_path(&req.home);
            write_asset(
                ctx,
                &unit,
                render_user_unit("%h/.local/bin/serialwrapd").as_bytes(),
            )
            .map_err(|error| ReconcileError::Config(format!("寫入 user unit 失敗：{error:?}")))?;
            let def = SupervisorDefinition {
                mode: SupervisionMode::SystemdUser,
                name: "serialwrap".to_string(),
                exec: vec!["%h/.local/bin/serialwrapd".to_string()],
                working_dir: None,
                run_user: None,
                env: Vec::new(),
                definition_path: Some(unit),
                register_held: same_mode || req.hold_target,
            };
            let install = ctx.p.service.install(&def, false);
            extend_records(ran, &install);
            if same_mode {
                let enabled = ctx.p.service.set_enabled(&req.target_mode, true, false);
                extend_records(ran, &enabled);
            } else if let Some(user) = ctx
                .p
                .env
                .var("USER")
                .filter(|value| !value.is_empty())
                .or_else(|| ctx.p.env.var("LOGNAME").filter(|value| !value.is_empty()))
            {
                let argv = vec!["loginctl".into(), "enable-linger".into(), user];
                let record = run_command(ctx, &argv);
                ran.push(record.argv.clone());
                let _ = record.rc;
            }
        }
        SupervisionMode::SystemdSystem => {
            let commands = system_install_plan(ctx, &req.home, !same_mode && !req.hold_target)
                .map_err(|error| {
                    ReconcileError::Config(format!("system unit staging 失敗：{error:?}"))
                })?;
            let file_commands = &commands[..4];
            let file_records = run_system_file_commands(ctx, file_commands);
            extend_records(ran, &file_records);
            if let Some(migration) = file_records.iter().find(|record| {
                record.rc != 0
                    && record
                        .argv
                        .iter()
                        .any(|arg| arg == &format!("{}=1", INTERNAL_SYSTEM_PROFILE_MIGRATION_ENV))
            }) {
                return Err(ReconcileError::Config(format!(
                    "system profile 遷移失敗（rc={}），已中止後續複製與服務操作",
                    migration.rc
                )));
            }
            let root = install_layout::resolve_install_root(ctx);
            let unit = req.home.join(".local/share/serialwrap/serialwrap.service");
            let def = SupervisorDefinition {
                mode: SupervisionMode::SystemdSystem,
                name: "serialwrap".into(),
                exec: vec![format!("{} --socket /run/serialwrap/serialwrapd.sock --profile-dir /etc/serialwrap/profiles", path_join(ctx, &root.bin, "serialwrapd").display())],
                working_dir: None,
                run_user: Some(ctx.p.env.user_identity()),
                env: vec![("SERIALWRAP_STATE_DIR".into(), "/var/lib/serialwrap".into())],
                definition_path: Some(unit),
                register_held: same_mode || req.hold_target,
            };
            let install = ctx.p.service.install(&def, true);
            extend_records(ran, &install);
            if same_mode {
                let enabled = ctx.p.service.set_enabled(&req.target_mode, true, true);
                extend_records(ran, &enabled);
            }
        }
        SupervisionMode::WindowsTask => {
            let def = windows_task_definition(ctx, req.socket_path.as_deref().unwrap_or(""));
            let install = ctx.p.service.install(&def, false);
            extend_records(ran, &install);
            check_windows_task_install(&install)?;
            if !same_mode && !req.hold_target {
                let result = ctx
                    .p
                    .service
                    .action(&req.target_mode, ServiceAction::Start, false);
                if let Some(rc) = result.rc {
                    ran.push(service_argv(&req.target_mode, ServiceAction::Start, false));
                    if rc != 0 {
                        return Err(ReconcileError::Config(format!(
                            "啟動 windows-task 失敗（rc={rc}）"
                        )));
                    }
                }
            }
        }
        SupervisionMode::WindowsService | SupervisionMode::Other(_) => {}
    }
    Ok(())
}

fn state_path(ctx: &CliCtx<'_>, home: &Path, mode: &SupervisionMode) -> PathBuf {
    if mode == &SupervisionMode::SystemdSystem {
        let run_user = system_run_user(ctx);
        ctx.p
            .env
            .user_home(&run_user)
            .map(PathBuf::from)
            .unwrap_or_else(|| home.to_path_buf())
            .join(".local/state/serialwrap/state.json")
    } else {
        PathBuf::from(&ctx.paths.state_dir).join("state.json")
    }
}

fn migrate_state(ctx: &CliCtx<'_>, req: &ReconcileRequest) {
    if req.old_mode == req.target_mode
        || matches!(
            req.old_mode,
            SupervisionMode::WindowsTask | SupervisionMode::WindowsService
        )
        || matches!(
            req.target_mode,
            SupervisionMode::WindowsTask | SupervisionMode::WindowsService
        )
    {
        return;
    }
    let source = state_path(ctx, &req.home, &req.old_mode);
    let dest = state_path(ctx, &req.home, &req.target_mode);
    if source != dest {
        let _ = crate::state_migrate::migrate_legacy_state(ctx.p.fs.as_ref(), &source, &dest);
    }
}

fn partial_result(req: &ReconcileRequest, ran: &[Vec<String>], pending: &[Vec<String>]) -> PyDict {
    let mut partial = PyDict::new();
    partial.insert("ok", PyValue::Bool(false));
    partial.insert(
        "error_code",
        PyValue::Str(ErrorCode::Timeout.as_str().into()),
    );
    partial.insert("phase", PyValue::Str("reconcile_wait_old_exit".into()));
    partial.insert("mode", mode_value(&req.old_mode));
    partial.insert("requested_mode", mode_value(&req.target_mode));
    partial.insert("transitioned", PyValue::Bool(false));
    partial.insert("applied", PyValue::Bool(false));
    add_result_argvs(
        &mut partial,
        "ran",
        &ran.iter()
            .map(|argv| CmdRecord {
                argv: argv.clone(),
                rc: 0,
            })
            .collect::<Vec<_>>(),
    );
    partial.insert("pending_sudo", pydict_argvs(pending));
    partial
}

pub fn reconcile(ctx: &mut CliCtx<'_>, req: &ReconcileRequest) -> Result<PyDict, ReconcileError> {
    if req.any_flashing && !req.force {
        return Err(ReconcileError::FlashingBusy(
            "flash 進行中，拒絕 setup（可用 --force 覆寫）".to_string(),
        ));
    }
    if let Some(result) = pending_privileged(ctx, req)? {
        return Ok(result);
    }

    let same_mode = req.old_mode == req.target_mode;
    let mut ran = Vec::new();
    if matches!(&req.old_stop, OldStop::HandedOff { .. })
        || (!same_mode && reconcile_stops_old(ctx, req))
    {
        stop_old(ctx, req, &mut ran)?;
    }

    let should_wait = !same_mode
        && matches!(
            req.old_mode,
            SupervisionMode::OnDemand
                | SupervisionMode::SystemdUser
                | SupervisionMode::SystemdSystem
                | SupervisionMode::WindowsTask
        );
    if should_wait {
        let mut identity = req.daemon_id.clone();
        if !identity.known {
            identity = crate::commands::daemon_cmd::capture_reconcile_daemon_identity(
                ctx,
                &req.old_endpoint,
            )
            .map_err(|_| ReconcileError::WaitOldExitTimeout {
                partial: partial_result(req, &ran, &[]),
            })?;
        }
        if !crate::commands::daemon_cmd::wait_daemon_gone(
            ctx,
            &req.old_endpoint,
            &identity,
            Duration::from_secs(10),
        ) {
            return Err(ReconcileError::WaitOldExitTimeout {
                partial: partial_result(req, &ran, &[]),
            });
        }
    }

    if !same_mode {
        migrate_state(ctx, req);
    }
    start_new(ctx, req, same_mode, &mut ran)?;

    let daemon_restart = if req.restart_daemon {
        if same_mode
            && matches!(
                req.target_mode,
                SupervisionMode::SystemdUser | SupervisionMode::SystemdSystem
            )
        {
            let restarted =
                ctx.p
                    .service
                    .action(&req.target_mode, ServiceAction::Restart, req.with_sudo);
            ran.push(service_argv(
                &req.target_mode,
                ServiceAction::Restart,
                req.with_sudo,
            ));
            Some(PyValue::Str(if restarted.rc == Some(0) {
                "ran".into()
            } else {
                "failed".into()
            }))
        } else {
            Some(PyValue::Null)
        }
    } else {
        None
    };

    if req.preserve_config_format {
        let mode = (req.old_mode != req.target_mode).then_some(req.target_mode.as_str());
        endpoint_resolve::save_runtime_config_preserving(
            ctx,
            mode,
            req.socket_path.as_deref(),
        )
        .map_err(|error| ReconcileError::Config(error.to_string()))?;
    } else {
        let mut config = endpoint_resolve::load_runtime_config(ctx)
            .map_err(|error| ReconcileError::Config(error.to_string()))?;
        config.set_mode(req.target_mode.as_str(), req.socket_path.as_deref());
        endpoint_resolve::save_runtime_config(ctx, &config)
            .map_err(|error| ReconcileError::Config(error.to_string()))?;
    }

    let mut result = result_base(req, &req.target_mode, &ran, &[]);
    result.insert("transitioned", PyValue::Bool(!same_mode));
    if let Some(outcome) = daemon_restart {
        result.insert("daemon_restart", outcome);
    }
    Ok(result)
}

fn rpc_response(ctx: &CliCtx<'_>, endpoint: &str, method: &str, timeout: f64) -> Option<PyDict> {
    crate::client::call(
        ctx,
        endpoint,
        method,
        &PyValue::Dict(PyDict::new()),
        timeout,
        &PyInt::Small(0),
    )
    .ok()
    .map(|outcome| outcome.resp)
}

fn daemon_code_value(assessment: &DaemonCodeAssessment, action: DaemonRestartAction) -> PyDict {
    let mut value = PyDict::new();
    value.insert("stale", PyValue::Bool(assessment.stale));
    value.insert(
        "reason",
        assessment
            .reason
            .as_ref()
            .map(|reason| PyValue::Str(reason.clone()))
            .unwrap_or(PyValue::Null),
    );
    value.insert(
        "daemon",
        assessment
            .daemon
            .as_ref()
            .map(|fingerprint| PyValue::Str(fingerprint.clone()))
            .unwrap_or(PyValue::Null),
    );
    value.insert(
        "installed",
        assessment
            .installed
            .as_ref()
            .map(|fingerprint| PyValue::Str(fingerprint.clone()))
            .unwrap_or(PyValue::Null),
    );
    if let Some(action) = action.as_str() {
        value.insert("action", PyValue::Str(action.to_string()));
    }
    value
}

/// 驗證 restart 後 daemon 首次可連線時回報的程式碼指紋。
///
/// 每一輪都重新解析本機 endpoint，對齊 Python `_verify_daemon_code_after_restart`
/// 內的 `_resolve_local_endpoint_info`（忽略 `--bench`，`--endpoint`／`--socket` 仍優先）。
/// reconcile 可能已把 `config.yaml` 的 socket 寫成 canonical；不得沿用 reconcile 前凍結的 endpoint。
pub fn verify_daemon_code_after_restart(
    ctx: &mut CliCtx<'_>,
    ns: &Namespace,
    installed_fingerprint: Option<&str>,
) -> &'static str {
    const TIMEOUT_NS: u64 = 10_000_000_000;
    let mut backoff = crate::startup_poll::Backoff::new();

    let deadline = ctx.p.clock.mono_ns().saturating_add(TIMEOUT_NS);
    loop {
        let endpoint = match endpoint_resolve::resolve_endpoint_info(
            ctx,
            &EndpointArgs {
                endpoint: ns.str("endpoint"),
                socket: ns.str("socket"),
                bench: None,
            },
        ) {
            Ok(resolved) => Some(resolved.endpoint),
            Err(_) => None,
        };
        if let Some(endpoint) = endpoint.as_deref() {
            if let Some(response) = rpc_response(ctx, endpoint, "health.ping", 0.5) {
                if response.get_truthy("ok") {
                    let daemon_fingerprint =
                        response
                            .get("code_fingerprint")
                            .and_then(|value| match value {
                                PyValue::Str(fingerprint) => Some(fingerprint.as_str()),
                                _ => None,
                            });
                    return if daemon_fingerprint == installed_fingerprint {
                        "match"
                    } else {
                        "mismatch"
                    };
                }
            }
        }
        if ctx.p.clock.mono_ns() >= deadline {
            return "unreachable";
        }
        backoff.sleep(ctx.p.clock.as_ref(), Duration::from_nanos(deadline.saturating_sub(ctx.p.clock.mono_ns())));
    }
}

fn emit_error(ctx: &mut CliCtx<'_>, response: &PyDict, context: &str, exit: i32) -> i32 {
    let _ = output::print_json(&mut ctx.io, response);
    let _ = output::mirror_err(&mut ctx.io, response, Some(context));
    exit
}

/// 安裝類請求（rollback／bundle 首次安裝或更新）一律在入口取得安裝鎖；走到這裡代表入口判定與分支不一致，fail closed。
fn missing_install_lock(ctx: &mut CliCtx<'_>) -> i32 {
    let mut response = output::error_resp(
        ErrorCode::InternalError,
        Some("安裝類 setup 未持有安裝鎖（入口判定與分支不一致）"),
    );
    response.insert("phase", PyValue::Str("install_lock".into()));
    emit_error(ctx, &response, "setup", 2)
}

pub fn run_setup(ns: &Namespace, ctx: &mut CliCtx<'_>) -> i32 {
    if flag(ns, "rollback") && (flag(ns, "with_com0com") || flag(ns, "remove_com0com")) {
        let response = output::error_resp(
            ErrorCode::InvalidArgs,
            Some("--rollback 不得與 --with-com0com 或 --remove-com0com 同時使用"),
        );
        return emit_error(ctx, &response, "setup", 2);
    }
    if flag(ns, "remove_com0com") {
        let result = if let Some(bundle) = current_installed_bundle(ctx) {
            run_optional_step(ctx, &bundle, OptionalStep::RemoveCom0com)
        } else {
            optional_failure(
                &OptionalStep::RemoveCom0com,
                "component_absent",
                None,
                false,
            )
        };
        let mut response = PyDict::new();
        let failed = matches!(
            result.get("reason"),
            Some(PyValue::Str(reason)) if reason == "elevation_declined" || reason == "helper_failed"
        );
        response.insert("ok", PyValue::Bool(!failed));
        if failed {
            response.insert(
                "error_code",
                PyValue::Str(ErrorCode::InternalError.as_str().to_string()),
            );
        }
        response.insert("optional_components", optional_components(result));
        let _ = output::print_json(&mut ctx.io, &response);
        return if failed { 2 } else { 0 };
    }

    let install_root = install_layout::resolve_install_root(ctx);
    // 安裝鎖只由 update／rollback／首次安裝（§12.1）整筆持有；一般 setup（Task 10 reconcile，與 Python 雙邊對齊）
    // 不得在安裝根新增 `.install.lock`。安裝根已有鎖檔或殘留 journal 時（曾安裝或更新中斷），一般 setup 仍先取鎖，
    // 與進行中的 updater 互斥並在鎖內處理殘留 journal。
    let install_request = flag(ns, "rollback")
        || (matches!(
            install_layout::classify_exe(ctx, &install_root),
            install_layout::ExeLocation::External(_)
        ) && !matches!(
            install_layout::locate_manifest(ctx),
            Err(install_layout::LayoutError::ManifestNotFound(_))
        ));
    let needs_install_lock = install_request
        || ctx.p.fs.exists(&install_root.root.join(".install.lock"))
        || ctx
            .p
            .fs
            .exists(&install_root.root.join("install-journal.json"))
        || crate::rollback::autostart_hold_involves_windows_task(ctx)
        || crate::rollback::orphan_autostart_hold_mode(ctx).is_some();
    let mut install_lock = if needs_install_lock {
        match install_layout::install_lock(ctx, &install_root) {
            Ok(lock) => Some(lock),
            Err(response) => return emit_error(ctx, &response, "setup", 2),
        }
    } else {
        None
    };
    if let Err(code) = crate::commands::supervision_cmd::load_config_or_report(
        ctx,
        crate::commands::supervision_cmd::ConfigErrorReport::JsonInternalError("setup".to_string()),
    ) {
        return code;
    }
    let recovered_journal = crate::rollback::recover_journal_with_sudo(ctx, &install_root, flag(ns, "with_sudo"));
    if let Some(recovery) = recovered_journal.as_ref().filter(|recovery| !recovery.ok) {
        let mut response = PyDict::new();
        response.insert("ok", PyValue::Bool(false));
        if let Some(code) = recovery.error_code {
            response.insert("error_code", PyValue::Str(code.into()));
        }
        response.insert("phase", PyValue::Str("install_recover".into()));
        if let Some(reason) = &recovery.reason {
            response.insert("reason", PyValue::Str(reason.clone()));
        }
        if let Some(message) = &recovery.message {
            response.insert("message", PyValue::Str(message.clone()));
        }
        response.insert(
            "recovered_journal",
            crate::rollback::recovery_value(recovery),
        );
        let (journal_path, hint) = crate::rollback::recovery_failure_hint(ctx, &install_root, recovery, flag(ns, "with_sudo"));
        response.insert("journal_path", PyValue::Str(journal_path));
        response.insert("hint", PyValue::Str(hint.clone()));
        let rc = emit_error(ctx, &response, "setup", 2);
        let _ = ctx.io.err_str(&format!("{hint}\n"));
        return rc;
    }
    let mut recovered_autostart_hold = match crate::rollback::recover_autostart_hold(ctx) {
        Ok(value) => value,
        Err(mut response) => {
            response.insert("phase", PyValue::Str("supervision_set_recover".into()));
            return emit_error(ctx, &response, "setup", 2);
        }
    };
    // issue 506：journal 與 autostart-hold.json 都沒有紀錄，暫停設定卻還在（journal 被移走後的殘留）。
    // 只在持有安裝鎖、而且上面兩個復原都沒有可處理的紀錄時才處理，取得鎖之後重新確認一次。
    if install_lock.is_some() && recovered_journal.is_none() && recovered_autostart_hold.is_none() {
        if let Some(mode) = crate::rollback::orphan_autostart_hold_mode(ctx) {
            if mode == sw_pal::service_ctl::SupervisionMode::SystemdSystem && !flag(ns, "with_sudo") {
                let _ = ctx.io.err_str(
                    "serialwrap setup: 偵測到殘留的 systemd-system 暫停設定（上次升級或切換中斷後留下，服務不會被拉起）；\
                     移除需要 root，請加上 --with-sudo 重跑 serialwrap setup\n",
                );
            } else {
                match crate::rollback::release_orphan_autostart_hold(ctx, &mode, flag(ns, "with_sudo")) {
                    Ok(recovered) => {
                        let _ = ctx.io.err_str(&format!(
                            "serialwrap setup: 偵測到上次升級或切換中斷後殘留的暫停設定（{}），已移除並恢復開機啟動；\
                             服務沒有自動啟動，請執行 serialwrap service start\n",
                            mode.as_str()
                        ));
                        recovered_autostart_hold = Some(recovered);
                    }
                    Err(mut response) => {
                        response.insert("phase", PyValue::Str("supervision_set_recover".into()));
                        return emit_error(ctx, &response, "setup", 2);
                    }
                }
            }
        }
    }
    if flag(ns, "rollback") {
        let Some(lock) = install_lock.take() else {
            return missing_install_lock(ctx);
        };
        let mut report = crate::rollback::run_rollback_locked(
            ctx,
            flag(ns, "with_sudo"),
            flag(ns, "force"),
            lock,
        );
        add_left_installed_report(ctx, &mut report);
        return crate::rollback::emit_update_report(
            ctx,
            &report,
            recovered_journal.as_ref(),
            recovered_autostart_hold.as_ref(),
        );
    }
    if matches!(
        install_layout::classify_exe(ctx, &install_root),
        install_layout::ExeLocation::External(_)
    ) {
        match install_layout::locate_manifest(ctx) {
            Ok((manifest, _)) => {
                let Some(bundle_dir) = manifest.parent() else {
                    let response = output::error_resp(
                        ErrorCode::InvalidArgs,
                        Some("release manifest 沒有父目錄"),
                    );
                    return emit_error(ctx, &response, "setup", 2);
                };
                let current = match install_layout::read_current(&install_root) {
                    Ok(current) => current,
                    Err(error) => {
                        let mut response =
                            output::error_resp(ErrorCode::InvalidArgs, Some(&error.to_string()));
                        response.insert("phase", PyValue::Str("update_verify".into()));
                        response.insert("reason", PyValue::Str("current_read_failed".into()));
                        return emit_error(ctx, &response, "setup", 2);
                    }
                };
                let Some(lock) = install_lock.take() else {
                    return missing_install_lock(ctx);
                };
                let explicit_endpoint = ns.str("endpoint").or_else(|| ns.str("socket"));
                let mut report = if current.is_some() {
                    let target = match resolve_target_mode(ns, ctx) {
                        Ok(target) => target,
                        Err(response) => return emit_error(ctx, &response, "setup", 2),
                    };
                    crate::rollback::run_update_locked(
                        ctx,
                        bundle_dir,
                        &target,
                        flag(ns, "with_sudo"),
                        flag(ns, "force"),
                        explicit_endpoint,
                        lock,
                    )
                } else {
                    crate::rollback::run_install_locked(ctx, bundle_dir, ns, lock)
                };
                if report.ok && flag(ns, "with_com0com") {
                    add_optional_install_result(ctx, &mut report);
                } else if report.ok {
                    add_installed_com0com_status(ctx, &mut report);
                }
                return crate::rollback::emit_update_report(
                    ctx,
                    &report,
                    recovered_journal.as_ref(),
                    recovered_autostart_hold.as_ref(),
                );
            }
            Err(install_layout::LayoutError::ManifestNotFound(_)) => {}
            Err(error) => {
                let response = output::error_resp(ErrorCode::InvalidArgs, Some(&error.to_string()));
                return emit_error(ctx, &response, "setup", 2);
            }
        }
    }
    let target = match resolve_target_mode(ns, ctx) {
        Ok(mode) => mode,
        Err(response) => return emit_error(ctx, &response, "setup", 2),
    };
    let with_sudo = flag(ns, "with_sudo");
    let force = flag(ns, "force");
    let home = home_dir(ctx);
    let dirs = user_dirs(&ctx.env, &home);
    let legacy = detect_legacy_install(ctx, &home).map_or(PyValue::Null, PyValue::Dict);
    let old_config = match crate::commands::supervision_cmd::load_config_or_report(
        ctx,
        crate::commands::supervision_cmd::ConfigErrorReport::JsonInternalError("setup".to_string()),
    ) {
        Ok(config) => config,
        Err(code) => return code,
    };
    let old_mode = mode_for_config(Some(&old_config));

    let endpoint_result = match endpoint_resolve::resolve_local_management_endpoint(
        ctx,
        ns.str("endpoint"),
        ns.str("socket"),
        None,
    ) {
        Ok(endpoint) => endpoint,
        Err(error) => return endpoint_resolve::print_endpoint_resolution_error(ctx, &error, "setup"),
    };
    let old_endpoint = endpoint_result.endpoint;
    let ping_probe = crate::client::call_with_failure(
        ctx,
        &old_endpoint,
        "health.ping",
        &PyValue::Dict(PyDict::new()),
        0.5,
        &PyInt::Small(0),
    )
    .ok();
    let ping = ping_probe.as_ref().map(|(outcome, _)| &outcome.resp);
    let ping_timed_out = ping_probe
        .as_ref()
        .and_then(|(_, failure)| failure.as_ref())
        .is_some_and(|failure| failure.pal_kind == Some(sw_pal::PalErrorKind::TimedOut));
    let ping_ok = ping.is_some_and(|response| response.get_truthy("ok"));
    let (daemon_running, daemon_detection) = if endpoint_resolve::rpc_backend_is_win(ctx)
        && ping_timed_out
    {
        let lock_probe = endpoint_resolve::probe_instance_lock_held(ctx, &old_endpoint);
        let presence = setup_daemon_presence_after_ping(false, || {
            lock_probe.as_ref().map(|held| *held).map_err(|_| ())
        });
        match presence {
            SetupDaemonPresence::RunningByInstanceLock => {
                (true, Some("health.ping timed out; singleton lock is held"))
            }
            SetupDaemonPresence::StoppedByInstanceLock => {
                let basis = if ctx.p.caps.native_backend == sw_pal::BackendKind::Win {
                    "health.ping timed out; singleton lock was acquired and released"
                } else {
                    "health.ping timed out; native Windows lock probing is unavailable on this host"
                };
                (false, Some(basis))
            }
            SetupDaemonPresence::Unknown => {
                let reason = lock_probe
                    .err()
                    .unwrap_or_else(|| "singleton lock probe returned unknown state".to_string());
                let response = output::error_resp(
                    ErrorCode::Timeout,
                    Some(&format!(
                        "health.ping 逾時，且無法確認 daemon singleton lock：{reason}；拒絕啟動第二個 daemon"
                    )),
                );
                return emit_error(ctx, &response, "setup", 2);
            }
            SetupDaemonPresence::RunningByHealthPing => unreachable!("已走 ping timeout 分支"),
        }
    } else {
        (ping_ok, None)
    };
    if let Some(daemon_detection) = daemon_detection {
        let _ = ctx.io.err_str(&format!(
            "serialwrap: setup daemon detection: {daemon_detection}\n"
        ));
    }
    let daemon_fingerprint = ping
        .as_ref()
        .and_then(|response| response.get("code_fingerprint"))
        .and_then(|value| match value {
            PyValue::Str(fingerprint) if !fingerprint.is_empty() => Some(fingerprint.clone()),
            _ => None,
        });
    let any_flashing = rpc_response(ctx, &old_endpoint, "mcu.status", 0.5)
        .is_some_and(|response| response.get_truthy("flashing"));
    if any_flashing && !force {
        let response = output::error_resp(
            ErrorCode::FlashingBusy,
            Some("flash 進行中，拒絕 setup（可用 --force 覆寫）"),
        );
        return emit_error(ctx, &response, "setup", 2);
    }

    let daemon_id = if daemon_running {
        crate::commands::daemon_cmd::capture_setup_daemon_identity(ctx, &old_endpoint)
    } else {
        DaemonIdentity::default()
    };

    if let Err(error) = materialize_assets(ctx, &dirs, force) {
        let message = format!("資產物化失敗：{error:?}");
        return output::print_internal_error(&mut ctx.io, "setup", &message);
    }

    let wsl = ensure_wsl_systemd(ctx, &home, &target, with_sudo);
    if wsl.needs_restart {
        let mut response = PyDict::new();
        response.insert("ok", PyValue::Bool(true));
        response.insert("legacy", legacy);
        response.insert("wsl_systemd_enabled", PyValue::Bool(true));
        response.insert("needs_restart", PyValue::Bool(true));
        response.insert("requested_mode", mode_value(&target));
        if let Some(recovered) = recovered_autostart_hold.clone() {
            response.insert("recovered_autostart_hold", PyValue::Dict(recovered));
        }
        if let Some(recovered) = recovered_journal.as_ref() {
            response.insert(
                "recovered_journal",
                crate::rollback::recovery_value(recovered),
            );
        }
        if let Some(hint) = wsl.hint {
            response.insert("hint", PyValue::Str(hint));
        }
        let _ = output::print_json(&mut ctx.io, &response);
        return 0;
    }

    let preserved_loopback_socket = if old_mode == SupervisionMode::OnDemand
        && target == SupervisionMode::OnDemand
        && !endpoint_resolve::rpc_backend_is_win(ctx)
        && ns.str("socket").is_none()
        && ns.str("endpoint").is_none()
    {
        old_config.socket_path().and_then(|value| match value {
            YValue::Str(socket)
                if matches!(parse_endpoint(socket), Ok(Endpoint::Tcp { .. }))
                    && endpoint_resolve::is_local_management_endpoint(socket) =>
            {
                Some(socket.clone())
            }
            _ => None,
        })
    } else {
        None
    };
    let (mut socket_path, target_source) = if target == SupervisionMode::SystemdSystem {
        (
            endpoint_resolve::SYSTEMD_SYSTEM_SOCKET.to_string(),
            "default",
        )
    } else if matches!(
        target,
        SupervisionMode::WindowsTask | SupervisionMode::WindowsService
    ) || endpoint_resolve::rpc_backend_is_win(ctx)
    {
        let target_endpoint = match endpoint_resolve::resolve_local_management_endpoint(
            ctx,
            ns.str("endpoint"),
            ns.str("socket"),
            None,
        ) {
            Ok(endpoint) => endpoint,
            Err(error) => {
                return endpoint_resolve::print_endpoint_resolution_error(ctx, &error, "setup");
            }
        };
        (target_endpoint.endpoint, target_endpoint.source)
    } else {
        (
            preserved_loopback_socket.unwrap_or_else(|| ctx.paths.socket_path.clone()),
            "default",
        )
    };
    let mut auto_selected_port = false;
    if endpoint_resolve::rpc_backend_is_win(ctx) && !daemon_running {
        let builtin_default = target_source == "default"
            && socket_path == "tcp://127.0.0.1:48700";
        match resolve_and_bind_windows_setup_endpoint(
            ctx,
            &socket_path,
            builtin_default,
        ) {
            Ok(selection) => {
                if selection.auto_selected {
                    socket_path = selection.endpoint;
                    auto_selected_port = true;
                    let _ = ctx.io.err_str(&format!(
                        "serialwrap: setup could not bind built-in TCP port 48700 (reserved or unavailable); selected port {} and will save socket_path\n",
                        socket_path.rsplit(':').next().unwrap_or_default()
                    ));
                }
            }
            Err(WindowsSetupEndpointError::InvalidLoopbackEndpoint) => {
                let response = output::error_resp(
                    ErrorCode::InvalidArgs,
                    Some("Windows setup 需要本機 loopback TCP socket_path"),
                );
                return emit_error(ctx, &response, "setup", 2);
            }
            Err(WindowsSetupEndpointError::ExplicitPortUnavailable) => {
                let response = output::error_resp(
                    ErrorCode::InvalidArgs,
                    Some("指定的 TCP 埠無法 bind；請用 `netsh int ipv4 show excludedportrange protocol=tcp` 檢查保留區間，或修改 config.yaml 的 socket_path／SERIALWRAP_TCP_PORT"),
                );
                return emit_error(ctx, &response, "setup", 2);
            }
            Err(WindowsSetupEndpointError::NoAvailableDefaultPort) => {
                let response = output::error_resp(
                    ErrorCode::InvalidArgs,
                    Some("TCP 埠 48700–49151 都無法 bind；請用 `netsh int ipv4 show excludedportrange protocol=tcp` 檢查保留區間，或修改 config.yaml 的 socket_path"),
                );
                return emit_error(ctx, &response, "setup", 2);
            }
        }
    }

    let installed_fingerprint = install_layout::code_fingerprint(ctx).ok().flatten();
    let assessment = daemon_code_assessment(
        daemon_running,
        daemon_fingerprint.as_deref(),
        installed_fingerprint.as_deref(),
    );
    let restart_action = select_daemon_restart_action(
        ctx,
        &old_mode,
        &target,
        &assessment,
        flag(ns, "no_restart"),
        any_flashing,
        force,
    );

    let req = ReconcileRequest {
        old_mode,
        target_mode: target,
        home,
        daemon_running,
        daemon_id,
        old_endpoint: old_endpoint.clone(),
        any_flashing,
        with_sudo,
        force,
        hold_target: false,
        socket_path: Some(socket_path),
        config_path: endpoint_resolve::config_write_path(ctx),
        old_stop: OldStop::Reconcile,
        restart_daemon: restart_action == DaemonRestartAction::Restart,
        preserve_config_format: auto_selected_port,
    };
    let mut setup = match reconcile(ctx, &req) {
        Ok(result) => result,
        Err(ReconcileError::FlashingBusy(message)) => {
            let response = output::error_resp(ErrorCode::FlashingBusy, Some(&message));
            return emit_error(ctx, &response, "setup", 2);
        }
        Err(ReconcileError::WaitOldExitTimeout { mut partial }) => {
            let mut pending = pydict_argvs(&wsl.pending)
                .as_array()
                .cloned()
                .unwrap_or_default();
            if let Some(PyValue::List(current)) = partial.get("pending_sudo") {
                pending.extend(current.clone());
            }
            if !pending.is_empty() {
                partial.insert("pending_sudo", PyValue::List(pending));
            }
            return emit_error(ctx, &partial, "setup", 1);
        }
        Err(ReconcileError::Config(message)) => {
            return output::print_internal_error(&mut ctx.io, "setup", &message);
        }
    };

    if wsl.rc.is_some() {
        let mut ran = match setup.get("ran") {
            Some(PyValue::List(items)) => items.clone(),
            _ => Vec::new(),
        };
        let stage = req.home.join(".local/share/serialwrap/wsl.conf");
        ran.insert(
            0,
            PyValue::List(
                ["sudo", "install", "-m", "0644"]
                    .into_iter()
                    .map(|value| PyValue::Str(value.into()))
                    .chain([
                        PyValue::Str(stage.display().to_string()),
                        PyValue::Str("/etc/wsl.conf".into()),
                    ])
                    .collect(),
            ),
        );
        setup.insert("ran", PyValue::List(ran));
    }
    let mut pending = pydict_argvs(&wsl.pending)
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(PyValue::List(current)) = setup.get("pending_sudo") {
        pending.extend(current.clone());
    }
    if !pending.is_empty() {
        setup.insert("pending_sudo", PyValue::List(pending.clone()));
    }

    let mut daemon_code = daemon_code_value(&assessment, restart_action);
    if assessment.checked {
        match restart_action {
            DaemonRestartAction::Restart => match setup.get("daemon_restart") {
                Some(PyValue::Str(outcome)) if outcome == "ran" => {
                    daemon_code.insert("action", PyValue::Str("restarted".into()));
                    let after =
                        verify_daemon_code_after_restart(ctx, ns, installed_fingerprint.as_deref());
                    daemon_code.insert("after", PyValue::Str(after.into()));
                    if after != "match" {
                        let hint = format!(
                            "serialwrap: setup 已重啟 daemon，但它仍未回報與安裝版相同的程式碼指紋（after={after}）；用 `serialwrap daemon status` 看 code_path，確認 systemd unit 的 ExecStart 指向這份安裝"
                        );
                        daemon_code.insert("hint", PyValue::Str(hint.clone()));
                        let _ = ctx.io.err_str(&format!("{hint}\n"));
                    }
                }
                Some(PyValue::Str(outcome)) if outcome == "pending_sudo" => {
                    daemon_code.insert("action", PyValue::Str("pending_sudo".into()));
                    daemon_code.insert(
                        "hint",
                        PyValue::Str("system scope 需 root：請執行 pending_sudo 內的 restart 指令，或加 --with-sudo 重跑 setup".into()),
                    );
                }
                Some(PyValue::Str(outcome)) if outcome == "failed" => {
                    daemon_code.insert("action", PyValue::Str("restart_failed".into()));
                    daemon_code.insert(
                        "hint",
                        PyValue::Str("systemctl restart 失敗；請手動執行 `serialwrap service restart` 並查 journalctl".into()),
                    );
                }
                _ => {}
            },
            DaemonRestartAction::SkippedNoRestartFlag => {
                daemon_code.insert(
                    "hint",
                    PyValue::Str(
                        "已依 --no-restart 略過；準備好後執行 `serialwrap service restart`".into(),
                    ),
                );
            }
            DaemonRestartAction::ManualRestart => {
                daemon_code.insert(
                    "hint",
                    PyValue::Str("on-demand 模式不自動重啟；請執行 `serialwrap daemon stop` 後 `serialwrap daemon start`".into()),
                );
            }
            DaemonRestartAction::SkippedFlashing => {
                daemon_code.insert(
                    "hint",
                    PyValue::Str(
                        "flash 進行中不重啟 daemon；完成後執行 `serialwrap service restart`".into(),
                    ),
                );
            }
            DaemonRestartAction::ServiceInactive => {
                daemon_code.insert(
                    "hint",
                    PyValue::Str("在跑的 daemon 不是 systemd 服務啟動的（可能是手動 start 的）；先停掉它，再 `serialwrap service restart`".into()),
                );
            }
            _ => {}
        }
    }

    let mut response = PyDict::new();
    response.insert("ok", PyValue::Bool(true));
    response.insert("legacy", legacy);
    response.insert("setup", PyValue::Dict(setup));
    if assessment.checked {
        response.insert("daemon_code", PyValue::Dict(daemon_code));
    }
    if let Some(recovered) = recovered_autostart_hold {
        response.insert("recovered_autostart_hold", PyValue::Dict(recovered));
    }
    if let Some(recovered) = recovered_journal.as_ref() {
        response.insert(
            "recovered_journal",
            crate::rollback::recovery_value(recovered),
        );
    }
    response.insert(
        "doctor_hint",
        PyValue::Str("serialwrap doctor 可驗證環境".into()),
    );
    response.insert(
        "console_hint",
        PyValue::Str("human console 請用 serialwrap-minicom COMx（勿直接 minicom -D /dev/ttyUSBx，避免與 daemon two-reader 衝突）".into()),
    );
    let mut path_failed = false;
    match crate::user_path::ensure_user_path(ctx, &install_root) {
        Ok(Some(update)) => {
            let _ = ctx.io.err_str(&format_user_path_update(&update));
        }
        Ok(None) => {}
        Err(error) => {
            mark_setup_user_path_failure(ctx, &mut response, &error, &install_root);
            path_failed = true;
        }
    }
    let optional_bundle = current_installed_bundle(ctx);
    // 選用 helper 只讀不可變的已安裝版本；不要讓安裝鎖跨越 UAC 等待。
    drop(install_lock);
    if flag(ns, "with_com0com") {
        let result = if let Some(bundle) = optional_bundle.as_deref() {
            match default_com0com_pair(ctx, &bundle) {
                Some(pair) => {
                    run_optional_step(ctx, bundle, OptionalStep::InstallCom0com { pair })
                }
                None => com0com_component_absent(true),
            }
        } else {
            com0com_component_absent(true)
        };
        response.insert("optional_components", optional_components(result));
    } else if let Some(result) = installed_com0com_status(ctx) {
        response.insert("optional_components", optional_components(result));
    }
    if !pending.is_empty() {
        response.insert("pending_sudo", PyValue::List(pending));
    }
    let _ = output::print_json(&mut ctx.io, &response);
    if path_failed { 2 } else { 0 }
}

pub(crate) fn format_user_path_update(update: &crate::user_path::UserPathUpdate) -> String {
    let summary = if update.changed {
        "已更新目前使用者 PATH"
    } else {
        "目前使用者 PATH 順序已符合設定，已重新廣播環境變更"
    };
    let mut message = format!(
        "serialwrap: {summary}；請關閉並重新開啟終端以載入新路徑。\nserialwrap: 首次調整前的 User PATH 與登錄型別紀錄：{}\n",
        update.record_path.display(),
    );
    if !update.shadowed.is_empty() {
        message.push_str("serialwrap: 以下舊安裝路徑已排在目前 bundle 之後：\n");
        for path in &update.shadowed {
            message.push_str("  ");
            message.push_str(path);
            message.push('\n');
        }
    }
    message
}

fn mark_setup_user_path_failure(
    ctx: &mut CliCtx<'_>,
    response: &mut PyDict,
    error: &str,
    root: &crate::install_layout::InstallRoot,
) {
    let record_path = crate::user_path::user_path_record_path(root);
    let retry_commands = crate::user_path::setup_retry_commands(root);
    let message = format!(
        "setup 已完成，但無法更新目前使用者 PATH：{error}。請重新執行 serialwrap setup；若目前終端 PATH 尚未更新，請直接執行安裝版：\n{retry_commands}\n首次調整前的 User PATH 記錄位置（若已建立）：{}",
        record_path.display()
    );
    let _ = ctx.io.err_str(&format!("serialwrap: {message}\n"));
    response.insert("ok", PyValue::Bool(false));
    response.insert("error_code", PyValue::Str(ErrorCode::InternalError.as_str().into()));
    response.insert("phase", PyValue::Str("setup_user_path".into()));
    response.insert("reason", PyValue::Str("user_path_update_failed".into()));
    response.insert("message", PyValue::Str(message));
}
