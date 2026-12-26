//! U2～U6：正式 CLI 分派、假 RPC、暫存 sysfs 與 proc；不開啟主機序列埠。
#![cfg(all(test, unix))]
#![cfg(feature = "test-fakes")]
use sw_pal::fakes::realfs::RealFs;
use sw_pal::fs_ops::FsOps;
fn symlink(
    target: impl AsRef<std::path::Path>,
    link: impl AsRef<std::path::Path>,
) -> sw_pal::PalResult<()> {
    RealFs.symlink_file(link.as_ref(), target.as_ref())
}
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use sw_pal::fakes::{fake_platform, FakeConn, FakeEnv, StreamStep};
use sw_pal::traits::*;
struct F {
    dir: tempfile::TempDir,
    by: PathBuf,
    auth: PathBuf,
    enumerate: bool,
    swap_generation: bool,
    extra_sessions: Vec<String>,
    endpoint: String,
    peer_pid: Option<u32>,
    current_extra: String,
    swap_program: bool,
    poll_read_error: bool,
}
impl F {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let dev = r.join("sys/devices/usb1/1-2");
        for path in [
            dev.join("1-2:1.0/ttyFAKE"),
            r.join("sys/class/tty/ttyFAKE"),
            r.join("sys/bus/usb/devices"),
            r.join("dev/serial/by-id"),
            r.join("proc"),
        ] {
            std::fs::create_dir_all(path).unwrap();
        }
        symlink(
            dev.join("1-2:1.0/ttyFAKE"),
            r.join("sys/class/tty/ttyFAKE/device"),
        )
        .unwrap();
        symlink(&dev, r.join("sys/bus/usb/devices/1-2")).unwrap();
        std::fs::write(dev.join("devnum"), "7").unwrap();
        std::fs::write(r.join("dev/ttyFAKE"), "").unwrap();
        let by = r.join("dev/serial/by-id/usb-A");
        symlink(r.join("dev/ttyFAKE"), &by).unwrap();
        let auth = dev.join("authorized");
        std::fs::write(&auth, "9").unwrap();
        for pid in ["self", "42"] {
            std::fs::create_dir_all(r.join("proc").join(pid).join("ns")).unwrap();
            symlink(r, r.join("proc").join(pid).join("root")).unwrap();
            for ns in ["pid", "mnt", "user"] {
                symlink(format!("{ns}:[1]"), r.join("proc").join(pid).join("ns").join(ns)).unwrap();
            }
        }
        symlink("/bundle/bin/serialwrapd", r.join("proc/42/exe")).unwrap();
        Self {
            dir,
            by,
            auth,
            enumerate: true,
            swap_generation: false,
            extra_sessions: Vec::new(),
            endpoint: "/fake/rpc.sock".into(),
            peer_pid: Some(42),
            current_extra: String::new(),
            swap_program: false,
            poll_read_error: false,
        }
    }
    fn state(&self, extra: &str) -> String {
        format!(
            r#"{{"com":"COM0","session_id":"s0","device_by_id":"{}","attached_real_path":"{}","state":"ATTACHED","last_error":"TRANSPORT_STALL","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"console_count":0,"vtty":null{extra}}}"#,
            self.by.display(),
            self.dir.path().join("dev/ttyFAKE").display()
        )
    }
    fn run(&self, extra: &str, force: bool, swap: bool, recovered: bool) -> (i32, String) {
        let state = self.state(extra);
        let last = if recovered {
            state.replace("TRANSPORT_STALL", "LOGIN_REQUIRED")
        } else {
            state.clone()
        };
        let rows = std::iter::once(state.clone())
            .chain(self.extra_sessions.iter().cloned())
            .collect::<Vec<_>>()
            .join(",");
        let reply = |s: String| FakeConn::stream(vec![StreamStep::Reply(s.into_bytes())]);
        let current = self.state(&format!("{extra}{}", self.current_extra));
        let (mut p, conn, _) = fake_platform(vec![
            reply(format!(r#"{{"ok":true,"sessions":[{rows}]}}"#)),
            reply(format!(r#"{{"ok":true,"session":{state}}}"#)),
            reply(r#"{"ok":true,"pid":42}"#.into()),
            reply(String::new()), // 核心對端身分驗證，不送 RPC。
            reply(format!(r#"{{"ok":true,"session":{current}}}"#)),
            // 寫入前的身分連線不讀回應；舊程式與修正後均能讀到相同的最後狀態。
            reply(format!(r#"{{"ok":true,"session":{last}}}"#)),
            reply(format!(r#"{{"ok":true,"session":{last}}}"#)),
        ]);
        struct Swap {
            inner: Arc<sw_pal::fakes::ScriptedConnector>,
            n: AtomicUsize,
            by: PathBuf,
            other: PathBuf,
            swap: bool,
            generation: Option<PathBuf>,
            peer_pid: Option<u32>,
            program: PathBuf,
            swap_program: bool,
        }
        impl RpcConnector for Swap {
            fn af_unix_available(&self) -> bool {
                true
            }
            fn resolve_tcp(&self, h: &str, p: u16) -> PalResult<()> {
                self.inner.resolve_tcp(h, p)
            }
            fn connect(&self, e: &EndpointSpec, t: SockTimeout) -> PalResult<Box<dyn RpcStream>> {
                let n = self.n.fetch_add(1, Ordering::SeqCst);
                if n == 4 && self.swap_program {
                    std::fs::remove_file(&self.program).unwrap();
                    symlink("/usr/bin/socat", &self.program).unwrap();
                }
                if n == 2 {
                    if self.swap {
                        std::fs::remove_file(&self.by).unwrap();
                        symlink(&self.other, &self.by).unwrap();
                    }
                    if let Some(p) = &self.generation {
                        std::fs::write(p, "22").unwrap();
                    }
                }
                struct Peer { inner: Box<dyn RpcStream>, pid: Option<u32> }
                impl RpcStream for Peer {
                    fn local_peer_pid(&self) -> Option<u32> { self.pid }
                    fn send_all(&mut self, data: &[u8]) -> PalResult<()> { self.inner.send_all(data) }
                    fn recv(&mut self, data: &mut [u8]) -> PalResult<usize> { self.inner.recv(data) }
                }
                self.inner.connect(e, t).map(|inner| Box::new(Peer { inner, pid: self.peer_pid }) as Box<dyn RpcStream>)
            }
        }
        p.rpc = Arc::new(Swap {
            inner: conn.clone(),
            n: AtomicUsize::new(0),
            by: self.by.clone(),
            other: self.dir.path().join("dev/ttyOTHER"),
            swap,
            generation: self
                .swap_generation
                .then(|| self.auth.with_file_name("devnum")),
            peer_pid: self.peer_pid,
            program: self.dir.path().join("proc/42/exe"),
            swap_program: self.swap_program,
        });
        // 重置後第一次輪詢睡眠才模擬 devnum 改變，交握不靠背景競速。
        struct Enumerate {
            inner: Arc<dyn Clock>,
            auth: PathBuf,
            number: PathBuf,
            enabled: bool,
            read_error: bool,
            sleeps: AtomicUsize,
        }
        impl Clock for Enumerate {
            fn mono_ns(&self) -> u64 {
                self.inner.mono_ns()
            }
            fn sleep(&self, d: std::time::Duration) {
                let n = self.sleeps.fetch_add(1, Ordering::SeqCst);
                if self.read_error {
                    let saved = self.number.with_extension("saved");
                    if n == 0 {
                        std::fs::rename(&self.number, &saved).unwrap();
                        std::fs::create_dir(&self.number).unwrap();
                    } else if n == 1 {
                        std::fs::remove_dir(&self.number).unwrap();
                        std::fs::rename(&saved, &self.number).unwrap();
                    }
                }
                if self.enabled && std::fs::read_to_string(&self.auth).unwrap() == "1" {
                    std::fs::write(&self.number, "8").unwrap();
                }
                self.inner.sleep(d);
            }
            fn wall_unix_us(&self) -> i64 {
                self.inner.wall_unix_us()
            }
            fn subscribe_changes(&self) -> sw_pal::clock::ClockChanges {
                self.inner.subscribe_changes()
            }
            fn local_utc_offset_s(&self) -> i32 {
                self.inner.local_utc_offset_s()
            }
        }
        p.clock = Arc::new(Enumerate {
            inner: p.clock.clone(),
            auth: self.auth.clone(),
            number: self.auth.with_file_name("devnum"),
            enabled: self.enumerate,
            read_error: self.poll_read_error,
            sleeps: AtomicUsize::new(0),
        });
        let env = FakeEnv {
            exe: "/bundle/bin/serialwrap".into(),
            ..Default::default()
        };
        for (k, v) in [
            ("HOME", self.dir.path().display().to_string()),
            (
                "SERIALWRAP_TEST_USB_ROOT",
                self.dir.path().display().to_string(),
            ),
        ] {
            env.vars.lock().unwrap().insert(k.into(), v);
        }
        p.env = Arc::new(env);
        let mut args = vec![
            "serialwrap",
            "--socket",
            &self.endpoint,
            "device",
            "usb-reset",
            "--selector",
            "COM0",
        ];
        if force {
            args.push("--force");
        }
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let rc = sw_cli::run(
            args.into_iter().map(Into::into).collect(),
            &p,
            &mut out,
            &mut err,
        );
        let out = format!(
            "{}{}",
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap()
        );
        assert!(
            conn.sent().iter().all(|s| [
                "device.usb_reset",
                "session.attach",
                "device.attach",
                "device.release"
            ]
            .iter()
            .all(|m| !String::from_utf8_lossy(s).contains(m))),
            "重置不得交給 daemon"
        );
        (rc, out)
    }
    fn untouched(&self) {
        assert_eq!(std::fs::read_to_string(&self.auth).unwrap(), "9");
    }
}
/// loopback 也可能是 SSH bench 轉送，force 不得授權重置本機的同名板子。
#[test]
fn remote_loopback_session_never_resets_local_usb() {
    for force in [false, true] {
        let mut f = F::new();
        f.endpoint = "tcp://127.0.0.1:48700".into();
        let (rc, out) = f.run("", force, false, true);
        assert_ne!(rc, 0, "{out}");
        assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
        f.untouched();
    }
}
#[test]
fn unverified_peer_and_other_mount_namespace_are_zero_write() {
    for peer_pid in [None, Some(77)] {
        let mut f = F::new();
        f.peer_pid = peer_pid;
        let (rc, out) = f.run("", true, false, true);
        assert_ne!(rc, 0, "{out}");
        f.untouched();
    }
    let f = F::new();
    let ns = f.dir.path().join("proc/42/ns/mnt");
    std::fs::remove_file(&ns).unwrap();
    symlink("mnt:[2]", ns).unwrap();
    let (rc, out) = f.run("", true, false, true);
    assert_ne!(rc, 0, "{out}");
    f.untouched();
}
/// session 兩次都相同，仍不能把 A 的 session 套用到當下指向 B 的 by-id。
#[test]
fn attached_tty_mismatch_is_zero_write_even_with_force() {
    for force in [false, true] {
        let f = F::new();
        let old = f.dir.path().join("dev/ttyOLD");
        std::fs::write(&old, "").unwrap();
        let (rc, out) = f.run(&format!(r#", "attached_real_path":"{}""#, old.display()), force, false, true);
        assert_ne!(rc, 0, "{out}");
        assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
        f.untouched();
    }
}
#[test]
fn attached_tty_changed_in_final_state_is_zero_write() {
    let mut f = F::new();
    let old = f.dir.path().join("dev/ttyOLD");
    std::fs::write(&old, "").unwrap();
    f.current_extra = format!(r#", "attached_real_path":"{}""#, old.display());
    let (rc, out) = f.run("", true, false, true);
    assert_ne!(rc, 0, "{out}");
    f.untouched();
}
#[test]
fn attached_alias_with_same_inode_can_reset() {
    let f = F::new();
    let alias = f.dir.path().join("dev/attached-alias");
    std::fs::hard_link(f.dir.path().join("dev/ttyFAKE"), &alias).unwrap();
    let (rc, out) = f.run(&format!(r#", "attached_real_path":"{}""#, alias.display()), false, false, true);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(std::fs::read_to_string(&f.auth).unwrap(), "1");
}
#[test]
fn external_holder_using_another_name_is_zero_write() {
    let f = F::new();
    let alias = f.dir.path().join("dev/another-name");
    std::fs::hard_link(f.dir.path().join("dev/ttyFAKE"), &alias).unwrap();
    std::fs::create_dir_all(f.dir.path().join("proc/71/fd")).unwrap();
    symlink(alias, f.dir.path().join("proc/71/fd/3")).unwrap();
    let (rc, out) = f.run("", false, false, true);
    assert_ne!(rc, 0, "{out}");
    assert!(out.contains("USB_RESET_BUSY") && out.contains("71"), "{out}");
    f.untouched();
}
/// flasher 只開 ttyMCU、實體 tty 由 daemon 持有時，公開 FLASHING 仍必須擋下。
#[test]
fn flashing_with_only_daemon_uart_holder_is_zero_write() {
    let f = F::new();
    std::fs::create_dir_all(f.dir.path().join("proc/42/fd")).unwrap();
    symlink(f.dir.path().join("dev/ttyFAKE"), f.dir.path().join("proc/42/fd/3")).unwrap();
    std::fs::write(f.dir.path().join("dev/ttyMCU"), "").unwrap();
    std::fs::create_dir_all(f.dir.path().join("proc/71/fd")).unwrap();
    symlink(f.dir.path().join("dev/ttyMCU"), f.dir.path().join("proc/71/fd/3")).unwrap();
    let (rc, out) = f.run(",\"state\":\"FLASHING\"", false, false, true);
    assert_ne!(rc, 0, "{out}");
    assert!(out.contains("USB_RESET_BUSY"), "{out}");
    f.untouched();
}
#[test]
fn u2_cli_resets_locally_without_attach() {
    let f = F::new();
    let (rc, out) = f.run("", false, false, true);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("\"reenumerated\":true"));
    assert_eq!(std::fs::read_to_string(f.auth).unwrap(), "1");
}
#[test]
fn u3_busy_states_and_external_holder_are_zero_write() {
    for extra in [
        ",\"state\":\"READY\"",
        ",\"foreground_busy\":true",
        ",\"outstanding_commands\":1",
        ",\"interactive_session_id\":\"lease\"",
        ",\"console_count\":1",
    ] {
        let f = F::new();
        let (rc, out) = f.run(extra, false, false, false);
        assert_ne!(rc, 0);
        assert!(out.contains("USB_RESET_BUSY"), "{out}");
        f.untouched();
    }
    let f = F::new();
    std::fs::create_dir_all(f.dir.path().join("proc/99/fd")).unwrap();
    symlink(
        f.dir.path().join("dev/ttyFAKE"),
        f.dir.path().join("proc/99/fd/3"),
    )
    .unwrap();
    let (rc, out) = f.run("", false, false, false);
    assert_ne!(rc, 0);
    assert!(out.contains("99"), "{out}");
    f.untouched();
}
#[test]
fn u4_denied_only_suggests_same_cli_and_endpoint() {
    let f = F::new();
    RealFs.set_mode(&f.auth, 0o444).unwrap();
    let (rc, out) = f.run("", true, false, false);
    assert_ne!(rc, 0);
    assert!(out.contains("USB_RESET_PERMISSION_DENIED"));
    assert!(out.contains("sudo /bundle/bin/serialwrap --socket /fake/rpc.sock device usb-reset --selector COM0 --force"),"{out}");
    assert!(!out.contains("printf"));
    assert!(!out.contains("/sys/"));
    f.untouched();
}
#[test]
fn u5_stall_remaining_never_claims_recovery() {
    let f = F::new();
    let (rc, out) = f.run("", false, false, false);
    assert_ne!(rc, 0);
    assert!(out.contains("\"reenumerated\":true"), "{out}");
    assert!(out.contains("已重置，session 尚未恢復"));
    assert!(out.contains("TRANSPORT_STALL"));
}
#[test]
fn u6_missing_by_id_is_zero_write() {
    let f = F::new();
    std::fs::remove_file(&f.by).unwrap();
    let (rc, out) = f.run("", true, false, false);
    assert_ne!(rc, 0);
    assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
    f.untouched();
}
#[test]
fn u2_force_cannot_reset_after_by_id_retargets() {
    let f = F::new();
    let r = f.dir.path();
    let other = r.join("sys/devices/usb1/1-3");
    std::fs::create_dir_all(other.join("1-3:1.0/ttyOTHER")).unwrap();
    std::fs::create_dir_all(r.join("sys/class/tty/ttyOTHER")).unwrap();
    symlink(
        other.join("1-3:1.0/ttyOTHER"),
        r.join("sys/class/tty/ttyOTHER/device"),
    )
    .unwrap();
    symlink(&other, r.join("sys/bus/usb/devices/1-3")).unwrap();
    std::fs::write(other.join("devnum"), "17").unwrap();
    std::fs::write(other.join("authorized"), "9").unwrap();
    std::fs::write(r.join("dev/ttyOTHER"), "").unwrap();
    let (rc, out) = f.run("", true, true, false);
    assert_ne!(rc, 0);
    assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
    f.untouched();
    assert_eq!(
        std::fs::read_to_string(other.join("authorized")).unwrap(),
        "9",
        "被改指的另一塊有效 USB 板也必須零寫入"
    );
}

/// U3：共用的未綁定埠也要列出，force 只略過使用中保護。
#[test]
fn u3_shared_port_lists_names_and_force_is_explicit() {
    for force in [false, true] {
        let mut f = F::new();
        let r = f.dir.path();
        std::fs::create_dir_all(r.join("sys/class/tty/ttySIBLING")).unwrap();
        std::fs::create_dir_all(r.join("sys/devices/usb1/1-2/1-2:1.1/ttySIBLING")).unwrap();
        symlink(
            r.join("sys/devices/usb1/1-2/1-2:1.1/ttySIBLING"),
            r.join("sys/class/tty/ttySIBLING/device"),
        )
        .unwrap();
        f.extra_sessions.push(format!(
            r#"{{"com":"COM7","attached_real_path":"{}"}}"#,
            r.join("dev/ttySIBLING").display()
        ));
        let (rc, out) = f.run("", force, false, true);
        assert!(out.contains("ttySIBLING"), "{out}");
        assert!(out.contains("COM7"), "共用埠必須列出對應 session：{out}");
        if force {
            assert_eq!(rc, 0, "{out}");
        } else {
            assert_ne!(rc, 0);
            assert!(out.contains("USB_RESET_SHARED"));
            f.untouched();
        }
    }
}
#[test]
fn u3_primary_console_holder_blocks_but_empty_pty_does_not() {
    for opened in [false, true] {
        let f = F::new();
        let vtty = f.dir.path().join("dev/primary-console");
        std::fs::write(&vtty, "").unwrap();
        if opened {
            std::fs::create_dir_all(f.dir.path().join("proc/71/fd")).unwrap();
            symlink(&vtty, f.dir.path().join("proc/71/fd/6")).unwrap();
        }
        let (rc, out) = f.run(
            &format!(",\"console_count\":1,\"vtty\":\"{}\"", vtty.display()),
            false,
            false,
            true,
        );
        if opened {
            assert_ne!(rc, 0);
            assert!(out.contains("USB_RESET_BUSY"), "{out}");
            f.untouched();
        } else {
            assert_eq!(rc, 0, "{out}");
        }
    }
}
#[test]
fn u3_force_bypasses_usage_but_does_not_exclude_foreign_daemon() {
    let f = F::new();
    std::fs::create_dir_all(f.dir.path().join("proc/999/fd")).unwrap();
    symlink(
        f.dir.path().join("dev/ttyFAKE"),
        f.dir.path().join("proc/999/fd/4"),
    )
    .unwrap();
    let (rc,out)=f.run(",\"state\":\"READY\",\"outstanding_commands\":2,\"console_count\":1,\"interactive_session_id\":\"lease\"",true,false,true);
    assert_eq!(rc, 0, "{out}");
}
#[test]
fn u2_same_tty_reenumerated_before_write_is_zero_write() {
    let mut f = F::new();
    f.swap_generation = true;
    let (rc, out) = f.run("", true, false, false);
    assert_ne!(rc, 0);
    assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
    f.untouched();
}
#[test]
fn u5_old_by_id_without_reenumeration_is_not_success() {
    let mut f = F::new();
    f.enumerate = false;
    let (rc, out) = f.run("", false, false, true);
    assert_ne!(rc, 0);
    assert!(out.contains("\"reenumerated\":false"), "{out}");
    assert!(out.contains("USB_RESET_NOT_RECOVERED"));
    assert_eq!(std::fs::read_to_string(f.auth).unwrap(), "1");
}
#[test]
fn u4_permission_hint_preserves_absence_of_force() {
    let f = F::new();
    RealFs.set_mode(&f.auth, 0o444).unwrap();
    let (rc, out) = f.run("", false, false, false);
    assert_ne!(rc, 0);
    assert!(out.contains(
        "sudo /bundle/bin/serialwrap --socket /fake/rpc.sock device usb-reset --selector COM0"
    ));
    assert!(!out.contains("--force"));
    f.untouched();
}
#[test]
fn u6_non_usb_or_unreadable_sysfs_are_zero_write() {
    for missing in ["devnum", "bus-link"] {
        let f = F::new();
        let path = if missing == "devnum" {
            f.auth.with_file_name("devnum")
        } else {
            f.dir.path().join("sys/bus/usb/devices/1-2")
        };
        std::fs::remove_file(path).unwrap();
        let (rc, out) = f.run("", true, false, false);
        assert_ne!(rc, 0);
        assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
        f.untouched();
    }
}


/// U10：PID、namespace、掛載都相同的轉送程序仍不得重置本機板。
#[test]
fn u10_forwarder_with_matching_pid_and_namespaces_is_zero_write() {
    for program in ["/usr/bin/ssh", "/usr/bin/socat", "/opt/serialwrapd-proxy", "/opt/serialwrapd.old"] {
        for force in [false, true] {
            let f = F::new();
            let exe = f.dir.path().join("proc/42/exe");
            std::fs::remove_file(&exe).unwrap();
            symlink(program, &exe).unwrap();
            let (rc, out) = f.run("", force, false, true);
            assert_ne!(rc, 0, "{program}: {out}");
            assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
            f.untouched();
        }
    }
}
#[test]
fn u10_deleted_daemon_executable_still_allows_reset() {
    let f = F::new();
    let exe = f.dir.path().join("proc/42/exe");
    std::fs::remove_file(&exe).unwrap();
    symlink("/bundle/bin/serialwrapd (deleted)", &exe).unwrap();
    let (rc, out) = f.run("", false, false, true);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(std::fs::read_to_string(&f.auth).unwrap(), "1");
}
#[test]
fn u10_unreadable_executable_is_zero_write_even_with_force() {
    for force in [false, true] {
        let f = F::new();
        std::fs::remove_file(f.dir.path().join("proc/42/exe")).unwrap();
        let (rc, out) = f.run("", force, false, true);
        assert_ne!(rc, 0, "{out}");
        assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
        f.untouched();
    }
}
/// 首次核對成功後，取得最後狀態時換成轉送程序；最後核對必須擋住。
#[test]
fn u10_peer_program_changed_before_write_is_zero_write() {
    for force in [false, true] {
        let mut f = F::new();
        f.swap_program = true;
        let (rc, out) = f.run("", force, false, true);
        assert_ne!(rc, 0, "{out}");
        assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
        f.untouched();
    }
}
#[test]
fn u11_tcp_with_shared_local_usb_never_suggests_force() {
    let mut f = F::new();
    f.endpoint = "tcp://127.0.0.1:48700".into();
    let r = f.dir.path();
    let sibling = r.join("sys/devices/usb1/1-2/1-2:1.1/ttySIBLING");
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::create_dir_all(r.join("sys/class/tty/ttySIBLING")).unwrap();
    symlink(sibling, r.join("sys/class/tty/ttySIBLING/device")).unwrap();
    let (rc, out) = f.run("", false, false, true);
    assert_ne!(rc, 0, "{out}");
    assert!(out.contains("USB_RESET_UNAVAILABLE"), "{out}");
    assert!(!out.contains("--force"), "{out}");
    f.untouched();
}
#[test]
fn u12_fd_permission_denied_gives_full_sudo_command_and_zero_write() {
    for force in [false, true] {
        let f = F::new();
        let fd = f.dir.path().join("proc/71/fd");
        std::fs::create_dir_all(&fd).unwrap();
        RealFs.set_mode(&fd, 0).unwrap();
        let result = f.run("", force, false, true);
        // 在斷言之前恢復本測試目錄權限，讓 TempDir 能自行清除。
        RealFs.set_mode(&fd, 0o700).unwrap();
        let (rc, out) = result;
        assert_ne!(rc, 0, "{out}");
        assert!(out.contains("USB_RESET_PERMISSION_DENIED"), "{out}");
        let expected = format!("sudo /bundle/bin/serialwrap --socket /fake/rpc.sock device usb-reset --selector COM0{}",
            if force { " --force" } else { "" });
        assert!(out.contains(&expected), "{out}");
        assert_eq!(out.contains("--force"), force, "{out}");
        assert!(!out.contains("/sys/"), "{out}");
        f.untouched();
    }
}
#[test]
fn u12_transient_poll_read_error_does_not_prove_reenumeration() {
    let mut f = F::new();
    f.enumerate = false;
    f.poll_read_error = true;
    let (rc, out) = f.run("", false, false, true);
    assert_ne!(rc, 0, "{out}");
    assert!(out.contains("\"reenumerated\":false"), "{out}");
    assert!(out.contains("USB_RESET_NOT_RECOVERED"), "{out}");
    assert_eq!(std::fs::read_to_string(&f.auth).unwrap(), "1");
    assert_eq!(std::fs::read_to_string(f.auth.with_file_name("devnum")).unwrap(), "7");
}
