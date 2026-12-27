//! issue 414 情況表：只使用替身，不開任何真實 COM。
use sw_pal::traits::*;

#[test]
fn private_endpoint_is_bound_once_at_loopback_port_zero() {
    let factory = sw_pal::rpc_transport::NativeRpcListenerFactory;
    let listener = factory.bind(&EndpointSpec::Tcp { host: "127.0.0.1".into(), port: 0 },
        &ListenOptions { mode: 0o600, group: None, ensure_dir_mode: None }).unwrap();
    let Some(EndpointSpec::Tcp { host, port }) = listener.bound_endpoint() else { panic!("缺少實際 endpoint") };
    assert_eq!(host, "127.0.0.1");
    assert_ne!(port, 0);
    assert!(std::net::TcpListener::bind((host.as_str(), port)).is_err(), "端點公布時 listener 必須仍持有埠");
    let _peer = std::net::TcpStream::connect((host.as_str(), port)).unwrap();
    listener.close();
}

#[cfg(feature = "test-fakes")]
mod fake_cases {
    use super::*;
    use std::sync::{Arc, Mutex};
    use sw_pal::fakes::{FakeClock, FakeRegistry, FakeSerialBackend, FakeDeviceSource};
    use sw_pal::share_device::{ShareDevice, ShareSerial, ShareSource};
    fn cfg() -> SerialConfig { SerialConfig::from_uart_profile(115200, 8, "N", 1, "none", false) }
    fn guard() -> Arc<ShareDevice> { ShareDevice::new("COM5", FakeRegistry::new(vec![("usb", "COM5")], &[]), vec![], vec![]).unwrap() }

    #[test]
    fn excluded_target_fails_before_open() {
        for (ports, bt, excluded) in [
            (vec![("usb", "COM5")], vec![], vec!["com5".into()]),
            (vec![("usb", "COM5")], vec!["COM5"], vec![]),
            (vec![("\\Device\\BthModem0", "COM5")], vec![], vec![]),
            (vec![("usb", "COM5")], vec![], vec!["COM5".into(), "COM6".into()]),
        ] {
            assert!(ShareDevice::new("COM5", FakeRegistry::new(ports, &bt), excluded, vec![]).is_err());
        }
        let reg = FakeRegistry::new(vec![], &[]);
        reg.fail();
        assert!(ShareDevice::new("COM5", reg, vec![], vec![]).is_err(), "無法驗證排除條件時拒絕啟動");
    }
    #[test]
    fn all_open_attempts_stay_on_physical_com5() {
        let raw = FakeSerialBackend::new();
        let five = raw.add_device(r"\\.\COM5");
        let six = raw.add_device(r"\\.\COM6");
        let (cancel, stopped) = crossbeam_channel::bounded(0);
        let serial = ShareSerial::new(raw, guard(), FakeClock::new(), stopped);
        for name in ["COM6", r"\\.\COM6", "COM7", "COM05", "COM5/../COM6", "COM5\0"] {
            assert!(serial.open_exclusive(&DevicePath(name.into()), &cfg()).is_err());
        }
        assert_eq!(six.open_attempts(), 0);
        assert_eq!(five.open_attempts(), 0);
        assert!(serial.open_exclusive(&DevicePath(r"\\.\COM5".into()), &cfg()).is_ok(), "Windows 原生裝置名稱必須比對至 COM5");
        assert_eq!(five.open_attempts(), 1);
        drop(cancel);
    }
    #[test]
    fn all_open_attempts_stay_on_physical_com5_initial_and_rescan() {
        let devices = ["COM5", "COM6", "COM7"].map(|name| (name.into(), DeviceInfo::new(name, format!(r"\\.\{name}")))).to_vec();
        let (source, script) = FakeDeviceSource::new(devices[..2].to_vec());
        let mut source = ShareSource { inner: Box::new(source), guard: guard() };
        for _ in 0..3 {
            let scan = source.scan().unwrap();
            assert_eq!(scan.len(), 1);
            assert_eq!(scan[0].0, "COM5");
            script.set(devices.clone());
        }
    }
    #[test]
    fn all_open_attempts_stay_on_physical_com5_revokes_on_registry_failure() {
        let reg = FakeRegistry::new(vec![("usb", "COM5")], &[]);
        let guard = ShareDevice::new("COM5", reg.clone(), vec![], vec![]).unwrap();
        let (stop, stopped) = crossbeam_channel::bounded(1);
        guard.stop_on_invalidation(stop);
        reg.fail();
        let raw = FakeSerialBackend::new();
        let five = raw.add_device("COM5");
        let (cancel, cancelled) = crossbeam_channel::bounded(0);
        let serial = ShareSerial::new(raw, guard.clone(), FakeClock::new(), cancelled);
        assert!(serial.open_exclusive(&DevicePath("COM5".into()), &cfg()).is_err());
        assert_eq!(five.open_attempts(), 0);
        assert_eq!(stopped.try_recv(), Ok(()));
        let (source, _) = FakeDeviceSource::new(vec![("COM5".into(), DeviceInfo::new("COM5", "COM5"))]);
        assert!(ShareSource { inner: Box::new(source), guard }.scan().unwrap().is_empty());
        drop(cancel);
    }
    #[test]
    fn excluded_target_fails_before_open_when_usb_identity_cannot_be_proven() {
        use sw_pal::device_source::windows_usb::UsbExclusion;
        let reg = FakeRegistry::new(vec![("usb", "COM5")], &[]);
        assert!(ShareDevice::new("COM5", reg, vec![], vec![UsbExclusion {
            vid_pid: Some("10c4:ea60".into()), ..Default::default()
        }]).is_err());
    }
    struct Busy { times: Mutex<Vec<u64>>, clock: Arc<FakeClock>, raw: Arc<FakeSerialBackend> }
    impl SerialBackend for Busy {
        fn open_exclusive(&self, dev: &DevicePath, cfg: &SerialConfig) -> Result<Box<dyn SerialHandle>, OpenError> {
            let mut times = self.times.lock().unwrap();
            times.push(self.clock.mono_ns());
            if times.len() <= 7 { return Err(OpenError::Held(HolderReport { pids: vec![], holder_unknown: true, status: HolderScanStatus::Unsupported })); }
            self.raw.open_exclusive(dev, cfg)
        }
    }
    #[test]
    fn busy_then_free_attaches_selected_only() {
        let clock = FakeClock::new();
        let raw = FakeSerialBackend::new();
        raw.add_device("COM5");
        let busy = Arc::new(Busy { times: Mutex::new(Vec::new()), clock: clock.clone(), raw });
        let (cancel, stopped) = crossbeam_channel::bounded(0);
        let serial = ShareSerial::new(busy.clone(), guard(), clock, stopped);
        assert!(serial.open_exclusive(&DevicePath("COM5".into()), &cfg()).is_ok());
        let times = busy.times.lock().unwrap();
        let delays = times.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>();
        assert_eq!(delays, vec![100_000_000, 200_000_000, 400_000_000, 800_000_000, 1_600_000_000, 2_000_000_000, 2_000_000_000]);
        drop(cancel);
    }
    #[test]
    fn busy_then_free_stop_cancels_without_another_open() {
        let raw = FakeSerialBackend::new();
        let device = raw.add_device("COM5");
        let (cancel, stopped) = crossbeam_channel::bounded(0);
        drop(cancel);
        let serial = ShareSerial::new(raw, guard(), FakeClock::new(), stopped);
        assert!(serial.open_exclusive(&DevicePath("COM5".into()), &cfg()).is_err());
        assert_eq!(device.open_attempts(), 0);
    }
}

#[test]
fn private_root_rejects_linked_configuration_before_reading() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    sw_pal::share_root::validate(root.path()).unwrap();
    let linked = root.path().join("config.yaml");
    std::fs::hard_link(outside.path(), &linked).unwrap();
    assert!(sw_pal::share_root::validate(root.path()).is_err());
    std::fs::remove_file(linked).unwrap();
    sw_pal::share_root::validate(root.path()).unwrap();
}
