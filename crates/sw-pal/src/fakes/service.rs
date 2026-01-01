//! 假 `ServiceCtl`（feature `test-fakes`）：記錄每次動作，回應與查詢結果可腳本化。
//!
//! 記錄格式：`(mode, action, with_sudo)`；`action` 為 `start|stop|restart|status`、`install`、`uninstall`、
//! `set_enabled:<true|false>`、`hard_stop`、`hold_autostart`、`release_autostart:<true|false|keep>`。
#![allow(unused_variables)]

use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use crate::service_ctl::{
    AutostartHoldKind, AutostartHoldRecord, CmdRecord, EnabledQuery, HoldState, ServiceAction, ServiceCtl,
    ServiceResult, SupervisionMode, SupervisorDefinition, TaskQuery,
};

fn mode_name(mode: &SupervisionMode) -> String {
    match mode {
        SupervisionMode::OnDemand => "on-demand".into(),
        SupervisionMode::SystemdUser => "systemd-user".into(),
        SupervisionMode::SystemdSystem => "systemd-system".into(),
        SupervisionMode::WindowsTask => "windows-task".into(),
        SupervisionMode::WindowsService => "windows-service".into(),
        SupervisionMode::Other(s) => s.clone(),
    }
}

fn action_name(action: ServiceAction) -> &'static str {
    match action {
        ServiceAction::Start => "start",
        ServiceAction::Stop => "stop",
        ServiceAction::Restart => "restart",
        ServiceAction::Status => "status",
    }
}

fn kind_for(mode: &SupervisionMode) -> AutostartHoldKind {
    match mode {
        SupervisionMode::SystemdUser | SupervisionMode::SystemdSystem => {
            AutostartHoldKind::SystemdDropIn
        }
        SupervisionMode::WindowsTask => AutostartHoldKind::TaskDisabled,
        SupervisionMode::WindowsService => AutostartHoldKind::ServiceDisabled,
        _ => AutostartHoldKind::NoSupervisor,
    }
}

#[derive(Debug, Default)]
pub struct FakeServiceCtl {
    modes: Vec<SupervisionMode>,
    actions: Mutex<Vec<(u64, String, String, bool)>>,
    responses: Mutex<VecDeque<ServiceResult>>,
    query_seq: Mutex<VecDeque<TaskQuery>>,
    last_query: Mutex<Option<TaskQuery>>,
    held: Arc<AtomicBool>,
    ignore_hold: AtomicBool,
    hold_prior_restart: Mutex<Option<String>>,
    model: Mutex<Option<ServiceModelState>>,
    hard_stop_rpc: Mutex<Option<(Arc<super::rpc::FakeRpcConnector>, String)>>,
    start_spawn_counter: Mutex<Option<Arc<std::sync::atomic::AtomicUsize>>>,
    enabled_query: Mutex<Option<EnabledQuery>>,
    stop_rpc: Mutex<Option<(Arc<super::rpc::FakeRpcConnector>, String)>>,
    stop_signal: Arc<AtomicBool>,
    main_pids: Mutex<std::collections::BTreeMap<String, Result<Option<u32>, String>>>,
    strict_dropin: AtomicBool,
    /// 開啟後 `release_autostart` 帶 `Some(enabled)` 時同步更新有狀態模型的 enabled（預設關閉，既有測試行為不變）。
    release_restores_enabled: AtomicBool,
    /// `install`／`uninstall`／`set_enabled` 的腳本化命令失敗（動作名稱 → 非 0 結束碼）。
    record_failures: Mutex<std::collections::BTreeMap<String, i32>>,
}

/// 有狀態監管模型的快照（`FakeServiceCtl::set_model`／`query_now`）：`enabled` 為 `None` 表示未註冊。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceModelState {
    pub enabled: Option<bool>,
    pub running: bool,
}

impl FakeServiceCtl {
    pub fn new(modes: Vec<SupervisionMode>) -> Arc<Self> {
        Arc::new(Self {
            modes,
            ..Self::default()
        })
    }

    /// 開啟後 `release_autostart(_, Some(enabled), _)` 會同步把有狀態模型的 enabled 設為該值，
    /// 對齊真實 systemd 撤銷 hold 時 `enable`／`disable` 會改變監管項的開機啟動狀態。
    pub fn set_release_restores_enabled(&self, restore: bool) {
        self.release_restores_enabled.store(restore, Ordering::SeqCst);
    }

    /// S1-f3c66b4-2：開啟後 systemd hold 紀錄帶 drop-in 路徑，release 缺 drop-in 路徑的 systemd hold 即失敗
    /// （對齊 `SystemdCtl::release_named`）。預設關閉，既有替身行為不變。
    pub fn set_strict_dropin(&self, strict: bool) {
        self.strict_dropin.store(strict, std::sync::atomic::Ordering::SeqCst);
    }

    /// 讓之後的 `install`／`uninstall`／`set_enabled:*`（以記錄用的動作名稱指定，例如 `"install"`、
    /// `"set_enabled:true"`）回傳一筆結束碼為 `rc` 的失敗命令紀錄；預設仍回空清單（成功）。
    pub fn fail_records(&self, action: &str, rc: i32) {
        self.record_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(action.to_string(), rc);
    }

    fn scripted_records(&self, action: &str) -> Vec<CmdRecord> {
        match self
            .record_failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(action)
        {
            Some(rc) => vec![CmdRecord {
                argv: vec!["fake-supervisor-cmd".to_string(), action.to_string()],
                rc: *rc,
            }],
            None => Vec::new(),
        }
    }

    /// 依呼叫順序回傳記錄 `(mode, action, with_sudo)`。
    pub fn actions(&self) -> Vec<(String, String, bool)> {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, mode, action, sudo)| (mode.clone(), action.clone(), *sudo))
            .collect()
    }

    /// 同 `actions`，回傳 `(事件序號, "<mode>", action)` 的 action 事件（事件合併用）。
    pub fn action_events(&self) -> Vec<(u64, String)> {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(seq, _, action, _)| (*seq, action.clone()))
            .collect()
    }

    /// 下一次 `action`／`action_named` 的回應（依序；用盡後回預設成功）。
    pub fn respond(&self, r: ServiceResult) {
        self.responses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(r);
    }

    /// 設定有狀態模型（`TestEnv::with_supervisor_state` 使用）：之後的 start／stop／restart／hard_stop／set_enabled
    /// 會更新 `enabled`／`running`，未腳本化的 `query` 由此狀態推導（`enabled==Some(false)`→`Disabled`、running→`Running`、其餘→`Ready`）。
    pub fn set_model(&self, enabled: Option<bool>, running: bool) {
        *self.model.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(ServiceModelState { enabled, running });
    }

    /// 目前有狀態模型的快照。
    pub fn query_now(&self) -> ServiceModelState {
        self.model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or(ServiceModelState {
                enabled: None,
                running: false,
            })
    }

    /// 配置 hard stop 後要停止的測試 RPC endpoint。
    pub fn stop_rpc_on_hard_stop(&self, rpc: Arc<super::rpc::FakeRpcConnector>, endpoint: &str) {
        *self.hard_stop_rpc.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((rpc, endpoint.to_string()));
    }

    /// 模擬受監管器啟動 daemon，解除 RPC 替身的 spawn gate，但不記成 CLI 直接 spawn。
    pub fn set_start_spawn_counter(&self, counter: Arc<std::sync::atomic::AtomicUsize>) {
        *self
            .start_spawn_counter
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(counter);
    }

    /// 目前 autostart hold 狀態。
    pub fn hold_state_now(&self) -> HoldState {
        self.autostart_hold_state(&SupervisionMode::OnDemand)
    }

    /// 監管 hold 狀態的共享旗標，供 RPC 替身模擬 RestartOnFailure。
    pub fn hold_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.held)
    }

    /// 設定假監管器是否忽略自動啟動 hold。
    pub fn set_ignore_hold(&self, ignore: bool) {
        self.ignore_hold.store(ignore, Ordering::SeqCst);
    }

    /// 設定假 systemd hold 所觀察到的 Restart 原值。
    pub fn set_hold_prior_restart(&self, restart: Option<String>) {
        *self
            .hold_prior_restart
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = restart;
    }

    /// OD-48 D4：`action(Stop)`（systemctl stop）時停止的測試 RPC endpoint（與 hard stop 分開設定）。
    pub fn stop_rpc_on_stop(&self, rpc: Arc<super::rpc::FakeRpcConnector>, endpoint: &str) {
        *self.stop_rpc.lock().unwrap_or_else(|e| e.into_inner()) = Some((rpc, endpoint.to_string()));
    }

    /// 是否曾執行 `action(Stop)` 的共享旗標（供行程替身判定監管停止後的存活）。
    pub fn stop_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop_signal)
    }

    /// OD-48 D8：之後 `query_enabled` 回傳此結果（未設定時回 `NotSupported`，沿用 `query` 映射）。
    pub fn set_enabled_query(&self, query: Option<EnabledQuery>) {
        *self.enabled_query.lock().unwrap_or_else(|e| e.into_inner()) = query;
    }

    /// OD-48 D4：指定監管模式回報的 `MainPID`（未設定 → `Ok(None)`）。
    pub fn set_main_pid(&self, mode: &SupervisionMode, pid: Result<Option<u32>, String>) {
        self.main_pids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(mode_name(mode), pid);
    }

    /// 記錄被監管拉起的 pid 清單。
    pub fn relaunches(&self) -> Vec<u32> {
        Vec::new()
    }

    /// 依序回傳 `query`／`query_named` 的結果；用盡後重複最後一筆（不得以 `NotFound` 讓等待迴圈假綠）。
    /// 從未腳本化時：有模型則由模型推導，否則回 `NotFound`。
    pub fn query_script(&self, seq: Vec<TaskQuery>) {
        *self.query_seq.lock().unwrap_or_else(|e| e.into_inner()) = seq.into();
    }

    fn log(&self, mode: &SupervisionMode, action: &str, with_sudo: bool) {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((
                super::next_event_seq(),
                mode_name(mode),
                action.to_string(),
                with_sudo,
            ));
        let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = model.as_mut() {
            match action {
                "start" | "restart" => m.running = true,
                "stop" | "hard_stop" => m.running = false,
                "set_enabled:true" => m.enabled = Some(true),
                "set_enabled:false" => m.enabled = Some(false),
                _ => {}
            }
        }
        if action == "stop" {
            self.stop_signal.store(true, Ordering::SeqCst);
            if let Some((rpc, endpoint)) = self
                .stop_rpc
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                rpc.stop_endpoint(endpoint);
            }
        }
        if action == "hard_stop" {
            if let Some((rpc, endpoint)) = self
                .hard_stop_rpc
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                rpc.stop_endpoint(endpoint);
            }
        }
    }

    fn default_result(mode: &SupervisionMode, action: &str) -> ServiceResult {
        ServiceResult {
            ok: true,
            mode: mode_name(mode),
            action: action.to_string(),
            rc: Some(0),
            stdout: None,
            stderr: None,
            error_code: None,
            hint: None,
            phase: None,
        }
    }

    fn next_result(&self, mode: &SupervisionMode, action: &str) -> ServiceResult {
        self.responses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .unwrap_or_else(|| Self::default_result(mode, action))
    }
}

impl ServiceCtl for FakeServiceCtl {
    fn supported_modes(&self) -> Vec<SupervisionMode> {
        self.modes.clone()
    }

    fn action(
        &self,
        mode: &SupervisionMode,
        action: ServiceAction,
        with_sudo: bool,
    ) -> ServiceResult {
        self.log(mode, action_name(action), with_sudo);
        if action == ServiceAction::Start {
            if let Some(counter) = self
                .start_spawn_counter
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
            {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        }
        let mut result = self.next_result(mode, action_name(action));
        if action == ServiceAction::Start
            && self.held.load(Ordering::SeqCst)
            && !self.ignore_hold.load(Ordering::SeqCst)
        {
            if let Some(model) = self
                .model
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_mut()
            {
                model.running = false;
            }
            result.ok = false;
            result.rc = Some(1);
            result.error_code = Some("INTERNAL_ERROR".into());
            result.hint = Some("autostart hold 生效中，拒絕啟動".into());
        }
        result
    }

    fn action_named(
        &self,
        mode: &SupervisionMode,
        name: &str,
        action: ServiceAction,
        with_sudo: bool,
    ) -> ServiceResult {
        self.log(mode, action_name(action), with_sudo);
        self.next_result(mode, action_name(action))
    }

    fn install(&self, def: &SupervisorDefinition, with_sudo: bool) -> Vec<CmdRecord> {
        self.log(&def.mode, "install", with_sudo);
        self.scripted_records("install")
    }

    fn install_plan(&self, _def: &SupervisorDefinition) -> Vec<Vec<String>> {
        Vec::new()
    }

    fn uninstall(&self, mode: &SupervisionMode, with_sudo: bool) -> Vec<CmdRecord> {
        self.log(mode, "uninstall", with_sudo);
        self.scripted_records("uninstall")
    }

    fn uninstall_named(
        &self,
        mode: &SupervisionMode,
        _name: &str,
        with_sudo: bool,
    ) -> Vec<CmdRecord> {
        self.log(mode, "uninstall", with_sudo);
        Vec::new()
    }

    fn set_enabled(
        &self,
        mode: &SupervisionMode,
        enabled: bool,
        with_sudo: bool,
    ) -> Vec<CmdRecord> {
        self.log(mode, &format!("set_enabled:{enabled}"), with_sudo);
        self.scripted_records(&format!("set_enabled:{enabled}"))
    }

    fn query(&self, _mode: &SupervisionMode) -> TaskQuery {
        let next = self
            .query_seq
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        let mut last = self.last_query.lock().unwrap_or_else(|e| e.into_inner());
        match next {
            Some(q) => {
                *last = Some(q.clone());
                q
            }
            None => {
                if let Some(m) = *self.model.lock().unwrap_or_else(|e| e.into_inner()) {
                    return match (m.enabled, m.running) {
                        (Some(false), _) => TaskQuery::NotRunning("Disabled".into()),
                        (_, true) => TaskQuery::Running,
                        _ => TaskQuery::NotRunning("Ready".into()),
                    };
                }
                last.clone().unwrap_or(TaskQuery::NotFound)
            }
        }
    }

    fn query_named(&self, mode: &SupervisionMode, _name: &str) -> TaskQuery {
        self.query(mode)
    }

    fn hard_stop(&self, mode: &SupervisionMode, with_sudo: bool) -> ServiceResult {
        self.log(mode, "hard_stop", with_sudo);
        self.next_result(mode, "hard_stop")
    }

    fn hold_autostart(
        &self,
        mode: &SupervisionMode,
        with_sudo: bool,
    ) -> Result<AutostartHoldRecord, ServiceResult> {
        self.log(mode, "hold_autostart", with_sudo);
        // 腳本化失敗：respond() 的下一筆 ok=false 即為 hold 失敗（R5-F1 失敗路徑注入）。
        let scripted = self.next_result(mode, "hold_autostart");
        if !scripted.ok {
            return Err(scripted);
        }
        self.held.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(AutostartHoldRecord {
            mode: mode.clone(),
            kind: kind_for(mode),
            name: None,
            dropin_path: (self.strict_dropin.load(std::sync::atomic::Ordering::SeqCst)
                && kind_for(mode) == AutostartHoldKind::SystemdDropIn)
                .then(|| std::path::PathBuf::from(format!("/fake/{}/serialwrap.service.d/zz-serialwrap-hold.conf", mode.as_str()))),
            prior_enabled: None,
            prior_restart: self
                .hold_prior_restart
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone(),
            ran: Vec::new(),
        })
    }

    fn release_autostart(
        &self,
        hold: &AutostartHoldRecord,
        restore_enabled: Option<bool>,
        with_sudo: bool,
    ) -> Result<Vec<CmdRecord>, ServiceResult> {
        let tag = match restore_enabled {
            Some(true) => "true",
            Some(false) => "false",
            None => "keep",
        };
        self.log(&hold.mode, &format!("release_autostart:{tag}"), with_sudo);
        if self.strict_dropin.load(std::sync::atomic::Ordering::SeqCst)
            && hold.kind == AutostartHoldKind::SystemdDropIn
            && hold.dropin_path.is_none()
        {
            return Err(ServiceResult {
                ok: false, mode: hold.mode.as_str().to_string(), action: "release_autostart".into(), rc: Some(1),
                stdout: None, stderr: None, error_code: Some("INTERNAL_ERROR"),
                hint: Some("hold 紀錄缺少 drop-in 路徑".into()), phase: Some("autostart_release"),
            });
        }
        let scripted = self.next_result(&hold.mode, "release_autostart");
        if !scripted.ok {
            return Err(scripted);
        }
        self.held.store(false, std::sync::atomic::Ordering::SeqCst);
        if self.release_restores_enabled.load(Ordering::SeqCst) {
            if let (Some(enabled), Some(model)) = (
                restore_enabled,
                self.model.lock().unwrap_or_else(|e| e.into_inner()).as_mut(),
            ) {
                model.enabled = Some(enabled);
            }
        }
        Ok(Vec::new())
    }

    fn autostart_hold_state(&self, _mode: &SupervisionMode) -> HoldState {
        if self.held.load(std::sync::atomic::Ordering::SeqCst) {
            HoldState::Held
        } else {
            HoldState::NotHeld
        }
    }

    fn hold_autostart_named(
        &self,
        mode: &SupervisionMode,
        name: &str,
        with_sudo: bool,
    ) -> Result<AutostartHoldRecord, ServiceResult> {
        let mut hold = self.hold_autostart(mode, with_sudo)?;
        hold.name = Some(name.to_string());
        Ok(hold)
    }

    fn query_enabled(&self, _mode: &SupervisionMode) -> EnabledQuery {
        self.enabled_query
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or(EnabledQuery::NotSupported)
    }

    fn main_pid(&self, mode: &SupervisionMode) -> Result<Option<u32>, String> {
        self.main_pids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&mode_name(mode))
            .cloned()
            .unwrap_or(Ok(None))
    }
}
