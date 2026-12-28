//! issue 414 W2：私有啟動環境；不沿用一般 daemon 的設定、狀態與 endpoint。
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::ffi::OsString;
use std::time::Duration;
use sw_pal::{PalPathFlavor, traits::*};

pub struct ShareEnv { inner: Arc<dyn SysEnv>, vars: Vec<(String, String)>, root: PathBuf }
impl ShareEnv {
    pub fn new(inner: Arc<dyn SysEnv>, root: PathBuf) -> Result<Arc<Self>, String> {
        if !root.is_absolute() || root.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            return Err("--share-root 必須為絕對路徑且不含 ..".into());
        }
        sw_pal::share_root::validate(&root).map_err(|_| "--share-root 必須是既有私有目錄，且不得含跨根連結".to_string())?;
        let mut vars: Vec<_> = inner.vars().into_iter().filter(|(k, _)| {
            let key = k.to_ascii_uppercase();
            !key.starts_with("SERIALWRAP_") && key != "HOME" && key != "USERPROFILE" && !key.starts_with("XDG_")
        }).collect();
        vars.push(("HOME".into(), root.to_string_lossy().into_owned()));
        vars.push(("USERPROFILE".into(), root.to_string_lossy().into_owned()));
        for (key, suffix) in [
            ("CONFIG_DIR", "config"), ("CONFIG", "config/config.yaml"), ("STATE_DIR", "state"),
            ("RUN_DIR", "run"), ("WAL_DIR", "wal"), ("LOG_DIR", "log"), ("DATA_DIR", "data"),
            ("PROFILE_DIR", "profiles"), ("EVENTS_DIR", "events.d"), ("EVENTS_RUNTIME_DIR", "events"),
            ("EVENTS_LOG_PATH", "events/events.ndjson"), ("BY_ID_DIR", "by-id"), ("BY_PATH_DIR", "by-path"),
        ] { vars.push((format!("SERIALWRAP_{key}"), root.join(suffix).to_string_lossy().into_owned())); }
        vars.push(("SERIALWRAP_ENDPOINT".into(), "tcp://127.0.0.1:0".into()));
        Ok(Arc::new(Self { inner, vars, root }))
    }
}

/// supervisor 必須提供單一明確 target；禁止 profile 把 capture 或帳密檔指回一般工作根。
pub fn validate_profiles(load: &sw_proto::config_types::LoadResult, com: &str, root: &Path) -> Result<(), String> {
    if load.profiles.len() != 1 || load.profiles[0].com != com
        || sw_pal::share_device::canonical_com(&load.profiles[0].device_by_id).as_deref() != Some(com) {
        return Err("分享 profiles 必須恰有一個顯示與實體 COM 均符合限制的 target".into());
    }
    for t in load.templates.iter().chain(load.profiles.iter().map(|p| &p.template)) {
        for path in [&t.log_dir, &t.env_file].into_iter().flatten() {
            let p = Path::new(path);
            if !p.is_absolute() || !p.starts_with(root) || p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                return Err("分享 profile 的 log_dir／env_file 必須位於私有根內".into());
            }
        }
    }
    Ok(())
}
impl SysEnv for ShareEnv {
    fn var(&self, k: &str) -> Option<String> { self.vars.iter().find(|(key, _)| key.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone()) }
    fn vars(&self) -> Vec<(String, String)> { self.vars.clone() }
    fn system_config_dir(&self) -> String { self.root.join("config").to_string_lossy().into_owned() }
    fn current_user_home(&self) -> Option<String> { Some(self.root.to_string_lossy().into_owned()) }
    fn user_home(&self, _: &str) -> Option<String> { None }
    fn current_exe(&self) -> PalResult<PathBuf> { self.inner.current_exe() }
    fn realpath(&self, p: &Path) -> PalResult<PathBuf> { self.inner.realpath(p) }
    fn terminal_columns(&self) -> Option<u16> { self.inner.terminal_columns() }
    fn stdout_is_terminal(&self) -> bool { self.inner.stdout_is_terminal() }
    fn errno_name(&self, code: i32) -> Option<&'static str> { self.inner.errno_name(code) }
    fn pid(&self) -> u32 { self.inner.pid() }
    fn path_flavor(&self) -> PalPathFlavor { self.inner.path_flavor() }
    fn run(&self, a: &[String], t: Option<Duration>) -> PalResult<CmdOutput> { self.inner.run(a, t) }
    fn run_raw(&self, a: &[String], e: Option<&[(OsString, OsString)]>, t: Option<Duration>) -> PalResult<CmdOutputRaw> { self.inner.run_raw(a, e, t) }
    fn which(&self, n: &str) -> Option<PathBuf> { self.inner.which(n) }
    fn which_all(&self, n: &str) -> Vec<PathBuf> { self.inner.which_all(n) }
    fn has_systemd(&self) -> bool { false }
    fn is_wsl(&self) -> bool { self.inner.is_wsl() }
    fn user_in_group(&self, g: &str) -> bool { self.inner.user_in_group(g) }
    fn user_identity(&self) -> String { self.inner.user_identity() }
    fn local_appdata(&self) -> Option<PathBuf> { Some(self.root.join("data")) }
}

#[cfg(all(test, feature = "test-fakes"))]
mod tests {
    use super::*;
    use sw_pal::fakes::FakeSysEnv;
    #[test]
    fn private_root_discards_general_daemon_environment() {
        let root = tempfile::tempdir().unwrap();
        let inherited = FakeSysEnv::builder().home(root.path())
            .var("SERIALWRAP_CONFIG", "/不應讀取")
            .var("SERIALWRAP_TCP_PORT", "48700")
            .var("SERIALWRAP_SOCKET_MODE", "0777")
            .var("XDG_CONFIG_HOME", "/不應讀取")
            .var("BOARD_USER", "板上使用者").build();
        let env = ShareEnv::new(inherited, root.path().to_path_buf()).unwrap();
        assert_eq!(env.var("SERIALWRAP_TCP_PORT"), None);
        assert_eq!(env.var("SERIALWRAP_SOCKET_MODE"), None);
        assert_eq!(env.var("XDG_CONFIG_HOME"), None);
        assert_eq!(env.var("BOARD_USER").as_deref(), Some("板上使用者"));
        assert_eq!(env.var("SERIALWRAP_CONFIG"), Some(root.path().join("config/config.yaml").to_string_lossy().into_owned()));
        assert_eq!(env.var("SERIALWRAP_ENDPOINT").as_deref(), Some("tcp://127.0.0.1:0"));
    }
}

/// 只在分享入口嚴格驗證；一般 daemon 保留原本寬鬆設定讀取。
pub fn validate_exclusion_types(cfg: &sw_proto::config_types::RuntimeConfig) -> bool {
    use sw_proto::yaml11::YValue;
    let Some(windows) = cfg.data.get_str("windows") else { return true; };
    let YValue::Map(windows) = windows else { return false; };
    for key in ["exclude_coms", "exclude_usb"] {
        if let Some(value) = windows.get_str(key) {
            let YValue::Seq(items) = value else { return false; };
            if key == "exclude_coms" && items.iter().any(|v| !matches!(v, YValue::Str(_))) { return false; }
        }
    }
    true
}
