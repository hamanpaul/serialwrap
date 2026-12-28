//! 情況表 S7～S14；假 daemon 的紀錄即派送邊界，完全不開 UART。
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use sw_share::{Clock, Credentials, Daemon, DaemonError, Gateway};

#[derive(Default)]
struct FakeClock(AtomicU64);
impl Clock for FakeClock {
    fn now(&self) -> Duration {
        Duration::from_secs(self.0.load(Ordering::SeqCst))
    }
}
struct FakeDaemon {
    clock: Arc<FakeClock>,
    advance: Arc<AtomicU64>,
    overrides: Arc<Mutex<std::collections::HashMap<String, Result<Value, DaemonError>>>>,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    ready: Arc<Mutex<bool>>,
}
impl Daemon for FakeDaemon {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, DaemonError> {
        self.calls.lock().unwrap().push((method.into(), params));
        if matches!(method, "session.list" | "command.get") {
            self.clock.0.fetch_add(self.advance.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        if let Some(reply) = self.overrides.lock().unwrap().get(method) {
            return reply.clone();
        }
        Ok(match method {
            "session.list" => {
                json!({"ok":true,"sessions":[{"session_id":"private-id","com":"COM20","state":if *self.ready.lock().unwrap() {"READY"} else {"ATTACHED"},"platform":"shell","device_by_id":"private-path","env":"private-env"},{"session_id":"foreign","com":"COM21","state":"READY"}]})
            }
            "command.submit" => json!({"ok":true,"cmd_id":"own-ticket","private":"private-env"}),
            "command.get" => {
                json!({"ok":true,"command":{"cmd_id":"own-ticket","status":"COMPLETED","output":"marker","private":"private-path"}})
            }
            _ => panic!("不得派送不明方法"),
        })
    }
}
struct Rig {
    g: Arc<Gateway>,
    c: Credentials,
    clock: Arc<FakeClock>,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    ready: Arc<Mutex<bool>>,
    advance: Arc<AtomicU64>,
    overrides: Arc<Mutex<std::collections::HashMap<String, Result<Value, DaemonError>>>>,
}
impl Rig {
    fn new(profile: bool) -> Self {
        let clock = Arc::new(FakeClock::default());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let ready = Arc::new(Mutex::new(true));
        let advance = Arc::new(AtomicU64::new(0));
        let overrides = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let (g, c) = Gateway::new(
            Box::new(FakeDaemon {
                clock: clock.clone(),
                advance: advance.clone(),
                overrides: overrides.clone(),
                calls: calls.clone(),
                ready: ready.clone(),
            }),
            clock.clone(),
            "COM20",
            "private-id",
            profile,
        );
        Self {
            g,
            c,
            clock,
            calls,
            ready,
            advance,
            overrides,
        }
    }
    fn send(&self, peer: u64, v: Value) -> Value {
        self.g.handle(peer, &serde_json::to_vec(&v).unwrap())
    }
    fn probe(&self) -> Value {
        self.send(
            99,
            json!({"method":"probe","params":{"share_id":self.c.share_id,"secret":self.c.probe}}),
        )
    }
    fn publish(&self) {
        assert_eq!(self.probe()["ok"], true);
        assert!(self
            .g
            .publish("demo.trycloudflare.com", &"a".repeat(64), 12345)
            .unwrap()
            .starts_with("sw1:"));
    }
    fn claim(&self, peer: u64) -> Value {
        self.send(peer,json!({"method":"claim","params":{"share_id":self.c.share_id,"invite":self.c.invite,"resume_secret":"b".repeat(64)}}))
    }
    fn resume(&self, peer: u64) -> Value {
        self.send(peer,json!({"method":"resume","params":{"share_id":self.c.share_id,"resume_secret":"b".repeat(64)}}))
    }
    fn submit(&self, peer: u64) -> Value {
        self.send(peer,json!({"method":"command.submit","params":{"selector":"COM20","cmd":"echo marker","source":"agent:diag","mode":"line","priority":10,"timeout_s":10.0}}))
    }
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}
#[test]
fn self_probe_preserves_single_atomic_claim() {
    let r = Rig::new(true);
    assert!(r
        .g
        .publish("demo.trycloudflare.com", &"a".repeat(64), 0)
        .is_err());
    r.publish();
    assert_eq!(r.probe()["error_code"], "SHARE_INVITE_INVALID");
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut threads = Vec::new();
    for peer in [1, 2] {
        let g = r.g.clone();
        let c = json!({"method":"claim","params":{"share_id":r.c.share_id,"invite":r.c.invite,"resume_secret":"b".repeat(64)}});
        let b = barrier.clone();
        threads.push(std::thread::spawn(move || {
            b.wait();
            g.handle(peer, &serde_json::to_vec(&c).unwrap())
        }));
    }
    barrier.wait();
    assert_eq!(
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|v| v["ok"] == true)
            .count(),
        1
    );
}
#[test]
fn invite_deadline_is_exclusive() {
    for elapsed in [299, 300, 301] {
        let r = Rig::new(true);
        r.publish();
        r.clock.0.store(elapsed, Ordering::SeqCst);
        assert_eq!(r.claim(1)["ok"], elapsed < 300);
    }
}
#[test]
fn used_invite_and_url_only_have_no_authority() {
    let r = Rig::new(true);
    r.publish();
    let n = r.count();
    assert_eq!(r.submit(1)["error_code"], "SHARE_INVITE_INVALID");
    assert_eq!(r.count(), n);
    assert_eq!(r.claim(1)["ok"], true);
    assert_eq!(r.claim(2)["error_code"], "SHARE_INVITE_INVALID");
    assert_eq!(r.submit(2)["error_code"], "SHARE_INVITE_INVALID");
    assert_eq!(r.count(), n);
}
#[test]
fn gateway_denies_cross_target_file_and_foreign_ticket() {
    let r = Rig::new(true);
    r.publish();
    assert_eq!(r.claim(1)["ok"], true);
    let n = r.count();
    for v in [
        json!({"method":"file.push","params":{}}),
        json!({"method":"result.tail","params":{}}),
        json!({"method":"Session.list","params":{}}),
        json!({"method":"session.list","params":{"selector":"COM21"}}),
        json!({"method":"command.get","params":{"cmd_id":"foreign"}}),
        json!({"method":"command.submit","params":{"selector":"COM21","cmd":"x","source":"agent:diag"}}),
        json!({"method":"command.submit","params":{"selector":"COM20","cmd":"x","source":"agent:diag","com":"COM21"}}),
    ] {
        assert_eq!(r.send(1, v)["error_code"], "SHARE_FORBIDDEN");
        assert_eq!(r.count(), n);
    }
    for raw in [
        r#"{"method":"session.list","method":"command.submit","params":{}}"#,
        r#"{"method":"session.list","params":{},"params":{}}"#,
        r#"{"method":"command.submit","params":{"selector":"COM20","selector":"COM21","cmd":"x","source":"agent:d"}}"#,
    ] {
        assert_eq!(
            r.g.handle(1, raw.as_bytes())["error_code"],
            "SHARE_FORBIDDEN"
        );
        assert_eq!(r.count(), n);
    }
    assert_eq!(
        r.g.handle(1, &vec![b' '; 9000])["error_code"],
        "SHARE_FORBIDDEN"
    );
    assert_eq!(r.count(), n);
}
#[test]
fn console_only_rejects_submit_even_after_quiet() {
    for profile in [false, true] {
        let r = Rig::new(profile);
        r.publish();
        r.claim(1);
        if profile {
            *r.ready.lock().unwrap() = false;
        }
        let n = r.count();
        assert_eq!(r.submit(1)["error_code"], "SHARE_FORBIDDEN");
        assert!(r.calls.lock().unwrap()[n..]
            .iter()
            .all(|c| c.0 != "command.submit"));
    }
}
#[test]
fn stop_revokes_live_and_resuming_peers() {
    let r = Rig::new(true);
    r.publish();
    r.claim(1);
    assert_eq!(r.resume(2)["ok"], true);
    let n = r.count();
    assert_eq!(r.submit(1)["error_code"], "SHARE_INVITE_INVALID");
    assert_eq!(r.count(), n);
    r.g.revoke();
    for peer in [1, 2, 3] {
        assert_eq!(r.submit(peer)["error_code"], "SHARE_INVITE_INVALID");
        assert_eq!(r.resume(peer)["error_code"], "SHARE_INVITE_INVALID");
        assert_eq!(r.claim(peer)["error_code"], "SHARE_INVITE_INVALID");
    }
    assert_eq!(r.count(), n);
}
#[test]
fn network_recovers_with_same_alias_and_console_url() {
    let r = Rig::new(true);
    r.publish();
    r.claim(1);
    assert_eq!(r.submit(1)["ok"], true);
    assert_eq!(r.resume(2)["ok"], true);
    let reply = r.send(
        2,
        json!({"method":"command.get","params":{"cmd_id":"own-ticket"}}),
    );
    assert_eq!(reply["command"]["output"], "marker");
    assert!(!reply.to_string().contains("private-path"));
    let calls = r.calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|c| c.0 == "command.submit").count(), 1);
    let params = &calls.iter().find(|c| c.0 == "command.submit").unwrap().1;
    assert_eq!(params["selector"], "private-id");
    assert_eq!(params["priority"], 10);
}
#[test]
fn share_secrets_never_reach_daemon_or_failure_messages() {
    let r = Rig::new(true);
    r.publish();
    r.claim(1);
    r.submit(1);
    let state = r.send(1, json!({"method":"session.list","params":{}}));
    assert!(!state.to_string().contains("private-"));
    assert_eq!(state["sessions"].as_array().unwrap().len(), 1);
    let wrong=r.send(2,json!({"method":"claim","params":{"share_id":r.c.share_id,"invite":"wrong","resume_secret":"b".repeat(64)}}));
    r.g.revoke();
    assert_eq!(wrong, r.claim(3));
    let text = format!("{} {:?}", wrong, r.calls.lock().unwrap());
    for secret in [&r.c.invite, &r.c.probe, &"b".repeat(64)] {
        assert!(!text.contains(secret));
    }
    let r = Rig::new(true);
    r.publish();
    r.claim(1);
    let n = r.count();
    for secret in [&r.c.invite, &r.c.probe, &"b".repeat(64)] {
        for field in ["cmd", "source"] {
            let mut params = json!({"selector":"COM20","cmd":"echo x","source":"agent:diag"});
            params[field] = json!(if field == "source" {
                format!("agent:{secret}")
            } else {
                format!("echo {secret}")
            });
            assert_eq!(
                r.send(1, json!({"method":"command.submit","params":params}))["error_code"],
                "SHARE_FORBIDDEN"
            );
            assert_eq!(r.count(), n);
        }
    }
}

#[test]
fn gateway_denies_cross_target_file_and_foreign_ticket_projects_bounded_reply() {
    struct Output {
        secret: Arc<Mutex<String>>,
    }
    impl Daemon for Output {
        fn call(&mut self, method: &str, _: Value) -> Result<Value, DaemonError> {
            if method == "command.get" && *self.secret.lock().unwrap() == "oversized" {
                return Err(DaemonError::ReplyTooLarge);
            }
            Ok(match method {
                "session.list" => {
                    json!({"ok":true,"sessions":[{"session_id":"s","com":"COM20","state":"READY","platform":"shell"}]})
                }
                "command.submit" => json!({"ok":true,"cmd_id":"t"}),
                "command.get" => {
                    json!({"ok":true,"command":{"cmd_id":"t","status":"done","stdout":format!("{}{}",self.secret.lock().unwrap(),"漢".repeat(7000)),"stdout_path":"private-path","meta":{"env":"private-env"}}})
                }
                _ => panic!("不得派送不明方法"),
            })
        }
    }
    let secret = Arc::new(Mutex::new(String::new()));
    let (g, c) = Gateway::new(
        Box::new(Output {
            secret: secret.clone(),
        }),
        Arc::new(FakeClock::default()),
        "COM20",
        "s",
        true,
    );
    let send = |v: Value| g.handle(1, &serde_json::to_vec(&v).unwrap());
    send(json!({"method":"probe","params":{"share_id":c.share_id,"secret":c.probe}}));
    g.publish("demo.trycloudflare.com", &"a".repeat(64), 0)
        .unwrap();
    send(
        json!({"method":"claim","params":{"share_id":c.share_id,"invite":c.invite,"resume_secret":"b".repeat(64)}}),
    );
    send(
        json!({"method":"command.submit","params":{"selector":"COM20","cmd":"x","source":"agent:cli"}}),
    );
    let get = json!({"method":"command.get","params":{"cmd_id":"t"}});
    let reply = send(get.clone());
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["truncated"], true);
    let stdout = reply["command"]["stdout"].as_str().unwrap();
    assert_eq!(stdout.len(), 15999);
    assert_eq!(stdout, "漢".repeat(5333));
    assert!(reply.to_string().len() <= 65536);
    assert!(!reply.to_string().contains("private-"));
    for token in [&c.invite, &c.probe, &"b".repeat(64)] {
        *secret.lock().unwrap() = token.clone();
        assert_eq!(
            send(get.clone()),
            json!({"ok":false,"error_code":"SHARE_FORBIDDEN"})
        );
    }
    *secret.lock().unwrap() = "oversized".into();
    assert_eq!(
        send(get),
        json!({"ok":false,"error_code":"SHARE_FORBIDDEN","truncated":true})
    );
}

#[test]
fn gateway_denies_cross_target_file_and_foreign_ticket_input_boundaries() {
    let r = Rig::new(true);
    r.publish();
    r.claim(1);
    let n = r.count();
    for params in [
        json!({"selector":"com20","cmd":"x","source":"agent:cli"}),
        json!({"selector":"COM20","cmd":"x\ny","source":"agent:cli"}),
        json!({"selector":"COM20","cmd":"x\u{7f}","source":"agent:cli"}),
        json!({"selector":"COM20","cmd":"x","source":"human:cli"}),
        json!({"selector":"COM20","cmd":"x","source":"agent:"}),
        json!({"selector":"COM20","cmd":"x","source":"agent:cli","mode":"background"}),
        json!({"selector":"COM20","cmd":"x","source":"agent:cli","priority":true}),
        json!({"selector":"COM20","cmd":"x","source":"agent:cli","priority":11}),
        json!({"selector":"COM20","cmd":"x","source":"agent:cli","timeout_s":0.99}),
        json!({"selector":"COM20","cmd":"x","source":"agent:cli","timeout_s":60.01}),
        json!({"selector":"COM20","cmd":"漢".repeat(1400),"source":"agent:cli"}),
        json!({"selector":"COM20","cmd":"x","source":"agent:cli","alias":"other"}),
        json!({"selector":"COM20","cmd":"x","source":"agent:cli","completion_regex":".*"}),
    ] {
        assert_eq!(
            r.send(1, json!({"method":"command.submit","params":params}))["error_code"],
            "SHARE_FORBIDDEN"
        );
        assert_eq!(r.count(), n);
    }
    for raw in [
        b"[]".as_slice(),
        b"null",
        b"{\"method\":\"session.list\"}",
        b"{\"method\":\"session.list\",\"params\":{},\"id\":1}",
        b"\xff",
    ] {
        assert_eq!(r.g.handle(1, raw)["error_code"], "SHARE_FORBIDDEN");
        assert_eq!(r.count(), n);
    }
}
#[test]
fn stop_revokes_live_and_resuming_peers_at_eight_hours() {
    let r = Rig::new(true);
    r.publish();
    r.claim(1);
    r.clock.0.store(28799, Ordering::SeqCst);
    assert_eq!(r.resume(2)["ok"], true);
    let n = r.count();
    r.clock.0.store(28800, Ordering::SeqCst);
    assert_eq!(r.submit(2)["error_code"], "SHARE_INVITE_INVALID");
    assert_eq!(r.resume(3)["error_code"], "SHARE_INVITE_INVALID");
    assert_eq!(r.count(), n);
}
#[test]
fn lost_submit_reply_never_replays_tx() {
    struct Lost(Arc<AtomicU64>);
    impl Daemon for Lost {
        fn call(&mut self, m: &str, _: Value) -> Result<Value, DaemonError> {
            match m {
                "session.list" => Ok(
                    json!({"ok":true,"sessions":[{"session_id":"s","com":"COM20","state":"READY","platform":"shell"}]}),
                ),
                "command.submit" => {
                    self.0.fetch_add(1, Ordering::SeqCst);
                    Err(DaemonError::Unavailable)
                }
                _ => panic!("未知命令不得派送"),
            }
        }
    }
    let tx = Arc::new(AtomicU64::new(0));
    let (g, c) = Gateway::new(
        Box::new(Lost(tx.clone())),
        Arc::new(FakeClock::default()),
        "COM20",
        "s",
        true,
    );
    let send = |peer, v: Value| g.handle(peer, &serde_json::to_vec(&v).unwrap());
    send(
        99,
        json!({"method":"probe","params":{"share_id":c.share_id,"secret":c.probe}}),
    );
    g.publish("demo.trycloudflare.com", &"a".repeat(64), 0)
        .unwrap();
    send(
        1,
        json!({"method":"claim","params":{"share_id":c.share_id,"invite":c.invite,"resume_secret":"b".repeat(64)}}),
    );
    assert_eq!(
        send(
            1,
            json!({"method":"command.submit","params":{"selector":"COM20","cmd":"echo marker","source":"agent:cli"}})
        )["error_code"],
        "SHARE_OUTCOME_UNKNOWN"
    );
    assert_eq!(
        send(
            2,
            json!({"method":"resume","params":{"share_id":c.share_id,"resume_secret":"b".repeat(64)}})
        )["ok"],
        true
    );
    assert_eq!(
        send(
            2,
            json!({"method":"command.get","params":{"cmd_id":"unknown"}})
        )["error_code"],
        "SHARE_FORBIDDEN"
    );
    assert_eq!(tx.load(Ordering::SeqCst), 1);
}
#[test]
fn stop_revokes_live_and_resuming_peers_during_dispatch() {
    struct Blocked {
        entered: std::sync::mpsc::Sender<()>,
        leave: std::sync::mpsc::Receiver<()>,
        calls: Arc<AtomicU64>,
    }
    impl Daemon for Blocked {
        fn call(&mut self, m: &str, _: Value) -> Result<Value, DaemonError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if m == "command.submit" {
                self.entered.send(()).unwrap();
                self.leave.recv_timeout(Duration::from_secs(3)).unwrap();
                return Ok(json!({"ok":true,"cmd_id":"t"}));
            }
            Ok(
                json!({"ok":true,"sessions":[{"session_id":"s","com":"COM20","state":"READY","platform":"shell"}]}),
            )
        }
    }
    let (entered, rx) = std::sync::mpsc::channel();
    let (tx, leave) = std::sync::mpsc::channel();
    let calls = Arc::new(AtomicU64::new(0));
    let (g, c) = Gateway::new(
        Box::new(Blocked {
            entered,
            leave,
            calls: calls.clone(),
        }),
        Arc::new(FakeClock::default()),
        "COM20",
        "s",
        true,
    );
    let send = |peer, v: Value| g.handle(peer, &serde_json::to_vec(&v).unwrap());
    send(
        99,
        json!({"method":"probe","params":{"share_id":c.share_id,"secret":c.probe}}),
    );
    g.publish("demo.trycloudflare.com", &"a".repeat(64), 0)
        .unwrap();
    send(
        1,
        json!({"method":"claim","params":{"share_id":c.share_id,"invite":c.invite,"resume_secret":"b".repeat(64)}}),
    );
    let worker = g.clone();
    let submit = std::thread::spawn(move || {
        worker.handle(1,br#"{"method":"command.submit","params":{"selector":"COM20","cmd":"x","source":"agent:cli"}}"#)
    });
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let revoke = g.clone();
    let stop = std::thread::spawn(move || revoke.revoke());
    tx.send(()).unwrap();
    submit.join().unwrap();
    stop.join().unwrap();
    let count = calls.load(Ordering::SeqCst);
    assert_eq!(
        send(1, json!({"method":"session.list","params":{}}))["error_code"],
        "SHARE_INVITE_INVALID"
    );
    assert_eq!(calls.load(Ordering::SeqCst), count);
}

#[test]
fn stop_revokes_live_and_resuming_peers_when_ready_query_crosses_deadline() {
    let r = Rig::new(true);
    r.publish();
    assert_eq!(r.claim(1)["ok"], true);
    r.clock.0.store(28799, Ordering::SeqCst);
    r.advance.store(1, Ordering::SeqCst);
    let n = r.count();
    assert_eq!(r.submit(1)["error_code"], "SHARE_INVITE_INVALID");
    assert_eq!(r.count(), n + 1, "只允許到期前的 READY 查詢");
    assert!(r.calls.lock().unwrap()[n..].iter().all(|c| c.0 != "command.submit"));
    assert_eq!(r.resume(2)["error_code"], "SHARE_INVITE_INVALID");
    assert_eq!(r.count(), n + 1);
}

#[test]
fn gateway_denies_cross_target_file_and_foreign_ticket_requires_named_objects() {
    let r = Rig::new(true);
    r.publish();
    assert_eq!(r.claim(1)["ok"], true);
    // 先取得可查的 ticket，陣列形狀被拒才確定是形狀造成，不是 ticket 不存在。
    assert_eq!(r.submit(1)["cmd_id"], "own-ticket");
    assert_eq!(r.send(1, json!({"method":"command.get","params":{"cmd_id":"own-ticket"}}))["ok"], true);
    let n = r.count();
    // 與 Python schema 測試使用同一組形狀，並直接解碼原始 JSON 保留重複鍵防線。
    for raw in include_str!("data/invalid-shapes.jsonl").lines() {
        assert_eq!(r.g.handle(1, raw.as_bytes())["error_code"], "SHARE_FORBIDDEN", "{raw}");
        assert_eq!(r.count(), n, "{raw}");
    }
}

#[test]
fn share_secrets_never_reach_daemon_or_failure_messages_published_code() {
    let r = Rig::new(true);
    assert_eq!(r.probe()["ok"], true);
    let code = r.g.publish("demo.trycloudflare.com", &"a".repeat(64), 12345).unwrap();
    assert_eq!(r.claim(1)["ok"], true);
    let n = r.count();
    let reply = r.send(1, json!({"method":"command.submit","params":{"selector":"COM20","cmd":format!("echo {code}"),"source":"agent:diag"}}));
    assert_eq!(reply["error_code"], "SHARE_FORBIDDEN");
    assert_eq!(r.count(), n);
    assert!(!reply.to_string().contains(&code));
}

#[test]
fn bench_submit_and_local_telnet_observe_same_marker_default_cli_payload() {
    let r = Rig::new(true);
    r.publish();
    assert_eq!(r.claim(1)["ok"], true);
    // 由隔離的正式 Rust CLI 對本機假 endpoint 產生，省略 --source 時為精確的 agent。
    let payload: Value = serde_json::from_str(include_str!("data/default-cli-submit.json")).unwrap();
    assert_eq!(r.send(1, payload)["ok"], true);
    let calls = r.calls.lock().unwrap();
    let sent = &calls.iter().find(|c| c.0 == "command.submit").unwrap().1;
    assert_eq!(sent["source"], "agent");
    assert_eq!(sent["selector"], "private-id");
}

#[test]
fn gateway_denies_cross_target_file_and_foreign_ticket_bounds_escaped_output() {
    let r = Rig::new(true);
    r.publish();
    assert_eq!(r.claim(1)["ok"], true);
    assert_eq!(r.submit(1)["ok"], true);
    r.overrides.lock().unwrap().insert("command.get".into(), Ok(json!({"ok":true,"command":{"cmd_id":"own-ticket","status":"COMPLETED","stdout":"\u{1b}".repeat(12000),"stderr":"漢\"\\".repeat(4000),"output":"\n".repeat(12000)}})));
    let reply = r.send(1, json!({"method":"command.get","params":{"cmd_id":"own-ticket"}}));
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["command"]["status"], "COMPLETED");
    assert_eq!(reply["truncated"], true);
    assert!(serde_json::to_vec(&reply).unwrap().len() <= 65536);
    for field in ["stdout", "stderr", "output"] {
        assert!(!reply["command"][field].as_str().unwrap().is_empty());
    }
    assert!("\u{1b}".repeat(12000).starts_with(reply["command"]["stdout"].as_str().unwrap()));
    assert!("漢\"\\".repeat(4000).starts_with(reply["command"]["stderr"].as_str().unwrap()));
}

#[test]
fn disconnect_diagnosis_requires_authenticated_evidence_live_or_unconfirmed_daemon() {
    let r = Rig::new(true);
    r.publish();
    assert_eq!(r.claim(1)["ok"], true);
    for reply in [
        Ok(json!({"ok":true,"sessions":[]})),
        Ok(json!({"ok":true,"sessions":"malformed"})),
        Ok(json!({"ok":false,"error_code":"private-detail"})),
        // 太長的回覆重試也一樣長，不是暫時狀況。
        Err(DaemonError::ReplyTooLarge),
    ] {
        r.overrides.lock().unwrap().insert("session.list".into(), reply);
        assert_eq!(r.send(1, json!({"method":"session.list","params":{}})), json!({"ok":false,"error_code":"SHARE_FORBIDDEN"}));
    }
    r.overrides.lock().unwrap().remove("session.list");
    assert_eq!(r.submit(1)["ok"], true);
    r.overrides.lock().unwrap().insert("session.list".into(), Err(DaemonError::ConfirmedExit));
    assert_eq!(r.send(1, json!({"method":"session.list","params":{}}))["error_code"], "SHARE_DAEMON_DOWN");
    r.overrides.lock().unwrap().insert("command.get".into(), Err(DaemonError::ConfirmedExit));
    assert_eq!(r.send(1, json!({"method":"command.get","params":{"cmd_id":"own-ticket"}}))["error_code"], "SHARE_DAEMON_DOWN");

}

fn list() -> Value {
    json!({"method":"session.list","params":{}})
}
fn get() -> Value {
    json!({"method":"command.get","params":{"cmd_id":"own-ticket"}})
}
/// 情況表〈授權仍有效，daemon 沒有回應〉：還沒有退出證據時回既有的「暫時不可用，可重試」，而且沒有派送。
#[test]
fn an_authorized_guest_is_told_to_retry_while_the_daemon_is_silent() {
    let r = Rig::new(true);
    r.publish();
    assert_eq!(r.claim(1)["ok"], true);
    assert_eq!(r.submit(1)["ok"], true);
    let daemon = |method: &str, reply: Option<DaemonError>| {
        let mut overrides = r.overrides.lock().unwrap();
        match reply {
            Some(e) => overrides.insert(method.into(), Err(e)),
            None => overrides.remove(method),
        };
    };
    let busy = json!({"ok":false,"error_code":"SESSION_RECOVERING"});
    daemon("session.list", Some(DaemonError::Unavailable));
    daemon("command.get", Some(DaemonError::Unavailable));
    let n = r.count();
    assert_eq!(r.send(1, list()), busy);
    assert_eq!(r.send(1, get()), busy);
    assert_eq!(r.submit(1), busy);
    let asked: Vec<_> = r.calls.lock().unwrap()[n..].iter().map(|c| c.0.clone()).collect();
    assert_eq!(asked, ["session.list", "command.get", "session.list"], "提交前就問不到，不得送出命令，也不自動重試");
    // 恢復後同一條連線與同一張票直接可用。
    daemon("session.list", None);
    daemon("command.get", None);
    assert_eq!(r.send(1, list())["ok"], true);
    assert_eq!(r.send(1, get())["ok"], true);
    // 查得到但還不能下命令，不是「沒有回應」。
    *r.ready.lock().unwrap() = false;
    assert_eq!(r.submit(1)["error_code"], "SHARE_FORBIDDEN");
    *r.ready.lock().unwrap() = true;
    // 命令可能已送達時，仍是結果未知。
    daemon("command.submit", Some(DaemonError::Unavailable));
    assert_eq!(r.submit(1)["error_code"], "SHARE_OUTCOME_UNKNOWN");
    // 已確認退出就不是暫時；提交前查到的也一樣，且沒有派送。
    daemon("session.list", Some(DaemonError::ConfirmedExit));
    let n = r.count();
    assert_eq!(r.submit(1)["error_code"], "SHARE_DAEMON_DOWN");
    assert_eq!(r.count(), n + 1);
}
/// 只回報 daemon 狀態給已授權的請求：未授權、已撤銷、逾期或本來就不允許的請求，不論 daemon 如何，答覆都相同。
#[test]
fn nobody_else_can_tell_whether_the_daemon_answers() {
    let states = [None, Some(DaemonError::Unavailable), Some(DaemonError::ConfirmedExit), Some(DaemonError::ReplyTooLarge)];
    let rig = |profile: bool, state: Option<DaemonError>| {
        let r = Rig::new(profile);
        r.publish();
        assert_eq!(r.claim(1)["ok"], true);
        if profile {
            assert_eq!(r.submit(1)["ok"], true);
        }
        if let Some(e) = state {
            for method in ["session.list", "command.submit", "command.get"] {
                r.overrides.lock().unwrap().insert(method.into(), Err(e));
            }
        }
        r
    };
    let invalid = json!({"ok":false,"error_code":"SHARE_INVITE_INVALID"});
    let forbidden = json!({"ok":false,"error_code":"SHARE_FORBIDDEN"});
    for state in states {
        let r = rig(true, state);
        let n = r.count();
        let outsider = |r: &Rig, peer: u64| {
            assert_eq!(r.send(peer, list()), invalid, "{state:?}");
            assert_eq!(r.send(peer, get()), invalid, "{state:?}");
            assert_eq!(r.submit(peer), invalid, "{state:?}");
        };
        outsider(&r, 7);
        assert_eq!(r.claim(7), invalid, "{state:?}");
        assert_eq!(r.probe(), invalid, "{state:?}");
        // 被同一位受邀者的新連線取代之後，舊連線也算外人。
        assert_eq!(r.resume(2)["ok"], true);
        outsider(&r, 1);
        assert_eq!(r.send(2, json!({"method":"command.get","params":{"cmd_id":"foreign-ticket"}})), forbidden, "{state:?}");
        r.g.revoke();
        outsider(&r, 2);
        assert_eq!(r.resume(3), invalid, "{state:?}");
        assert_eq!(r.count(), n, "沒有授權的請求不得問 daemon：{state:?}");
        // 只能觀看的分享，在問 daemon 之前就拒絕命令。
        let r = rig(false, state);
        let n = r.count();
        assert_eq!(r.submit(1), forbidden, "{state:?}");
        assert_eq!(r.count(), n, "{state:?}");
    }
    // 自測秘密正確，但 daemon 沒有回應：答覆仍與秘密錯誤相同。
    let r = Rig::new(true);
    r.overrides.lock().unwrap().insert("session.list".into(), Err(DaemonError::Unavailable));
    assert_eq!(r.probe(), invalid);
    // 查詢途中跨過整場期限：授權已不存在，不得再回報 daemon 狀態。
    for state in [DaemonError::Unavailable, DaemonError::ConfirmedExit] {
        for ask in [list(), get(), json!({"method":"command.submit","params":{"selector":"COM20","cmd":"echo marker","source":"agent"}})] {
            let r = rig(true, Some(state));
            r.clock.0.store(28799, Ordering::SeqCst);
            r.advance.store(1, Ordering::SeqCst);
            assert_eq!(r.send(1, ask.clone()), invalid, "{state:?} {ask}");
            assert_eq!(r.resume(2), invalid, "逾期後不得續用");
        }
    }
}

#[test]
fn lost_submit_reply_never_replays_tx_explicit_rejection_is_certain() {
    let r = Rig::new(true);
    r.publish();
    assert_eq!(r.claim(1)["ok"], true);
    r.overrides.lock().unwrap().insert("command.submit".into(), Ok(json!({"ok":false,"error_code":"SESSION_RECOVERING","detail":"private-detail"})));
    let n = r.count();
    assert_eq!(r.submit(1), json!({"ok":false,"error_code":"SHARE_FORBIDDEN"}));
    assert_eq!(r.count(), n + 2, "查 READY 與 submit 各一次，不重送");
    // 契約列出的提交拒絕都在入列前發生，逐一核對，契約新增錯碼時這裡會紅。
    let contract: Value = serde_json::from_str(include_str!("../../../contracts/rpc_schema.json")).unwrap();
    let submit = &contract["x-methods"]["command.submit"];
    assert_eq!(submit["side_effects"][0]["when"], "on_success");
    let codes = submit["errors"].as_array().unwrap();
    assert!(codes.len() >= 15);
    for code in codes {
        r.overrides.lock().unwrap().insert("command.submit".into(), Ok(json!({"ok":false,"error_code":code,"detail":"private-detail"})));
        assert_eq!(r.submit(1), json!({"ok":false,"error_code":"SHARE_FORBIDDEN"}), "{code}");
    }
    // 未知拒絕語意仍保守地回報結果未知。
    r.overrides.lock().unwrap().insert("command.submit".into(), Ok(json!({"ok":false,"error_code":"unrecognized"})));
    assert_eq!(r.submit(1)["error_code"], "SHARE_OUTCOME_UNKNOWN");
}

#[test]
fn gateway_keeps_output_whole_when_the_reply_fits_and_reuses_unspent_budget() {
    let r = Rig::new(true);
    r.publish();
    assert_eq!(r.claim(1)["ok"], true);
    assert_eq!(r.submit(1)["ok"], true);
    let get = |stdout: String, stderr: &str| {
        r.overrides.lock().unwrap().insert("command.get".into(), Ok(json!({"ok":true,"command":{"cmd_id":"own-ticket","status":"COMPLETED","stdout":stdout,"stderr":stderr}})));
        r.send(1, json!({"method":"command.get","params":{"cmd_id":"own-ticket"}}))
    };
    let whole = "\u{1b}".repeat(7000);
    let reply = get(whole.clone(), "");
    assert!(reply["command"]["stdout"] == whole.as_str(), "放得下就保留全文");
    assert_eq!(reply["truncated"], false);
    // 放不下時才截短：空欄與短欄不占用長欄的份額。
    let reply = get("\u{1b}".repeat(12000), "ok");
    assert_eq!(reply["truncated"], true);
    assert_eq!(reply["command"]["stderr"], "ok");
    assert!(reply["command"]["stdout"].as_str().unwrap().len() > 10_800);
    assert!(reply.to_string().len() <= 65536);
}
