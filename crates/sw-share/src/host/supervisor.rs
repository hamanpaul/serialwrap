//! 分享端狀態機；所有等待都經 `tick`，停止、期限與 provider 退出在任何階段都看得到。
use super::{
    relay::Relay, DaemonChild, DaemonState, Device, End, Failure, Holder, Invitation, Parts, Plan, ProbeState, ProviderChild,
    ProviderState, CLEANUP_PENDING, DAEMON_DOWN, EXCLUDED, PROBE_FAILED, PROVIDER_UNAVAILABLE,
};
use crate::{
    gateway::MAX_SHARE,
    wire::{Identity, Server},
    Clock, Daemon, DaemonError, Gateway,
};
use serde_json::{json, Value};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

const POLL: Duration = Duration::from_millis(200);
/// daemon 綁定並回報 endpoint 的期限。
const REPORT_LIMIT: Duration = Duration::from_secs(30);
/// 已取得 COM 但登入／接線未完成的期限；自最後一次「被占用」起算，占用本身不設期限。
const ATTACH_LIMIT: Duration = Duration::from_secs(300);
/// 等候占用者查詢的期限；查不完就說未知。
const HOLDER_LIMIT: Duration = Duration::from_secs(5);
/// daemon 結束後，等它最後的輸出讀完的期限。
const OUTPUT_LIMIT: Duration = Duration::from_secs(2);
const PROVIDER_LIMIT: Duration = Duration::from_secs(60);
const PROBE_LIMIT: Duration = Duration::from_secs(120);
const CONSOLE_LIMIT: Duration = Duration::from_secs(10);
/// 裝置拔除後等待同一裝置回來的期限；也是無法續用時保留 daemon 退出證據的時間。
const RETURN_LIMIT: Duration = Duration::from_secs(300);
/// 重建後撐不到這段時間就又退出，算一次反覆退出。
const STABLE_AFTER: Duration = Duration::from_secs(30);
const MAX_STRIKES: u32 = 3;
/// 邀請期限與閘道相同；碼中的 UTC 時間只供顯示。
const INVITE_SECONDS: u64 = 300;

enum Halt {
    End(End),
    Failed(Failure),
}
impl From<Failure> for Halt {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}
#[derive(Clone)]
enum Phase {
    Up(Arc<dyn DaemonChild>, u64),
    /// 還沒有結論：遠端只看到暫時不可用。
    Rebuilding,
    /// 已由子程序 handle 確認退出，而且不再重建。
    Down,
}
struct Row {
    session: String,
    state: String,
    console: Option<SocketAddr>,
}
fn find(reply: &Value, com: &str) -> Option<Row> {
    let row = reply["sessions"].as_array()?.iter().find(|row| row["com"] == com)?;
    let console = row["console_endpoint"]
        .as_str()
        .filter(|_| row["stale"] != true)
        .and_then(|text| text.parse::<SocketAddr>().ok())
        .filter(|a| a.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST) && a.port() != 0);
    Some(Row { session: row["session_id"].as_str()?.into(), state: row["state"].as_str()?.into(), console })
}
fn usable(state: &str) -> bool {
    matches!(state, "READY" | "ATTACHED")
}
/// 占用提示；只有查得到證據的程式才列出。檔名由對方決定，不得帶控制字元到使用者的終端。
fn occupied(com: &str, holders: &[Holder]) -> String {
    let names: Vec<String> = holders.iter()
        .map(|h| format!("{}（pid {}）", h.name.chars().filter(|c| !c.is_control()).take(80).collect::<String>(), h.pid)).collect();
    if names.is_empty() {
        return format!("{com} 尚無法獨占，持有者未知。請在直接連 {com} 的終端中斷連線；正在等候……");
    }
    format!("{com} 尚無法獨占，持有者是 {}。請在該程式中斷與 {com} 的連線；正在等候……", names.join("、"))
}
/// 閘道、console 轉接與狀態機共同看到的 daemon；只有狀態機能改變階段。
struct Link {
    phase: Mutex<Phase>,
    com: String,
}
impl Link {
    fn phase(&self) -> Phase {
        self.phase.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn set(&self, phase: Phase) {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = phase;
    }
    fn row(&self) -> Option<Row> {
        let Phase::Up(child, _) = self.phase() else { return None };
        let reply = child.connect().ok()?.call("session.list", json!({})).ok()?;
        find(&reply, &self.com)
    }
    fn console(&self) -> Option<SocketAddr> {
        self.row()?.console
    }
}
/// 閘道的 daemon 端。連線失敗後可對仍存活的同一個子程序重新連線，但失敗的請求絕不重送。
struct LinkedDaemon {
    link: Arc<Link>,
    rpc: Option<(u64, Box<dyn Daemon>)>,
}
impl Daemon for LinkedDaemon {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, DaemonError> {
        let (child, epoch) = match self.link.phase() {
            Phase::Up(child, epoch) => (child, epoch),
            Phase::Rebuilding => return Err(DaemonError::Unavailable),
            Phase::Down => return Err(DaemonError::ConfirmedExit),
        };
        if self.rpc.as_ref().is_none_or(|(e, _)| *e != epoch) {
            self.rpc = None;
            self.rpc = Some((epoch, child.connect()?));
        }
        let (_, rpc) = self.rpc.as_mut().ok_or(DaemonError::Unavailable)?;
        let reply = rpc.call(method, params);
        if reply.is_err() {
            self.rpc = None;
        }
        reply
    }
}

struct Host<'a> {
    plan: &'a Plan,
    p: Parts,
    link: Arc<Link>,
    daemon: Option<Arc<dyn DaemonChild>>,
    relay: Option<Relay>,
    gateway: Option<Arc<Gateway>>,
    server: Option<Server>,
    provider: Option<Box<dyn ProviderChild>>,
    /// 整場期限的起點，與閘道相同。
    started: Option<Duration>,
    published: bool,
    epoch: u64,
    session: String,
}

/// 執行一場分享直到停止；返回時已撤權、停止所有子程序並釋放 COM。
pub fn run(plan: &Plan, parts: Parts) -> Result<End, Failure> {
    let link = Arc::new(Link { phase: Mutex::new(Phase::Rebuilding), com: plan.com.clone() });
    let mut host = Host {
        plan, p: parts, link, daemon: None, relay: None, gateway: None, server: None, provider: None,
        started: None, published: false, epoch: 0, session: String::new(),
    };
    let halt = match host.start() {
        Ok(()) => host.watch(),
        Err(halt) => halt,
    };
    let clean = host.shutdown();
    match halt {
        Halt::Failed(mut failure) => {
            if !clean {
                failure.message.push_str("；另有子程序無法確認已結束");
            }
            Err(failure)
        }
        Halt::End(_) if !clean => Err(Failure::new(CLEANUP_PENDING, "分享已撤權，但無法確認所有子程序都已結束")),
        Halt::End(end) => Ok(end),
    }
}

impl Host<'_> {
    fn phase(&self, phase: &'static str) {
        self.p.status.update(|s| s.phase = phase);
    }
    fn stopped(&self) -> Result<(), Halt> {
        if self.p.stop.requested() {
            return Err(Halt::End(if self.published { End::Stopped } else { End::Cancelled }));
        }
        Ok(())
    }
    /// 等候一小段時間；公布後的 provider 退出與整場期限也在這裡處理。
    fn tick(&mut self, d: Duration) -> Result<(), Halt> {
        self.stopped()?;
        if self.published {
            self.watch_provider();
            if self.started.is_some_and(|t| self.p.timer.now().saturating_sub(t) >= MAX_SHARE) {
                return Err(Halt::End(End::Expired));
            }
        }
        self.p.timer.wait(d);
        self.stopped()
    }
    fn elapsed(&self, since: Duration) -> Duration {
        self.p.timer.now().saturating_sub(since)
    }

    fn start(&mut self) -> Result<(), Halt> {
        self.phase("starting");
        self.stopped()?;
        self.p.providers.verify()?;
        self.stopped()?;
        // 隔離 daemon 只認得它自己先看到的板；使用者選定的是哪一塊，由這裡在開埠前後各核對一次。
        self.chosen()?;
        let row = self.launch()?;
        self.chosen()?;
        self.session = row.session;
        self.admit();
        self.p.screen.progress(&format!("已取得 {}，profile={}，狀態={}。", self.plan.com, self.plan.profile, row.state));

        let com = self.plan.com.strip_prefix("COM").and_then(|n| n.parse::<u16>().ok()).unwrap_or(0);
        let upstream = self.link.clone();
        let relay = Relay::start(47000u16.checked_add(com), Arc::new(move || upstream.console()))
            .map_err(|_| Failure::new(PROBE_FAILED, "無法在 127.0.0.1 建立本機 console 入口"))?;
        let console_url = format!("telnet://{}", relay.address());
        self.relay = Some(relay);
        self.p.status.update(|s| s.console_url = Some(console_url.clone()));

        let clock: Arc<dyn Clock> = self.p.timer.clone();
        let daemon = LinkedDaemon { link: self.link.clone(), rpc: None };
        let (gateway, credentials) = Gateway::new(Box::new(daemon), clock, &self.plan.com, &self.session, self.plan.commands);
        self.gateway = Some(gateway.clone());
        self.started = Some(self.p.timer.now());
        let failed = |()| Failure::new(PROBE_FAILED, "無法建立分享閘道");
        let identity = Identity::generate().map_err(failed)?;
        let pin = identity.fingerprint.clone();
        let server = Server::start(gateway.clone(), identity).map_err(failed)?;
        let origin = server.address;
        self.server = Some(server);

        self.phase("connecting");
        self.provider = Some(self.p.providers.start(origin)?);
        let host = self.provider_ready()?;
        let probe = json!({"method":"probe","params":{"share_id":credentials.share_id,"secret":credentials.probe}});
        self.probe(&host, &pin, probe)?;
        self.p.screen.progress(&format!("已從公開入口驗證分享閘道及 {}。", self.plan.com));

        let row = self.console_ready()?;
        self.healthy()?;
        self.stopped()?;
        let expires_at = self.p.timer.unix_seconds() + INVITE_SECONDS;
        let code = gateway.publish(&host, &pin, expires_at)
            .map_err(|()| Failure::new(PROBE_FAILED, "分享閘道拒絕公布連線碼"))?;
        let invitation = Invitation {
            com: self.plan.com.clone(), command: self.plan.commands && row.state == "READY", state: row.state,
            console_url, code, expires_at,
        };
        // 產生碼與交付之間仍可能停止或失去子程序；這時不印碼，由共同的收尾撤權。
        self.healthy()?;
        self.stopped()?;
        self.published = true;
        self.p.status.update(|s| {
            s.phase = "sharing";
            s.remote = true;
            s.expires_at = Some(expires_at);
        });
        self.p.screen.invite(&invitation);
        Ok(())
    }
    fn chosen(&mut self) -> Result<(), Halt> {
        let why = match self.p.daemons.chosen() {
            Device::Same => return Ok(()),
            Device::Unreadable => "現在讀不到裝置的登錄資料，無法核對是不是選定的那一個；沒有公布連線碼，請稍後重新分享",
            _ => "上的裝置與選定時不同，或已無法核對身分；沒有公布連線碼，請確認接線後重新分享",
        };
        Err(Failure::new(EXCLUDED, format!("{} {why}", self.plan.com)).into())
    }
    /// 開始讓閘道與本機 console 使用目前的 daemon；重建時必須先完成所有核對。
    fn admit(&mut self) {
        if let Some(child) = self.daemon.clone() {
            self.epoch += 1;
            self.link.set(Phase::Up(child, self.epoch));
        }
    }
    /// 啟動隔離 daemon 並等到所選 COM 可用，但還不開放使用；第一次啟動與重建共用。
    fn launch(&mut self) -> Result<Row, Halt> {
        let row = self.attach();
        // 任何離開的路徑都不留下查詢。
        self.p.holders.stop();
        row
    }
    fn attach(&mut self) -> Result<Row, Halt> {
        let child = self.p.daemons.start()?;
        self.daemon = Some(child.clone());
        let begun = self.p.timer.now();
        let mut idle = begun;
        // 占用者查詢開始的時間，以及是否已說明過；一次啟動只查一次、說一次。
        let (mut asked, mut told) = (None, false);
        let mut exited = None;
        let mut rpc: Option<Box<dyn Daemon>> = None;
        let mut last = String::from("未知");
        loop {
            let state = child.state();
            // 先看輸出是否讀完，再取占用通知；順序相反會漏掉兩者之間才讀到的那一筆。
            let settled = child.settled();
            // 占用後可能不到一次輪詢 daemon 就結束，所以不論它在哪個階段都要看。
            if child.busy() {
                idle = self.p.timer.now();
                if asked.is_none() {
                    asked = Some(idle);
                    self.phase("waiting");
                    self.p.holders.start(child.pid());
                }
            }
            match state {
                DaemonState::Exited if !settled && self.elapsed(*exited.get_or_insert(self.p.timer.now())) < OUTPUT_LIMIT => {}
                // 認不出身分的埠一被占用，daemon 就會結束；先說出是誰占用，再回報原因。
                DaemonState::Exited if asked.is_some() && !told => {}
                DaemonState::Exited => {
                    return Err(child.reason().unwrap_or_else(|| Failure::new(DAEMON_DOWN, "隔離 daemon 在接上 COM 之前結束")).into());
                }
                DaemonState::Starting if self.elapsed(begun) >= REPORT_LIMIT => {
                    return Err(Failure::new(DAEMON_DOWN, "隔離 daemon 沒有在期限內回報 endpoint").into());
                }
                DaemonState::Starting => {}
                DaemonState::Up => {
                    if rpc.is_none() {
                        rpc = child.connect().ok();
                    }
                    match rpc.as_mut().map(|r| r.call("session.list", json!({}))) {
                        Some(Ok(reply)) => {
                            if let Some(row) = find(&reply, &self.plan.com) {
                                if usable(&row.state) {
                                    return Ok(row);
                                }
                                last = row.state;
                            }
                        }
                        Some(Err(_)) => rpc = None,
                        None => {}
                    }
                    if self.elapsed(idle) >= ATTACH_LIMIT {
                        return Err(Failure::new(DAEMON_DOWN, format!("{} 沒有在期限內就緒（狀態 {last}）", self.plan.com)).into());
                    }
                }
            }
            if let Some(since) = asked.filter(|_| !told) {
                let found = self.p.holders.poll();
                if found.is_some() || self.elapsed(since) >= HOLDER_LIMIT {
                    told = true;
                    self.p.holders.stop();
                    self.p.screen.progress(&occupied(&self.plan.com, &found.unwrap_or_default()));
                }
            }
            self.tick(POLL)?;
        }
    }
    /// 公布前的必要條件；任何一項消失都不得繼續。
    fn healthy(&mut self) -> Result<(), Halt> {
        let daemon = self.daemon.as_ref().map(|d| d.state());
        if daemon != Some(DaemonState::Up) {
            let reason = self.daemon.as_ref().and_then(|d| d.reason());
            return Err(reason.unwrap_or_else(|| Failure::new(DAEMON_DOWN, "隔離 daemon 在公布前結束")).into());
        }
        if self.provider.as_mut().is_some_and(|p| p.state() == ProviderState::Exited) {
            return Err(Failure::new(PROVIDER_UNAVAILABLE, "隧道程式在公布前結束").into());
        }
        Ok(())
    }
    fn provider_ready(&mut self) -> Result<String, Halt> {
        let begun = self.p.timer.now();
        loop {
            self.healthy()?;
            if let Some(ProviderState::Ready(host)) = self.provider.as_mut().map(|p| p.state()) {
                return Ok(host);
            }
            if self.elapsed(begun) >= PROVIDER_LIMIT {
                return Err(Failure::new(PROVIDER_UNAVAILABLE, "隧道程式沒有在期限內取得公開入口").into());
            }
            self.tick(POLL)?;
        }
    }
    fn probe(&mut self, host: &str, pin: &str, request: Value) -> Result<(), Halt> {
        let failed = |text: &str| Halt::Failed(Failure::new(PROBE_FAILED, text));
        let begun = self.p.timer.now();
        loop {
            self.p.public.start(host, pin, request.clone());
            let reply = loop {
                self.healthy()?;
                match self.p.public.poll() {
                    ProbeState::Reply(reply) => break Some(reply),
                    ProbeState::Lost => return Err(failed("公開入口在驗證途中斷線，沒有公布連線碼")),
                    ProbeState::NotSent => break None,
                    ProbeState::Pending => {}
                }
                if self.elapsed(begun) >= PROBE_LIMIT {
                    return Err(failed("公開入口沒有在期限內回應，沒有公布連線碼"));
                }
                self.tick(POLL)?;
            };
            if let Some(reply) = reply {
                let good = reply["ok"] == true && reply["com"] == self.plan.com.as_str() && reply["state"].as_str().is_some_and(usable);
                return if good { Ok(()) } else { Err(failed("從公開入口查到的分享與所選 COM 不符，沒有公布連線碼")) };
            }
            // 秘密尚未送出，隧道剛建立時 DNS 或轉送可能還沒生效。
            if self.elapsed(begun) >= PROBE_LIMIT {
                return Err(failed("無法從公開入口連回分享閘道，沒有公布連線碼"));
            }
            self.tick(Duration::from_secs(1))?;
        }
    }
    fn console_ready(&mut self) -> Result<Row, Halt> {
        let begun = self.p.timer.now();
        loop {
            self.healthy()?;
            if let Some(row) = self.link.row().filter(|row| row.console.is_some() && usable(&row.state)) {
                return Ok(row);
            }
            if self.elapsed(begun) >= CONSOLE_LIMIT {
                return Err(Failure::new(PROBE_FAILED, "本機 console 尚未可用，沒有公布連線碼").into());
            }
            self.tick(POLL)?;
        }
    }

    fn watch(&mut self) -> Halt {
        let mut stable_since = self.p.timer.now();
        let mut strikes = 0;
        loop {
            if self.daemon.as_ref().is_none_or(|d| d.state() == DaemonState::Exited) {
                strikes = if self.elapsed(stable_since) < STABLE_AFTER { strikes + 1 } else { 0 };
                if let Err(halt) = self.rebuild(strikes) {
                    return halt;
                }
                stable_since = self.p.timer.now();
            }
            if let Err(halt) = self.tick(POLL) {
                return halt;
            }
        }
    }
    /// provider 死亡後新程序會拿到不同 hostname，原受邀者無從得知；撤遠端權並保留本機 console。
    fn watch_provider(&mut self) {
        if self.provider.as_mut().is_none_or(|p| p.state() != ProviderState::Exited) {
            return;
        }
        if let Some(mut server) = self.server.take() {
            server.stop();
        }
        self.p.status.update(|s| s.remote = false);
        self.p.screen.progress("隧道已中斷，遠端授權已撤銷；本機 console 仍可使用。要恢復遠端連線，請停止後重新分享。");
        self.stop_provider();
    }
    /// 只有可證明是同一個裝置才重新開埠；固定 console URL 與遠端授權都沿用。
    fn rebuild(&mut self, mut strikes: u32) -> Result<(), Halt> {
        self.link.set(Phase::Rebuilding);
        self.phase("reconnecting");
        self.p.screen.progress(&format!("{} 的隔離 daemon 已結束，正在確認裝置……", self.plan.com));
        let mut begun = self.p.timer.now();
        loop {
            if strikes >= MAX_STRIKES {
                return Err(self.down("隔離 daemon 反覆結束，已停止重試"));
            }
            match self.p.daemons.device() {
                Device::Unproven => {
                    return Err(self.down("無法證明目前插著的是同一個裝置，不沿用原有授權"));
                }
                Device::Unreadable => {
                    return Err(self.down("讀不到裝置的登錄資料，無法確認是不是原本的裝置，不沿用原有授權"));
                }
                // 暫時不在與暫時列不出來都可能恢復，等到期限為止。
                Device::Missing if self.elapsed(begun) >= RETURN_LIMIT => {
                    return Err(self.down("裝置沒有在期限內回來"));
                }
                Device::Unlisted if self.elapsed(begun) >= RETURN_LIMIT => {
                    return Err(self.down("一直讀不到序列埠清單，無法確認裝置是否還在"));
                }
                Device::Missing | Device::Unlisted => {}
                Device::Same => {
                    let started = match self.launch() {
                        Ok(row) => Some(row),
                        Err(Halt::Failed(_)) => None,
                        Err(end) => return Err(end),
                    };
                    // 開埠期間仍可能換板；接上之後再核對一次，通過前閘道一律不派送。
                    let same_session = started.as_ref().map(|row| row.session == self.session);
                    if same_session == Some(true) && self.p.daemons.device() == Device::Same {
                        self.admit();
                        self.phase("sharing");
                        self.p.screen.progress(&format!("{} 已重新接上，沿用同一個本機入口。", self.plan.com));
                        return Ok(());
                    }
                    // 不採用的 daemon 可能仍持有 COM；先確認結束，才能回報或再開同一個 COM。
                    if !self.stop_daemon() {
                        return Err(self.down("無法確認前一個隔離 daemon 已結束"));
                    }
                    if same_session == Some(false) {
                        return Err(self.down("重新啟動後的 session 與原本不同"));
                    }
                    strikes += 1;
                    begun = self.p.timer.now();
                }
            }
            self.tick(POLL)?;
        }
    }
    /// 不再重建：閘道多留一段時間，讓已認證的受邀者取得 daemon 已退出的證據，再完整停止。
    fn down(&mut self, reason: &str) -> Halt {
        self.link.set(Phase::Down);
        self.phase("daemon_down");
        self.p.screen.progress(&format!("{reason}。請停止後重新分享。"));
        let begun = self.p.timer.now();
        while self.elapsed(begun) < RETURN_LIMIT {
            if self.tick(POLL).is_err() {
                break;
            }
        }
        Halt::Failed(Failure::new(DAEMON_DOWN, reason))
    }

    fn stop_provider(&mut self) -> bool {
        self.provider.take().is_none_or(|mut p| p.stop())
    }
    fn stop_daemon(&mut self) -> bool {
        self.daemon.take().is_none_or(|d| d.stop())
    }
    /// 唯一的收尾順序；可重複呼叫。撤權完成之前不碰任何會釋放 COM 的步驟。
    fn shutdown(&mut self) -> bool {
        self.phase("stopping");
        if let Some(mut server) = self.server.take() {
            server.stop();
        }
        if let Some(gateway) = self.gateway.take() {
            gateway.revoke();
        }
        self.p.status.update(|s| s.remote = false);
        let provider = self.stop_provider();
        if let Some(mut relay) = self.relay.take() {
            relay.stop();
        }
        self.link.set(Phase::Down);
        let daemon = self.stop_daemon();
        provider && daemon
    }
}
impl Drop for Host<'_> {
    fn drop(&mut self) {
        self.shutdown();
    }
}
