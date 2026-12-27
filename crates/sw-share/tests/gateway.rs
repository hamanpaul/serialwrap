//! 情況表 S7～S14；假 daemon 的紀錄即派送邊界，完全不開 UART。
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}};
use std::time::Duration;
use sw_share::{Clock, Credentials, Daemon, Gateway};

#[derive(Default)]
struct FakeClock(AtomicU64);
impl Clock for FakeClock { fn now(&self) -> Duration { Duration::from_secs(self.0.load(Ordering::SeqCst)) } }
struct FakeDaemon { calls: Arc<Mutex<Vec<(String, Value)>>>, ready: Arc<Mutex<bool>> }
impl Daemon for FakeDaemon {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, ()> {
        self.calls.lock().unwrap().push((method.into(), params));
        Ok(match method {
            "session.list" => json!({"ok":true,"sessions":[{"session_id":"private-id","com":"COM20","state":if *self.ready.lock().unwrap() {"READY"} else {"ATTACHED"},"platform":"shell","device_by_id":"private-path","env":"private-env"},{"session_id":"foreign","com":"COM21","state":"READY"}]}),
            "command.submit" => json!({"ok":true,"cmd_id":"own-ticket","private":"private-env"}),
            "command.get" => json!({"ok":true,"command":{"cmd_id":"own-ticket","status":"COMPLETED","output":"marker","private":"private-path"}}),
            _ => panic!("不得派送不明方法"),
        })
    }
}
struct Rig { g: Arc<Gateway>, c: Credentials, clock: Arc<FakeClock>, calls: Arc<Mutex<Vec<(String, Value)>>>, ready: Arc<Mutex<bool>> }
impl Rig {
    fn new(profile: bool) -> Self {
        let clock = Arc::new(FakeClock::default());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let ready = Arc::new(Mutex::new(true));
        let (g,c) = Gateway::new(Box::new(FakeDaemon{calls:calls.clone(),ready:ready.clone()}),clock.clone(),"COM20","private-id",profile);
        Self {g,c,clock,calls,ready}
    }
    fn send(&self, peer:u64, v:Value) -> Value { self.g.handle(peer, &serde_json::to_vec(&v).unwrap()) }
    fn probe(&self) -> Value { self.send(99,json!({"method":"probe","params":{"share_id":self.c.share_id,"secret":self.c.probe}})) }
    fn publish(&self) { assert_eq!(self.probe()["ok"],true); assert!(self.g.publish("demo.trycloudflare.com", &"a".repeat(64), 12345).unwrap().starts_with("sw1:")); }
    fn claim(&self, peer:u64) -> Value { self.send(peer,json!({"method":"claim","params":{"share_id":self.c.share_id,"invite":self.c.invite,"resume_secret":"b".repeat(64)}})) }
    fn resume(&self, peer:u64) -> Value { self.send(peer,json!({"method":"resume","params":{"share_id":self.c.share_id,"resume_secret":"b".repeat(64)}})) }
    fn submit(&self, peer:u64) -> Value { self.send(peer,json!({"method":"command.submit","params":{"selector":"COM20","cmd":"echo marker","source":"agent:diag","mode":"line","priority":10,"timeout_s":10.0}})) }
    fn count(&self) -> usize { self.calls.lock().unwrap().len() }
}
#[test]
fn self_probe_preserves_single_atomic_claim() {
    let r=Rig::new(true);
    assert!(r.g.publish("demo.trycloudflare.com",&"a".repeat(64),0).is_err());
    r.publish();
    assert_eq!(r.probe()["error_code"],"SHARE_INVITE_INVALID");
    let barrier=Arc::new(std::sync::Barrier::new(3));
    let mut threads=Vec::new();
    for peer in [1,2] { let g=r.g.clone();let c=json!({"method":"claim","params":{"share_id":r.c.share_id,"invite":r.c.invite,"resume_secret":"b".repeat(64)}});let b=barrier.clone();threads.push(std::thread::spawn(move||{b.wait();g.handle(peer,&serde_json::to_vec(&c).unwrap())})); }
    barrier.wait();
    assert_eq!(threads.into_iter().map(|t| t.join().unwrap()).filter(|v|v["ok"]==true).count(),1);
}
#[test]
fn invite_deadline_is_exclusive() {
    for elapsed in [299,300,301] { let r=Rig::new(true);r.publish();r.clock.0.store(elapsed,Ordering::SeqCst);assert_eq!(r.claim(1)["ok"],elapsed<300); }
}
#[test]
fn used_invite_and_url_only_have_no_authority() {
    let r=Rig::new(true);r.publish();let n=r.count();
    assert_eq!(r.submit(1)["error_code"],"SHARE_INVITE_INVALID"); assert_eq!(r.count(),n);
    assert_eq!(r.claim(1)["ok"],true);assert_eq!(r.claim(2)["error_code"],"SHARE_INVITE_INVALID");
    assert_eq!(r.submit(2)["error_code"],"SHARE_INVITE_INVALID"); assert_eq!(r.count(),n);
}
#[test]
fn gateway_denies_cross_target_file_and_foreign_ticket() {
    let r=Rig::new(true);r.publish();assert_eq!(r.claim(1)["ok"],true);let n=r.count();
    for v in [json!({"method":"file.push","params":{}}),json!({"method":"result.tail","params":{}}),json!({"method":"Session.list","params":{}}),json!({"method":"session.list","params":{"selector":"COM21"}}),json!({"method":"command.get","params":{"cmd_id":"foreign"}}),json!({"method":"command.submit","params":{"selector":"COM21","cmd":"x","source":"agent:diag"}}),json!({"method":"command.submit","params":{"selector":"COM20","cmd":"x","source":"agent:diag","com":"COM21"}})] { assert_eq!(r.send(1,v)["error_code"],"SHARE_FORBIDDEN");assert_eq!(r.count(),n); }
    for raw in [r#"{"method":"session.list","method":"command.submit","params":{}}"#,r#"{"method":"session.list","params":{},"params":{}}"#,r#"{"method":"command.submit","params":{"selector":"COM20","selector":"COM21","cmd":"x","source":"agent:d"}}"#] {assert_eq!(r.g.handle(1,raw.as_bytes())["error_code"],"SHARE_FORBIDDEN");assert_eq!(r.count(),n);}
    assert_eq!(r.g.handle(1,&vec![b' ';9000])["error_code"],"SHARE_FORBIDDEN");assert_eq!(r.count(),n);
}
#[test]
fn console_only_rejects_submit_even_after_quiet() {
    for profile in [false,true] {let r=Rig::new(profile);r.publish();r.claim(1);if profile {*r.ready.lock().unwrap()=false;}let n=r.count();assert_eq!(r.submit(1)["error_code"],"SHARE_FORBIDDEN");assert!(r.calls.lock().unwrap()[n..].iter().all(|c|c.0!="command.submit"));}
}
#[test]
fn stop_revokes_live_and_resuming_peers() {
    let r=Rig::new(true);r.publish();r.claim(1);assert_eq!(r.resume(2)["ok"],true);let n=r.count();
    assert_eq!(r.submit(1)["error_code"],"SHARE_INVITE_INVALID");assert_eq!(r.count(),n);
    r.g.revoke();for peer in [1,2,3] {assert_eq!(r.submit(peer)["error_code"],"SHARE_INVITE_INVALID");assert_eq!(r.resume(peer)["error_code"],"SHARE_INVITE_INVALID");assert_eq!(r.claim(peer)["error_code"],"SHARE_INVITE_INVALID");}assert_eq!(r.count(),n);
}
#[test]
fn network_recovers_with_same_alias_and_console_url() {
    let r=Rig::new(true);r.publish();r.claim(1);assert_eq!(r.submit(1)["ok"],true);assert_eq!(r.resume(2)["ok"],true);
    let reply=r.send(2,json!({"method":"command.get","params":{"cmd_id":"own-ticket"}})); assert_eq!(reply["command"]["output"],"marker");assert!(!reply.to_string().contains("private-path"));
    let calls=r.calls.lock().unwrap();assert_eq!(calls.iter().filter(|c|c.0=="command.submit").count(),1);
    let params=&calls.iter().find(|c|c.0=="command.submit").unwrap().1;assert_eq!(params["selector"],"private-id");assert_eq!(params["priority"],10);
}
#[test]
fn share_secrets_never_reach_daemon_or_failure_messages() {
    let r=Rig::new(true);r.publish();r.claim(1);r.submit(1);
    let state=r.send(1,json!({"method":"session.list","params":{}}));assert!(!state.to_string().contains("private-"));assert_eq!(state["sessions"].as_array().unwrap().len(),1);
    let wrong=r.send(2,json!({"method":"claim","params":{"share_id":r.c.share_id,"invite":"wrong","resume_secret":"b".repeat(64)}}));r.g.revoke();assert_eq!(wrong,r.claim(3));
    let text=format!("{} {:?}",wrong,r.calls.lock().unwrap());for secret in [&r.c.invite,&r.c.probe,&"b".repeat(64)] {assert!(!text.contains(secret));}
}
