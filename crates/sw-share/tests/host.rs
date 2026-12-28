//! issue 414 W5：分享端狀態機。假 daemon、假 provider、假時鐘；閘道與本機轉接是真的 loopback socket。
//! 所有事件都由假時鐘推進時在 supervisor 執行緒內依序觸發，不靠實際等待決定先後。
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use sw_share::{
    host::{
        self, DaemonChild, DaemonState, Daemons, Device, End, Failure, Holder, Holders, Invitation, Parts, Plan, ProbeState,
        ProviderChild, ProviderState, Providers, Public, Screen, Status, Stop, Timer,
    },
    wire::{Client, ConnectionCode},
    Clock, Daemon, DaemonError,
};

type Event = Box<dyn FnOnce(&World) + Send>;
#[derive(Clone, Copy, PartialEq, Debug)]
enum Route {
    Good,
    /// 送出前失敗指定次數後恢復。
    NotSent(u32),
    Lost,
    Pending,
    WrongCom,
    Refused,
    Detached,
}
struct Inner {
    now: Duration,
    events: Vec<(Duration, Event)>,
    log: Vec<String>,
    /// 每次啟動一列；同時最多一個存活。
    alive: Vec<bool>,
    up: bool,
    busy: bool,
    /// daemon 的輸出是否已全部讀完。
    settled: bool,
    /// 占用者查詢的答案；`None` 為還沒有答案。
    holders: Option<Vec<Holder>>,
    /// 每次查詢一列：當時的 daemon pid。
    lookups: Vec<u32>,
    looking: bool,
    session: String,
    state: String,
    reason: Option<Failure>,
    console: Option<SocketAddr>,
    calls: Vec<String>,
    device: Device,
    chosen: Device,
    verify: Result<(), Failure>,
    start_provider: Result<(), Failure>,
    provider: ProviderState,
    origin: Option<SocketAddr>,
    route: Route,
    on_reply: Option<Event>,
    on_daemon_start: Option<Event>,
    on_daemon_stop: Option<Event>,
    on_provider_stop: Option<Event>,
    on_invite: Option<Event>,
    stop_confirms: bool,
    code: Option<String>,
    invitation: Option<Value>,
    client: Option<Client<TcpStream>>,
}
#[derive(Clone)]
struct World {
    inner: Arc<Mutex<Inner>>,
    stop: Stop,
    status: Status,
}
impl World {
    fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                now: Duration::ZERO,
                events: Vec::new(),
                log: Vec::new(),
                alive: Vec::new(),
                up: true,
                busy: false,
                settled: true,
                holders: Some(Vec::new()),
                lookups: Vec::new(),
                looking: false,
                session: "p:COM20".into(),
                state: "READY".into(),
                reason: None,
                console: Some(echo_console(b"")),
                calls: Vec::new(),
                device: Device::Same,
                chosen: Device::Same,
                verify: Ok(()),
                start_provider: Ok(()),
                provider: ProviderState::Ready("demo.trycloudflare.com".into()),
                origin: None,
                route: Route::Good,
                on_reply: None,
                on_daemon_start: None,
                on_daemon_stop: None,
                on_provider_stop: None,
                on_invite: None,
                stop_confirms: true,
                code: None,
                invitation: None,
                client: None,
            })),
            stop: Stop::default(),
            status: Status::default(),
        }
    }
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }
    fn at(&self, seconds: u64, event: impl FnOnce(&World) + Send + 'static) {
        self.lock().events.push((Duration::from_secs(seconds), Box::new(event)));
    }
    /// 公布後經過指定秒數再觸發。
    fn after_invite(&self, seconds: u64, event: impl FnOnce(&World) + Send + 'static) {
        self.lock().on_invite = Some(Box::new(move |w: &World| {
            let due = w.lock().now + Duration::from_secs(seconds);
            w.lock().events.push((due, Box::new(event)));
        }));
    }
    fn log(&self, line: impl Into<String>) {
        self.lock().log.push(line.into());
    }
    fn steps(&self) -> Vec<String> {
        self.lock().log.iter().filter(|l| !l.starts_with("progress:")).cloned().collect()
    }
    fn progress(&self) -> Vec<String> {
        self.lock().log.iter().filter_map(|l| l.strip_prefix("progress:")).map(str::to_string).collect()
    }
    fn kill_daemon(&self) {
        if let Some(alive) = self.lock().alive.last_mut() {
            *alive = false;
        }
    }
    fn run(&self, commands: bool) -> Result<End, Failure> {
        let plan = Plan { com: "COM20".into(), commands, profile: "op3-template".into() };
        host::run(&plan, Parts {
            daemons: Box::new(self.clone()),
            holders: Box::new(self.clone()),
            providers: Box::new(self.clone()),
            public: Box::new(Dialer(self.clone(), None)),
            timer: Arc::new(self.clone()),
            screen: Box::new(self.clone()),
            stop: self.stop.clone(),
            status: self.status.clone(),
        })
    }
    fn dial(&self, pin: &str) -> Result<Client<TcpStream>, ()> {
        let origin = self.lock().origin.ok_or(())?;
        let socket = TcpStream::connect(origin).map_err(|_| ())?;
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        socket.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
        Client::connect(socket, "demo.trycloudflare.com", pin)
    }
    /// 受邀者以印出的連線碼領取，連線留在 fixture 供後續事件使用。
    fn claim(&self) {
        let code = ConnectionCode::decode(self.lock().code.as_deref().unwrap()).unwrap();
        let mut client = self.dial(&code.server_cert_sha256).unwrap();
        let reply = client
            .call(json!({"method":"claim","params":{"share_id":code.share_id,"invite":code.invite,"resume_secret":"b".repeat(64)}}))
            .unwrap();
        assert_eq!(reply["ok"], true, "{reply}");
        self.lock().client = Some(client);
    }
    fn call(&self, method: &str, params: Value) -> Result<Value, ()> {
        let mut client = self.lock().client.take().unwrap();
        let reply = client.call(json!({"method":method,"params":params}));
        self.lock().client = Some(client);
        reply
    }
    fn list(&self) -> Result<Value, ()> {
        self.call("session.list", json!({}))
    }
    fn submit(&self) -> Result<Value, ()> {
        self.call("command.submit", json!({"selector":"COM20","cmd":"echo x","source":"agent"}))
    }
    fn console_url(&self) -> String {
        self.lock().invitation.as_ref().unwrap()["console_url"].as_str().unwrap().to_string()
    }
    /// 任何結束路徑都要做到：沒有存活的 daemon、provider 已停、閘道不再受理。
    fn assert_reclaimed(&self) {
        let inner = self.lock();
        assert!(inner.alive.iter().all(|a| !a), "仍有 daemon 存活：{:?}", inner.log);
        assert!(!inner.looking, "占用者查詢沒有停止：{:?}", inner.log);
        let count = |name: &str| inner.log.iter().filter(|l| *l == name).count();
        assert_eq!(count("provider.start"), count("provider.stop"), "{:?}", inner.log);
        if let Some(origin) = inner.origin {
            assert!(!stays_open(origin), "閘道仍在受理");
        }
    }
    fn assert_never_published(&self) {
        let inner = self.lock();
        assert!(inner.code.is_none(), "驗證前不得公布連線碼");
        assert!(inner.log.iter().all(|l| !l.contains("sw1:") && l != "invite"), "{:?}", inner.log);
    }
}
impl Clock for World {
    fn now(&self) -> Duration {
        self.lock().now
    }
}
impl Timer for World {
    fn unix_seconds(&self) -> u64 {
        1_700_000_000 + self.lock().now.as_secs()
    }
    fn wait(&self, d: Duration) {
        self.lock().now += d;
        loop {
            let due = {
                let mut inner = self.lock();
                let now = inner.now;
                assert!(now < Duration::from_secs(40_000), "狀態機沒有在上限內結束：{:?}", inner.log);
                inner.events.iter().position(|(at, _)| *at <= now).map(|i| inner.events.remove(i).1)
            };
            match due {
                Some(event) => event(self),
                None => break,
            }
        }
    }
}
struct Child(World, usize);
impl DaemonChild for Child {
    fn pid(&self) -> u32 {
        900 + self.1 as u32
    }
    fn state(&self) -> DaemonState {
        let inner = self.0.lock();
        match (inner.alive[self.1], inner.up) {
            (false, _) => DaemonState::Exited,
            (true, false) => DaemonState::Starting,
            (true, true) => DaemonState::Up,
        }
    }
    fn connect(&self) -> Result<Box<dyn Daemon>, DaemonError> {
        if self.state() != DaemonState::Up {
            return Err(DaemonError::Unavailable);
        }
        Ok(Box::new(Rpc(self.0.clone(), self.1)))
    }
    fn busy(&self) -> bool {
        self.0.lock().busy
    }
    fn settled(&self) -> bool {
        self.0.lock().settled
    }
    fn reason(&self) -> Option<Failure> {
        self.0.lock().reason.clone()
    }
    fn stop(&self) -> bool {
        self.0.log("daemon.stop");
        let hook = self.0.lock().on_daemon_stop.take();
        if let Some(hook) = hook {
            hook(&self.0);
        }
        let mut inner = self.0.lock();
        inner.alive[self.1] = false;
        inner.stop_confirms
    }
}
struct Rpc(World, usize);
impl Daemon for Rpc {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, DaemonError> {
        let mut inner = self.0.lock();
        if !inner.alive[self.1] {
            return Err(DaemonError::Unavailable);
        }
        if method != "session.list" {
            inner.calls.push(method.to_string());
        }
        Ok(match method {
            "session.list" => json!({"ok":true,"sessions":[
                {"session_id":"other:COM21","com":"COM21","state":"READY","platform":"shell","console_endpoint":"127.0.0.1:9"},
                {"session_id":inner.session,"com":"COM20","state":inner.state,"platform":"shell",
                 "console_endpoint":inner.console.map(|a| a.to_string())}]}),
            "command.submit" => {
                assert_eq!(params["selector"], inner.session.as_str());
                json!({"ok":true,"cmd_id":"ticket"})
            }
            _ => json!({"ok":false,"error_code":"INVALID_METHOD"}),
        })
    }
}
impl Daemons for World {
    fn start(&mut self) -> Result<Arc<dyn DaemonChild>, Failure> {
        self.log("daemon.start");
        let mut inner = self.lock();
        assert!(inner.alive.iter().all(|a| !a), "同時存在兩個 daemon");
        inner.alive.push(true);
        let index = inner.alive.len() - 1;
        let hook = inner.on_daemon_start.take();
        drop(inner);
        if let Some(hook) = hook {
            hook(self);
        }
        Ok(Arc::new(Child(self.clone(), index)))
    }
    fn chosen(&mut self) -> Device {
        self.lock().chosen
    }
    fn device(&mut self) -> Device {
        self.lock().device
    }
}
impl Holders for World {
    fn start(&mut self, daemon: u32) {
        let mut inner = self.lock();
        assert!(!inner.looking, "同時進行兩個查詢");
        inner.lookups.push(daemon);
        inner.looking = true;
    }
    fn poll(&mut self) -> Option<Vec<Holder>> {
        let inner = self.lock();
        assert!(inner.looking, "沒有進行中的查詢");
        inner.holders.clone()
    }
    fn stop(&mut self) {
        self.lock().looking = false;
    }
}
struct Tunnel(World);
impl ProviderChild for Tunnel {
    fn state(&mut self) -> ProviderState {
        self.0.lock().provider.clone()
    }
    fn stop(&mut self) -> bool {
        self.0.log("provider.stop");
        let hook = self.0.lock().on_provider_stop.take();
        if let Some(hook) = hook {
            hook(&self.0);
        }
        true
    }
}
impl Providers for World {
    fn verify(&mut self) -> Result<(), Failure> {
        self.log("provider.verify");
        self.lock().verify.clone()
    }
    fn start(&mut self, origin: SocketAddr) -> Result<Box<dyn ProviderChild>, Failure> {
        self.lock().start_provider.clone()?;
        self.log("provider.start");
        self.lock().origin = Some(origin);
        Ok(Box::new(Tunnel(self.clone())))
    }
}
struct Dialer(World, Option<(String, Value)>);
impl Public for Dialer {
    fn start(&mut self, host: &str, pin: &str, request: Value) {
        assert_eq!(host, "demo.trycloudflare.com");
        self.0.log("probe");
        self.1 = Some((pin.to_string(), request));
    }
    fn poll(&mut self) -> ProbeState {
        let route = self.0.lock().route;
        if route == Route::Pending {
            return ProbeState::Pending;
        }
        let (pin, request) = self.1.take().expect("沒有進行中的自測");
        if let Route::NotSent(n) = route {
            if n > 0 {
                self.0.lock().route = Route::NotSent(n - 1);
                return ProbeState::NotSent;
            }
        }
        let mut client = self.0.dial(&pin).unwrap();
        let mut reply = client.call(request).unwrap();
        match route {
            Route::Lost => return ProbeState::Lost,
            Route::WrongCom => reply["com"] = json!("COM21"),
            Route::Refused => reply = json!({"ok":false,"error_code":"SHARE_INVITE_INVALID"}),
            Route::Detached => reply["state"] = json!("DETACHED"),
            _ => {}
        }
        let hook = self.0.lock().on_reply.take();
        if let Some(hook) = hook {
            hook(&self.0);
        }
        ProbeState::Reply(reply)
    }
}
impl Screen for World {
    fn progress(&mut self, line: &str) {
        self.log(format!("progress:{line}"));
    }
    fn invite(&mut self, i: &Invitation) {
        self.log("invite");
        let hook = {
            let mut inner = self.lock();
            inner.code = Some(i.code.clone());
            inner.invitation = Some(json!({"com":i.com,"state":i.state,"command":i.command,"console_url":i.console_url,"expires_at":i.expires_at}));
            inner.on_invite.take()
        };
        if let Some(hook) = hook {
            hook(self);
        }
    }
}
/// 假的 daemon Telnet 端：先送出 banner，之後原樣回送。
/// 只看埠能否連線不夠：平行執行的其他測試可能已重用剛釋放的埠，因此確認對方是否以分享閘道的身分回應。
fn is_gateway(address: SocketAddr) -> bool {
    let upgrade = || -> std::io::Result<bool> {
        let mut socket = TcpStream::connect(address)?;
        socket.set_read_timeout(Some(Duration::from_secs(1)))?;
        socket.write_all(b"GET /v1/share HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n")?;
        let mut head = [0; 12];
        socket.read_exact(&mut head)?;
        Ok(&head == b"HTTP/1.1 101")
    };
    upgrade().unwrap_or(false)
}
/// 其他測試的閘道很快就會結束；沒有關閉的閘道會一直回應。
fn stays_open(address: SocketAddr) -> bool {
    (0..100).all(|_| {
        let open = is_gateway(address);
        if open {
            std::thread::sleep(Duration::from_millis(50));
        }
        open
    })
}
fn echo_console(banner: &'static [u8]) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut socket, _)) = listener.accept() {
            std::thread::spawn(move || {
                let _ = socket.write_all(banner);
                let mut buf = [0; 256];
                while let Ok(n) = socket.read(&mut buf) {
                    if n == 0 || socket.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    address
}
fn telnet(url: &str) -> TcpStream {
    let socket = TcpStream::connect(url.strip_prefix("telnet://").unwrap()).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    socket
}
fn read_exact(socket: &mut TcpStream, want: &[u8]) {
    let mut got = vec![0; want.len()];
    socket.read_exact(&mut got).unwrap();
    assert_eq!(got, want);
}

#[test]
fn public_self_probe_required_before_publish_startup_order_is_fixed() {
    let w = World::new();
    w.after_invite(1, |w| {
        w.claim();
        let reply = w.list().unwrap();
        assert_eq!(reply["sessions"][0]["com"], "COM20");
        assert_eq!(reply["sessions"][0]["capabilities"]["command"], true);
        assert_eq!(w.submit().unwrap()["ok"], true);
        w.stop.request();
    });
    assert_eq!(w.run(true), Ok(End::Stopped));
    assert_eq!(w.steps(), ["provider.verify", "daemon.start", "provider.start", "probe", "invite", "provider.stop", "daemon.stop"]);
    let invitation = w.lock().invitation.clone().unwrap();
    assert_eq!(invitation["com"], "COM20");
    assert_eq!(invitation["state"], "READY");
    assert_eq!(invitation["command"], true);
    let expires = invitation["expires_at"].as_u64().unwrap();
    assert!((1_700_000_300..1_700_000_310).contains(&expires), "{expires}");
    w.assert_reclaimed();
}
#[test]
fn public_self_probe_required_before_publish_every_probe_failure_reclaims() {
    for route in [Route::NotSent(u32::MAX), Route::Lost, Route::Pending, Route::WrongCom, Route::Refused, Route::Detached] {
        let w = World::new();
        w.lock().route = route;
        let failure = w.run(true).expect_err("驗證失敗不得當成成功");
        assert_eq!(failure.code, "SHARE_PROBE_FAILED", "{route:?}");
        w.assert_never_published();
        w.assert_reclaimed();
        if route == Route::Lost {
            assert_eq!(w.steps().iter().filter(|l| *l == "probe").count(), 1, "可能已送達的一次性秘密不得重送");
        }
    }
}
#[test]
fn public_self_probe_retries_only_before_secret_is_sent() {
    let w = World::new();
    w.lock().route = Route::NotSent(3);
    w.after_invite(0, |w| w.stop.request());
    assert_eq!(w.run(true), Ok(End::Stopped));
    assert_eq!(w.steps().iter().filter(|l| *l == "probe").count(), 4);
    w.assert_reclaimed();
}
#[test]
fn provider_failures_are_distinguishable_and_never_publish() {
    let bad = Failure::new("SHARE_INTEGRITY_FAILED", "摘要不符");
    let w = World::new();
    w.lock().verify = Err(bad.clone());
    assert_eq!(w.run(true), Err(bad));
    assert_eq!(w.steps(), ["provider.verify"], "相依未驗證前不得啟動 daemon 開 COM");
    let missing = Failure::new("SHARE_PROVIDER_UNAVAILABLE", "無法啟動");
    let w = World::new();
    w.lock().start_provider = Err(missing.clone());
    assert_eq!(w.run(true), Err(missing));
    w.assert_never_published();
    w.assert_reclaimed();
    for state in [ProviderState::Exited, ProviderState::Starting] {
        let w = World::new();
        w.lock().provider = state;
        assert_eq!(w.run(true).unwrap_err().code, "SHARE_PROVIDER_UNAVAILABLE");
        w.assert_never_published();
        w.assert_reclaimed();
    }
}
#[test]
fn busy_then_free_attaches_selected_only_waits_until_released() {
    let w = World::new();
    w.lock().busy = true;
    w.lock().state = "ATTACHING".into();
    w.at(7200, |w| {
        assert_eq!(w.status.get().phase, "waiting");
        let mut inner = w.lock();
        inner.busy = false;
        inner.state = "READY".into();
    });
    w.after_invite(0, |w| w.stop.request());
    assert_eq!(w.run(true), Ok(End::Stopped));
    let progress = w.progress();
    assert_eq!(progress.iter().filter(|l| l.contains("持有者未知")).count(), 1, "{progress:?}");
    assert!(progress.iter().all(|l| !l.contains("COM21")), "{progress:?}");
    assert_eq!(w.steps().iter().filter(|l| *l == "daemon.start").count(), 1);
}
/// 選定的 COM 一開始被占用，指定秒數後釋放。
fn occupied(holders: Option<Vec<Holder>>, free_at: u64) -> World {
    let w = World::new();
    {
        let mut inner = w.lock();
        inner.busy = true;
        inner.state = "ATTACHING".into();
        inner.holders = holders;
    }
    w.at(free_at, |w| {
        let mut inner = w.lock();
        inner.busy = false;
        inner.state = "READY".into();
    });
    w.after_invite(0, |w| w.stop.request());
    w
}
fn holder(name: &str, pid: u32) -> Holder {
    Holder { pid, name: name.into() }
}
fn told(w: &World) -> Vec<String> {
    w.progress().into_iter().filter(|l| l.contains("尚無法獨占")).collect()
}
/// 情況表〈占用者〉：有證據才指名，一次占用只說一次；沒有證據、查不完或查不到都是「持有者未知」。
#[test]
fn an_occupied_port_names_only_a_proven_holder_and_is_taken_over() {
    for (holders, wanted) in [
        (vec![holder("ttermpro.exe", 4242)], "持有者是 ttermpro.exe（pid 4242）。"),
        (vec![holder("ttermpro.exe", 4242), holder("putty.exe", 17)], "持有者是 ttermpro.exe（pid 4242）、putty.exe（pid 17）。"),
        // 檔名由別人決定：控制字元不得送到使用者的終端。
        (vec![holder("a\u{1b}[2J\r\nb.exe", 5)], "持有者是 a[2Jb.exe（pid 5）。"),
        (vec![], "持有者未知。"),
    ] {
        let w = occupied(Some(holders.clone()), 600);
        w.at(599, |w| assert_eq!(w.status.get().phase, "waiting"));
        assert_eq!(w.run(true), Ok(End::Stopped));
        let told = told(&w);
        assert_eq!(told.len(), 1, "{:?}", w.progress());
        assert!(told[0].starts_with("COM20 尚無法獨占，") && told[0].contains(wanted), "{told:?}");
        assert_eq!(told[0].contains("持有者未知"), holders.is_empty(), "{told:?}");
        assert_eq!(w.lock().lookups, [900], "只問一次，而且指明本次的 daemon 不算占用者");
        assert_eq!(w.steps().iter().filter(|l| *l == "daemon.start").count(), 1, "放開後由同一個 daemon 接手");
        w.assert_reclaimed();
    }
}
#[test]
fn a_holder_lookup_that_never_answers_does_not_hold_up_the_share() {
    let w = occupied(None, 600);
    w.at(4, |w| {
        assert_eq!(w.status.get().phase, "waiting", "還在查的時候就看得出正在等候");
        assert!(told(w).is_empty());
    });
    w.at(6, |w| {
        assert!(told(w)[0].contains("持有者未知"));
        assert!(!w.lock().looking, "逾時就放棄查詢");
    });
    assert_eq!(w.run(true), Ok(End::Stopped));
    assert_eq!(told(&w).len(), 1, "{:?}", w.progress());
    w.assert_reclaimed();
}
#[test]
fn a_port_released_before_the_answer_is_not_reported_as_occupied() {
    let w = occupied(None, 2);
    assert_eq!(w.run(true), Ok(End::Stopped));
    assert_eq!(w.lock().lookups.len(), 1, "對照：確實查過");
    assert!(told(&w).is_empty(), "{:?}", w.progress());
    w.assert_reclaimed();
}
#[test]
fn stopping_during_a_holder_lookup_abandons_it() {
    let w = occupied(None, 600);
    w.at(2, |w| {
        assert!(w.lock().looking);
        w.stop.request();
    });
    assert_eq!(w.run(true), Ok(End::Cancelled));
    w.assert_reclaimed();
}
/// 認不出身分的埠不能等候接手，daemon 很快就結束；仍要先說出占用者，再回報原因。
#[test]
fn a_daemon_that_gives_up_on_a_busy_port_still_gets_its_holder_named() {
    for (answer_at, wanted) in [(3, "持有者是 ttermpro.exe（pid 4242）"), (60, "持有者未知")] {
        let w = occupied(None, 600);
        w.lock().reason = Some(Failure::new("SHARE_DAEMON_DOWN", "請先關閉占用的程式"));
        w.at(1, World::kill_daemon);
        w.at(answer_at, |w| w.lock().holders = Some(vec![holder("ttermpro.exe", 4242)]));
        assert_eq!(w.run(true).unwrap_err().message, "請先關閉占用的程式");
        let told = told(&w);
        assert_eq!(told.len(), 1, "{:?}", w.progress());
        assert!(told[0].contains(wanted), "{told:?}");
        assert!(w.lock().now < Duration::from_secs(8), "查詢有期限");
        w.assert_reclaimed();
    }
}
/// daemon 在 supervisor 第一次看它之前就結束；`busy` 與 `settled` 是當時讀到的占用通知與輸出是否讀完。
fn gone_at_once(busy: bool, settled: bool) -> World {
    let w = World::new();
    {
        let mut inner = w.lock();
        (inner.busy, inner.settled) = (busy, settled);
        inner.holders = Some(vec![holder("ttermpro.exe", 4242)]);
        inner.reason = Some(Failure::new("SHARE_DAEMON_DOWN", "請先關閉占用的程式"));
        inner.on_daemon_start = Some(Box::new(World::kill_daemon));
    }
    w
}
/// 占用通知與結束都落在兩次輪詢之間；讀取輸出的執行緒也可能比行程結束晚一步。
#[test]
fn a_daemon_gone_before_the_next_poll_still_gets_its_holder_named() {
    for late in [false, true] {
        let w = gone_at_once(!late, !late);
        w.at(1, |w| {
            let mut inner = w.lock();
            (inner.busy, inner.settled) = (true, true);
        });
        assert_eq!(w.run(true).unwrap_err().message, "請先關閉占用的程式");
        assert_eq!(w.lock().lookups, [900], "通知晚到={late}：恰好查一次");
        let told = told(&w);
        assert_eq!(told.len(), 1, "{:?}", w.progress());
        assert!(told[0].contains("持有者是 ttermpro.exe（pid 4242）"), "{told:?}");
        w.assert_reclaimed();
    }
}
/// 沒有占用通知就不查也不提；輸出一直讀不完時，等待有期限。
#[test]
fn a_daemon_gone_for_another_reason_is_reported_without_a_holder_lookup() {
    for settled in [true, false] {
        let w = gone_at_once(false, settled);
        assert_eq!(w.run(true).unwrap_err().message, "請先關閉占用的程式");
        assert!(w.lock().lookups.is_empty() && told(&w).is_empty(), "{:?}", w.progress());
        assert!(w.lock().now < Duration::from_secs(5), "輸出讀完={settled}：{:?}", w.lock().now);
        w.assert_reclaimed();
    }
}
#[test]
fn a_port_taken_while_rebuilding_is_looked_up_again() {
    let w = World::new();
    w.after_invite(1, |w| {
        {
            let mut inner = w.lock();
            inner.busy = true;
            inner.state = "ATTACHING".into();
            inner.holders = Some(vec![holder("ttermpro.exe", 4242)]);
        }
        w.kill_daemon();
        let now = w.lock().now;
        w.lock().events.push((now + Duration::from_secs(10), Box::new(|w: &World| {
            assert!(told(w)[0].contains("ttermpro.exe（pid 4242）"), "{:?}", w.progress());
            assert_eq!(w.lock().lookups, [901], "以重建後的 daemon 為準");
            let mut inner = w.lock();
            inner.busy = false;
            inner.state = "READY".into();
        })));
        w.lock().events.push((now + Duration::from_secs(20), Box::new(|w: &World| {
            assert_eq!(w.status.get().phase, "sharing");
            w.stop.request();
        })));
    });
    assert_eq!(w.run(true), Ok(End::Stopped));
    w.assert_reclaimed();
}
#[test]
fn board_swapped_after_selection_is_never_opened_or_published() {
    // 啟動之前就已不同：連隔離 daemon 都不啟動，不會開埠。
    let w = World::new();
    w.lock().chosen = Device::Unproven;
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_DEVICE_EXCLUDED");
    assert!(w.lock().alive.is_empty(), "已知換板時不得啟動 daemon");
    w.assert_never_published();
    // 啟動途中才換：立即釋放，不啟動隧道。
    let w = World::new();
    w.lock().on_daemon_start = Some(Box::new(|w: &World| w.lock().chosen = Device::Unproven));
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_DEVICE_EXCLUDED");
    assert!(!w.steps().contains(&"provider.start".to_string()));
    w.assert_never_published();
    w.assert_reclaimed();
}
#[test]
fn daemon_failures_before_ready_keep_their_reason() {
    let excluded = Failure::new("SHARE_DEVICE_EXCLUDED", "命中排除規則");
    let w = World::new();
    w.lock().up = false;
    w.lock().reason = Some(excluded.clone());
    w.at(1, World::kill_daemon);
    assert_eq!(w.run(true), Err(excluded));
    w.assert_never_published();
    w.assert_reclaimed();
    // 一直不回報 endpoint，或已回報但始終接不上，都有期限。
    for (up, state) in [(false, "READY"), (true, "DETACHED")] {
        let w = World::new();
        w.lock().up = up;
        w.lock().state = state.into();
        assert_eq!(w.run(true).unwrap_err().code, "SHARE_DAEMON_DOWN");
        assert!(!w.steps().contains(&"provider.start".to_string()));
        w.assert_reclaimed();
    }
}
#[test]
fn pick_com_cancel_opens_nothing_stop_during_startup_reclaims_every_stage() {
    // 停止要求落在每個等待點；驗證與公布之間的空檔由回覆當下觸發。
    for stage in ["before", "starting", "busy", "provider", "probe", "between"] {
        let w = World::new();
        match stage {
            "before" => w.stop.request(),
            "starting" => w.lock().up = false,
            "busy" => {
                w.lock().busy = true;
                w.lock().state = "ATTACHING".into();
            }
            "provider" => w.lock().provider = ProviderState::Starting,
            "probe" => w.lock().route = Route::Pending,
            _ => w.lock().on_reply = Some(Box::new(|w| w.stop.request())),
        }
        w.at(5, |w| w.stop.request());
        assert_eq!(w.run(true), Ok(End::Cancelled), "{stage}");
        w.assert_never_published();
        w.assert_reclaimed();
        if stage == "before" {
            assert!(!w.steps().contains(&"daemon.start".to_string()), "取消後不得開 COM");
        }
    }
}
#[test]
fn exit_between_probe_and_publish_never_publishes() {
    let w = World::new();
    w.lock().on_reply = Some(Box::new(World::kill_daemon));
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_DAEMON_DOWN");
    w.assert_never_published();
    w.assert_reclaimed();
    let w = World::new();
    w.lock().on_reply = Some(Box::new(|w| w.lock().provider = ProviderState::Exited));
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_PROVIDER_UNAVAILABLE");
    w.assert_never_published();
    w.assert_reclaimed();
    // 本機 console 不可用也不算就緒。
    let w = World::new();
    w.lock().console = None;
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_PROBE_FAILED");
    w.assert_never_published();
    w.assert_reclaimed();
}
#[test]
fn stop_revokes_live_and_resuming_peers_before_com_is_released() {
    let w = World::new();
    w.after_invite(1, |w| {
        w.claim();
        assert_eq!(w.submit().unwrap()["ok"], true);
        let origin = w.lock().origin.unwrap();
        assert!(is_gateway(origin), "對照：分享期間必須辨識得出閘道");
        let check = |w: &World| {
            // provider 與 daemon 收到停止之前，已認證的連線就已失效，且不再派送。
            assert!(w.lock().alive.iter().any(|a| *a), "COM 不得早於撤權釋放");
            let before = w.lock().calls.len();
            if let Ok(reply) = w.submit() {
                assert_eq!(reply["error_code"], "SHARE_ENDED");
            }
            assert_eq!(w.lock().calls.len(), before);
        };
        w.lock().on_provider_stop = Some(Box::new(check));
        w.lock().on_daemon_stop = Some(Box::new(check));
        w.stop.request();
    });
    assert_eq!(w.run(true), Ok(End::Stopped));
    assert_eq!(&w.steps()[5..], ["provider.stop", "daemon.stop"]);
    w.assert_reclaimed();
}
#[test]
fn stop_that_cannot_confirm_daemon_exit_is_not_reported_as_clean() {
    let w = World::new();
    w.lock().stop_confirms = false;
    w.after_invite(0, |w| w.stop.request());
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_CLEANUP_PENDING");
}
#[test]
fn provider_exit_revokes_remote_but_keeps_local_console() {
    let w = World::new();
    w.lock().console = Some(echo_console(b"board"));
    w.after_invite(1, |w| {
        w.claim();
        assert!(w.status.get().remote);
        w.lock().provider = ProviderState::Exited;
        let due = w.lock().now + Duration::from_secs(5);
        w.lock().events.push((due, Box::new(|w: &World| {
            let status = w.status.get();
            assert!(!status.remote, "provider 已退出，不得顯示仍可遠端連線");
            let calls = w.lock().calls.len();
            if let Ok(reply) = w.submit() {
                assert_eq!(reply["ok"], false);
            }
            assert_eq!(w.lock().calls.len(), calls);
            let mut console = telnet(&w.console_url());
            read_exact(&mut console, b"board");
            console.write_all(b"\xff\xfb\x01x").unwrap();
            read_exact(&mut console, b"\xff\xfb\x01x");
            assert!(w.lock().alive[0], "本機 console 仍需要 daemon");
            w.stop.request();
        })));
    });
    assert_eq!(w.run(true), Ok(End::Stopped));
    assert!(w.progress().iter().any(|l| l.contains("重新分享")), "{:?}", w.progress());
    w.assert_reclaimed();
}
#[test]
fn daemon_rebuild_keeps_console_url_and_remote_claim() {
    let w = World::new();
    w.lock().console = Some(echo_console(b"first"));
    w.after_invite(1, |w| {
        w.claim();
        let url = w.console_url();
        read_exact(&mut telnet(&url), b"first");
        w.lock().device = Device::Missing;
        w.kill_daemon();
        let now = w.lock().now;
        w.lock().events.push((now + Duration::from_secs(20), Box::new(|w: &World| {
            // 重建期間沒有退出結論：遠端不得收到終止證據，本機連線立即關閉、不緩存按鍵。
            assert_eq!(w.list().unwrap()["error_code"], "SESSION_RECOVERING");
            assert_eq!(w.submit().unwrap()["error_code"], "SESSION_RECOVERING");
            let mut console = telnet(&w.console_url());
            let _ = console.write_all(b"typed while down");
            assert!(matches!(console.read(&mut [0; 8]), Ok(0) | Err(_)));
            assert_eq!(w.lock().alive.len(), 1, "裝置回來之前不得開埠");
            let mut inner = w.lock();
            inner.console = Some(echo_console(b"second"));
            inner.device = Device::Same;
        })));
        w.lock().events.push((now + Duration::from_secs(40), Box::new(move |w: &World| {
            assert_eq!(w.lock().alive, [false, true]);
            assert_eq!(w.console_url(), url);
            read_exact(&mut telnet(&url), b"second");
            assert_eq!(w.list().unwrap()["ok"], true, "同一條已認證連線應沿用");
            assert_eq!(w.submit().unwrap()["ok"], true);
            w.stop.request();
        })));
    });
    assert_eq!(w.run(true), Ok(End::Stopped));
    w.assert_reclaimed();
}
#[test]
fn unproven_device_ends_share_with_daemon_down_evidence() {
    let w = World::new();
    w.after_invite(1, |w| {
        w.claim();
        w.lock().device = Device::Unproven;
        w.kill_daemon();
        let due = w.lock().now + Duration::from_secs(5);
        w.lock().events.push((due, Box::new(|w: &World| {
            assert_eq!(w.list().unwrap()["error_code"], "SHARE_DAEMON_DOWN");
            assert_eq!(w.status.get().phase, "daemon_down");
        })));
    });
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_DAEMON_DOWN");
    assert_eq!(w.lock().alive.len(), 1, "無法證明是同一裝置時不得再開埠");
    w.assert_reclaimed();
}
#[test]
fn rebuild_is_bounded_when_device_never_returns_or_daemon_keeps_exiting() {
    let w = World::new();
    w.after_invite(1, |w| {
        w.lock().device = Device::Missing;
        w.kill_daemon();
    });
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_DAEMON_DOWN");
    assert_eq!(w.lock().alive.len(), 1);
    w.assert_reclaimed();
    let w = World::new();
    fn again(w: &World) {
        w.kill_daemon();
        let due = w.lock().now + Duration::from_secs(1);
        w.lock().events.push((due, Box::new(again)));
    }
    w.after_invite(1, again);
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_DAEMON_DOWN");
    assert!(w.lock().alive.len() <= 5, "反覆退出必須停下：{}", w.lock().alive.len());
    w.assert_reclaimed();
}
#[test]
fn rebuilt_daemon_with_another_session_is_not_adopted() {
    let w = World::new();
    w.after_invite(1, |w| {
        w.claim();
        w.lock().session = "q:COM20".into();
        w.kill_daemon();
        let due = w.lock().now + Duration::from_secs(5);
        w.lock().events.push((due, Box::new(|w: &World| {
            assert_ne!(w.submit().unwrap()["ok"], true);
            assert!(w.lock().calls.is_empty());
            assert_eq!(w.lock().alive, [false, false], "不採用的 daemon 必須立即釋放 COM");
        })));
    });
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_DAEMON_DOWN");
    assert_eq!(w.lock().alive.len(), 2, "應先重建一次，再因 session 不符而拒絕");
    w.assert_reclaimed();
}
#[test]
fn board_swapped_while_rebuilding_receives_no_remote_dispatch() {
    let w = World::new();
    w.after_invite(1, |w| {
        w.claim();
        // 啟動前核對時還是原板，daemon 開埠期間換成另一塊。
        w.lock().on_daemon_start = Some(Box::new(|w: &World| w.lock().device = Device::Unproven));
        w.kill_daemon();
        let due = w.lock().now + Duration::from_secs(5);
        w.lock().events.push((due, Box::new(|w: &World| {
            assert_eq!(w.submit().unwrap()["ok"], false);
            assert!(w.lock().calls.is_empty(), "未再次核對身分的板子不得收到遠端命令");
            assert_eq!(w.lock().alive, [false, false], "不採用的 daemon 必須立即釋放 COM");
        })));
    });
    assert_eq!(w.run(true).unwrap_err().code, "SHARE_DAEMON_DOWN");
    w.assert_reclaimed();
}
#[test]
fn stop_and_provider_exit_are_noticed_while_rebuilding() {
    for busy in [false, true] {
        let w = World::new();
        w.after_invite(1, move |w| {
            w.claim();
            if busy {
                // 裝置已回來但被其他程式占用，重新接手沒有期限。
                w.lock().busy = true;
                w.lock().state = "ATTACHING".into();
            } else {
                w.lock().device = Device::Missing;
            }
            w.kill_daemon();
            let now = w.lock().now;
            w.lock().events.push((now + Duration::from_secs(10), Box::new(|w: &World| {
                w.lock().provider = ProviderState::Exited;
            })));
            w.lock().events.push((now + Duration::from_secs(20), Box::new(|w: &World| {
                assert!(!w.status.get().remote, "重建期間也要察覺 provider 已退出");
                w.stop.request();
            })));
        });
        assert_eq!(w.run(true), Ok(End::Stopped), "busy={busy}");
        w.assert_reclaimed();
    }
}
#[test]
fn whole_share_expires_after_eight_hours_and_reclaims() {
    for exited in [false, true] {
        let w = World::new();
        w.after_invite(1, move |w| {
            if exited {
                w.lock().provider = ProviderState::Exited;
            }
        });
        assert_eq!(w.run(true), Ok(End::Expired));
        let now = w.lock().now;
        assert!((28800..28830).contains(&now.as_secs()), "{now:?}");
        w.assert_reclaimed();
    }
}
#[test]
fn console_only_rejects_submit_even_after_quiet() {
    let w = World::new();
    w.lock().state = "ATTACHED".into();
    w.after_invite(1, |w| {
        w.claim();
        assert_eq!(w.lock().invitation.as_ref().unwrap()["command"], false);
        // 靜默後 passthrough 會變成 READY，仍不得因此開放遠端命令。
        w.lock().state = "READY".into();
        assert_eq!(w.submit().unwrap()["error_code"], "SHARE_FORBIDDEN");
        assert!(w.lock().calls.is_empty());
        let mut console = telnet(&w.console_url());
        console.write_all(b"local").unwrap();
        read_exact(&mut console, b"local");
        w.stop.request();
    });
    assert_eq!(w.run(false), Ok(End::Stopped));
    w.assert_reclaimed();
}
#[test]
fn progress_and_status_never_contain_credentials() {
    let w = World::new();
    w.after_invite(1, |w| {
        w.claim();
        let code = w.lock().code.clone().unwrap();
        let decoded = ConnectionCode::decode(&code).unwrap();
        let text = format!("{:?}{:?}", w.lock().log, w.status.get());
        for secret in [code.as_str(), &decoded.invite, &"b".repeat(64), &decoded.share_id, "trycloudflare.com"] {
            assert!(!text.contains(secret), "{text}");
        }
        w.stop.request();
    });
    assert_eq!(w.run(true), Ok(End::Stopped));
}
