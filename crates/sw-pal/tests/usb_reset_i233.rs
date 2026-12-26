//! issue 233：T4、T5、T7、T8。所有寫入只指向本測試建立的假 sysfs。
#![cfg(unix)]
use sw_pal::device_source::usb_posix::SysfsUsbTopology;
use std::os::unix::fs::{symlink, PermissionsExt};
fn fixture() -> (tempfile::TempDir, SysfsUsbTopology, std::path::PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let dev = d.path().join("devices/usb1/1-2");
    std::fs::create_dir_all(dev.join("1-2:1.0/ttyFAKE")).unwrap();
    std::fs::create_dir_all(d.path().join("class/tty/ttyFAKE")).unwrap();
    std::fs::create_dir_all(d.path().join("bus/usb/devices")).unwrap();
    symlink(dev.join("1-2:1.0/ttyFAKE"), d.path().join("class/tty/ttyFAKE/device")).unwrap();
    symlink(&dev, d.path().join("bus/usb/devices/1-2")).unwrap();
    let auth = dev.join("authorized");
    std::fs::write(&auth, "1").unwrap();
    std::fs::write(dev.join("devnum"), "7\n").unwrap();
    let usb = SysfsUsbTopology::with_root(d.path());
    (d, usb, auth)
}
#[test]
fn t4_only_explicit_reset_toggles_authorized() {
    let (_d, usb, auth) = fixture();
    let mut reset = usb.prepare_reset("/dev/ttyFAKE").unwrap();
    assert_eq!(std::fs::read_to_string(&auth).unwrap(), "1");
    assert_eq!(reset.busid(), "1-2");
    reset.reset().unwrap();
    assert_eq!(std::fs::read_to_string(auth).unwrap(), "1");
}
#[test]
fn t5_permission_denied_changes_nothing_and_gives_exact_sudo_command() {
    let (_d, usb, auth) = fixture();
    std::fs::set_permissions(&auth, std::fs::Permissions::from_mode(0o444)).unwrap();
    let err = usb.prepare_reset("/dev/ttyFAKE").err().unwrap();
    assert_eq!(err.code, "USB_RESET_PERMISSION_DENIED");
    assert!(!err.message.contains("sudo"));
    assert!(!err.message.contains("/sys"));
    assert_eq!(err.exit_code, 1);
    assert_eq!(std::fs::read_to_string(auth).unwrap(), "1");
}
#[test]
fn t7_non_usb_and_missing_sysfs_fail_without_guessing() {
    let (d, usb, auth) = fixture();
    assert!(usb.prepare_reset("/dev/ttyMISSING").is_err());
    assert!(usb.prepare_reset("COM20").is_err());
    std::fs::remove_file(d.path().join("class/tty/ttyFAKE/device")).unwrap();
    assert!(usb.prepare_reset("/dev/ttyFAKE").is_err());
    assert_eq!(std::fs::read_to_string(auth).unwrap(), "1");
}
#[test]
fn t8_rejects_topology_escape_and_wrong_usb_device() {
    let (d, usb, auth) = fixture();
    let other = tempfile::tempdir().unwrap();
    std::fs::remove_file(d.path().join("bus/usb/devices/1-2")).unwrap();
    symlink(other.path(), d.path().join("bus/usb/devices/1-2")).unwrap();
    assert!(usb.prepare_reset("/dev/ttyFAKE").is_err());
    assert!(usb.prepare_reset("/dev/../../etc/passwd").is_err());
    assert_eq!(std::fs::read_to_string(auth).unwrap(), "1");
}

/// T8：預檢後連結或 authorized 換成別的 inode，也不能寫入替換物。
#[test]
fn t8_prepared_reset_rejects_replaced_attribute() {
    let (_d, usb, auth) = fixture();
    let mut reset = usb.prepare_reset("/dev/ttyFAKE").unwrap();
    let saved = auth.with_extension("saved");
    std::fs::rename(&auth, &saved).unwrap();
    std::fs::write(&auth, "9").unwrap();
    assert!(reset.reset().is_err());
    assert_eq!(std::fs::read_to_string(auth).unwrap(), "9");
    assert_eq!(std::fs::read_to_string(saved).unwrap(), "1");
}

/// T6：同 USB 的第二個 tty 尚未建立 session，也必須識別為共用裝置。
#[test]
fn t6_topology_counts_unbound_sibling_ports() {
    let (d, usb, _auth) = fixture();
    let sibling = d.path().join("devices/usb1/1-2/1-2:1.1/ttyOTHER");
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::create_dir_all(d.path().join("class/tty/ttyOTHER")).unwrap();
    symlink(sibling, d.path().join("class/tty/ttyOTHER/device")).unwrap();
    let reset = usb.prepare_reset("/dev/ttyFAKE").unwrap();
    assert_eq!(reset.ports(), &["/dev/ttyFAKE", "/dev/ttyOTHER"]);
}

/// 以測試自己的 Unix listener 驗證核心 peer PID，不接觸 daemon、sysfs 或 tty。
#[cfg(target_os = "linux")]
#[test]
fn local_unix_peer_pid_comes_from_kernel() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peer.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let p = sw_pal::native();
    let stream = p.rpc.connect(&sw_pal::traits::EndpointSpec::Unix(path.into_os_string()),
        sw_pal::traits::SockTimeout::Blocking(std::time::Duration::from_secs(1))).unwrap();
    assert_eq!(stream.local_peer_pid(), Some(std::process::id()));
}
