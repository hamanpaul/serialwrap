//! U2～U6：正式 CLI 分派、假 RPC、暫存 sysfs 與 proc；不開啟主機序列埠。
#![cfg(all(unix, feature = "test-fakes"))]
use std::{path::PathBuf, sync::{Arc, atomic::{AtomicUsize, Ordering}}};
use std::os::unix::fs::{symlink, PermissionsExt};
use sw_pal::fakes::{fake_platform, FakeConn, FakeEnv, StreamStep};
use sw_pal::traits::*;
struct F { dir: tempfile::TempDir, by: PathBuf, auth: PathBuf }
impl F {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let dev = r.join("sys/devices/usb1/1-2");
        for path in [dev.join("1-2:1.0/ttyFAKE"), r.join("sys/class/tty/ttyFAKE"), r.join("sys/bus/usb/devices"), r.join("dev/serial/by-id"), r.join("proc")] { std::fs::create_dir_all(path).unwrap(); }
        symlink(dev.join("1-2:1.0/ttyFAKE"), r.join("sys/class/tty/ttyFAKE/device")).unwrap();
        symlink(&dev, r.join("sys/bus/usb/devices/1-2")).unwrap();
        std::fs::write(dev.join("devnum"), "7").unwrap();
        std::fs::write(r.join("dev/ttyFAKE"), "").unwrap();
        let by = r.join("dev/serial/by-id/usb-A");
        symlink(r.join("dev/ttyFAKE"), &by).unwrap();
        let auth = dev.join("authorized"); std::fs::write(&auth, "9").unwrap();
        Self { dir, by, auth }
    }
    fn state(&self, extra: &str) -> String {
        format!(r#"{{"com":"COM0","session_id":"s0","device_by_id":"{}","attached_real_path":"{}","state":"ATTACHED","last_error":"TRANSPORT_STALL","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"console_count":0,"vtty":null{extra}}}"#, self.by.display(), self.dir.path().join("dev/ttyFAKE").display())
    }
    fn run(&self, extra: &str, force: bool, swap: bool, recovered: bool) -> (i32, String) {
        let state = self.state(extra);
        let last = if recovered { state.replace("TRANSPORT_STALL", "LOGIN_REQUIRED") } else { state.clone() };
        let reply = |s: String| FakeConn::stream(vec![StreamStep::Reply(s.into_bytes())]);
        let (mut p, conn, _) = fake_platform(vec![reply(format!(r#"{{"ok":true,"sessions":[{state}]}}"#)), reply(format!(r#"{{"ok":true,"session":{state}}}"#)), reply(r#"{"ok":true,"pid":42}"#.into()), reply(format!(r#"{{"ok":true,"session":{state}}}"#)), reply(format!(r#"{{"ok":true,"session":{last}}}"#))]);
        struct Swap { inner: Arc<sw_pal::fakes::ScriptedConnector>, n: AtomicUsize, by: PathBuf, other: PathBuf, swap: bool }
        impl RpcConnector for Swap {
            fn af_unix_available(&self) -> bool { true }
            fn resolve_tcp(&self, h: &str, p: u16) -> PalResult<()> { self.inner.resolve_tcp(h,p) }
            fn connect(&self, e: &EndpointSpec, t: SockTimeout) -> PalResult<Box<dyn RpcStream>> {
                if self.n.fetch_add(1, Ordering::SeqCst) == 2 && self.swap { std::fs::remove_file(&self.by).unwrap(); symlink(&self.other, &self.by).unwrap(); }
                self.inner.connect(e,t)
            }
        }
        p.rpc = Arc::new(Swap { inner: conn.clone(), n: AtomicUsize::new(0), by: self.by.clone(), other: self.dir.path().join("dev/ttyOTHER"), swap });
        // 重置後第一次輪詢睡眠才模擬 devnum 改變，交握不靠背景競速。
        struct Enumerate { inner: Arc<dyn Clock>, auth: PathBuf, number: PathBuf }
        impl Clock for Enumerate {
            fn mono_ns(&self)->u64 { self.inner.mono_ns() }
            fn sleep(&self,d:std::time::Duration) { if std::fs::read_to_string(&self.auth).unwrap()=="1" { std::fs::write(&self.number,"8").unwrap(); } self.inner.sleep(d); }
            fn wall_unix_us(&self)->i64 { self.inner.wall_unix_us() }
            fn local_utc_offset_s(&self)->i32 { self.inner.local_utc_offset_s() }
        }
        p.clock=Arc::new(Enumerate { inner:p.clock.clone(),auth:self.auth.clone(),number:self.auth.with_file_name("devnum") });
        let env = FakeEnv { exe: "/bundle/bin/serialwrap".into(), ..Default::default() };
        for (k,v) in [("HOME",self.dir.path().display().to_string()), ("SERIALWRAP_TEST_USB_ROOT", self.dir.path().display().to_string())] { env.vars.lock().unwrap().insert(k.into(),v); }
        p.env = Arc::new(env);
        let mut args = vec!["serialwrap", "--socket", "/fake/rpc.sock", "device", "usb-reset", "--selector", "COM0"];
        if force { args.push("--force"); }
        let (mut out, mut err) = (Vec::new(),Vec::new());
        let rc = sw_cli::run(args.into_iter().map(Into::into).collect(), &p, &mut out, &mut err);
        let out = format!("{}{}",String::from_utf8(out).unwrap(),String::from_utf8(err).unwrap());
        assert!(conn.sent().iter().all(|s| !String::from_utf8_lossy(s).contains("device.usb_reset")), "重置不得交給 daemon");
        (rc,out)
    }
    fn untouched(&self) { assert_eq!(std::fs::read_to_string(&self.auth).unwrap(), "9"); }
}
#[test] fn u2_cli_resets_locally_without_attach() { let f=F::new(); let (rc,out)=f.run("",false,false,true); assert_eq!(rc,0,"{out}"); assert!(out.contains("\"reenumerated\":true")); assert_eq!(std::fs::read_to_string(f.auth).unwrap(),"1"); }
#[test] fn u3_busy_states_and_external_holder_are_zero_write() {
    for extra in [",\"state\":\"READY\"", ",\"foreground_busy\":true", ",\"outstanding_commands\":1", ",\"interactive_session_id\":\"lease\"", ",\"console_count\":1"] {
        let f=F::new(); let (rc,out)=f.run(extra,false,false,false); assert_ne!(rc,0); assert!(out.contains("USB_RESET_BUSY"),"{out}"); f.untouched();
    }
    let f=F::new(); std::fs::create_dir_all(f.dir.path().join("proc/99/fd")).unwrap(); symlink(f.dir.path().join("dev/ttyFAKE"), f.dir.path().join("proc/99/fd/3")).unwrap();
    let (rc,out)=f.run("",false,false,false); assert_ne!(rc,0); assert!(out.contains("99"),"{out}"); f.untouched();
}
#[test] fn u4_denied_only_suggests_same_cli_and_endpoint() { let f=F::new(); std::fs::set_permissions(&f.auth,std::fs::Permissions::from_mode(0o444)).unwrap(); let (rc,out)=f.run("",true,false,false); assert_ne!(rc,0); assert!(out.contains("USB_RESET_PERMISSION_DENIED")); assert!(out.contains("sudo /bundle/bin/serialwrap --socket /fake/rpc.sock device usb-reset --selector COM0 --force"),"{out}"); assert!(!out.contains("printf")); assert!(!out.contains("/sys/")); f.untouched(); }
#[test] fn u5_stall_remaining_never_claims_recovery() { let f=F::new(); let (rc,out)=f.run("",false,false,false); assert_ne!(rc,0); assert!(out.contains("\"reenumerated\":true"),"{out}"); assert!(out.contains("已重置，session 尚未恢復")); assert!(out.contains("TRANSPORT_STALL")); }
#[test] fn u6_missing_by_id_is_zero_write() { let f=F::new(); std::fs::remove_file(&f.by).unwrap(); let (rc,out)=f.run("",true,false,false); assert_ne!(rc,0); assert!(out.contains("USB_RESET_UNAVAILABLE"),"{out}"); f.untouched(); }
#[test] fn u2_force_cannot_reset_after_by_id_retargets() { let f=F::new(); std::fs::write(f.dir.path().join("dev/ttyOTHER"),"").unwrap(); let (rc,out)=f.run("",true,true,false); assert_ne!(rc,0); assert!(out.contains("USB_RESET_UNAVAILABLE"),"{out}"); f.untouched(); }
