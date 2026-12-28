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

    /// 固定的假 PnP 快照；變更 instance 可模擬同號換板或查詢恢復。
    struct KnownRegistry(Mutex<Option<String>>);
    impl KnownRegistry { fn new() -> Arc<Self> { Arc::new(Self(Mutex::new(Some("BOARD_A".into())))) } }
    impl RegistryView for KnownRegistry {
        fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
            Ok(if key == SERIALCOMM_KEY { vec![("usb".into(), "COM5".into())] } else { vec![] })
        }
        fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
            Ok(if key.ends_with("\\Enum\\USB") { vec!["VID_10C4&PID_EA60".into()] }
                else if key.ends_with("\\USB\\VID_10C4&PID_EA60") { self.0.lock().unwrap().iter().cloned().collect() }
                else { vec![] })
        }
        fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
            Ok((key.contains("VID_10C4&PID_EA60") && key.ends_with("\\Device Parameters") && name == "PortName").then(|| "COM5".into()))
        }
        fn present_instances(&self) -> PalResult<Vec<String>> {
            Ok(self.0.lock().unwrap().iter().map(|id| format!("USB\\VID_10C4&PID_EA60\\{id}")).collect())
        }
    }
    /// 同一個守衛依步驟讀取空登錄或具身分的替換板快照。
    struct SnapshotRegistry(Mutex<Arc<dyn RegistryView + Sync>>);
    impl RegistryView for SnapshotRegistry {
        fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
            self.0.lock().unwrap().enum_values(key)
        }
        fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
            self.0.lock().unwrap().enum_subkeys(key)
        }
        fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
            self.0.lock().unwrap().query_string(key, name)
        }
        fn present_instances(&self) -> PalResult<Vec<String>> {
            self.0.lock().unwrap().present_instances()
        }
    }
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
    const BTHENUM: &str = r"HKLM\SYSTEM\CurrentControlSet\Enum\BTHENUM";
    const BT_SERIAL: &str = r"{00001101-0000-1000-8000-00805f9b34fb}_LOCALMFG&0002";
    const BT_NODE: &str = r"7&2f6c1b0a&0&A1B2C3D4E5F6_C00000000";
    /// 有藍牙裝置的電腦：COM7、COM9 是藍牙埠，另有一副沒有序列埠的耳機。埠名只在「裝置＼實例＼Device Parameters」；
    /// 實例下的 `Properties` 只有 SYSTEM 可讀。`denied` 是另外讀不到的機碼；登錄允許以完整路徑直接開啟子機碼，
    /// 所以上層讀不到時下層可能照樣讀得到，`below` 決定其下是否一併被拒。
    struct Bluetooth { denied: Option<String>, below: bool }
    impl Bluetooth {
        fn open<'a>(&self, key: &'a str) -> PalResult<Option<Vec<&'a str>>> {
            let below = |top: &str| key == top || key.strip_prefix(top).is_some_and(|rest| rest.starts_with('\\'));
            if key.contains(r"\Properties") || self.denied.as_deref().is_some_and(|top| if self.below { below(top) } else { key == top }) {
                return Err(PalError::plain(PalErrorKind::PermissionDenied, "存取被拒"));
            }
            Ok(below(BTHENUM).then(|| key[BTHENUM.len()..].split('\\').skip(1).collect()))
        }
    }
    impl RegistryView for Bluetooth {
        fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
            // 值的名稱看不出是藍牙，只能由 BTHENUM 得知。
            let rows = [(r"\Device\VCP0", "COM5"), (r"\Device\Serial3", "COM7"), (r"\Device\Serial4", "COM9")];
            Ok(if key == SERIALCOMM_KEY { rows.map(|(k, v)| (k.into(), v.into())).to_vec() } else { vec![] })
        }
        fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
            Ok(match self.open(key)?.as_deref() {
                Some([]) => vec!["{0000110b-0000-1000-8000-00805f9b34fb}_VID&0001004c".into(), BT_SERIAL.into()],
                Some([BT_SERIAL]) => vec![format!("{BT_NODE}0"), format!("{BT_NODE}1")],
                Some([_]) => vec![BT_NODE.into()],
                Some([_, _]) => vec!["Device Parameters".into(), "Properties".into()],
                _ => vec![],
            })
        }
        fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
            Ok(match self.open(key)?.as_deref() {
                Some([BT_SERIAL, node, "Device Parameters"]) if name == "PortName" => {
                    Some(if node.ends_with('0') && node.len() > BT_NODE.len() { "COM7" } else { "COM9" }.into())
                }
                _ => None,
            })
        }
    }
    fn select(com: &str, denied: Option<&str>, below: bool) -> PalResult<Arc<ShareDevice>> {
        ShareDevice::new(com, Arc::new(Bluetooth { denied: denied.map(str::to_string), below }), vec![], vec![])
    }
    /// 每台有藍牙裝置的 Windows 都有只有 SYSTEM 可讀的 `Properties`；它不含埠名，不得因此擋下其他 COM。
    #[test]
    fn a_bluetooth_adapter_with_system_only_properties_does_not_block_other_ports() {
        assert!(select("COM5", None, false).is_ok(), "不是藍牙埠");
        for com in ["COM7", "COM9"] {
            assert!(select(com, None, false).is_err(), "{com} 是藍牙埠，每個實例都要看到");
        }
    }
    /// 可能列出藍牙埠的每一層都必須讀得到，否則無法證明所選 COM 不是藍牙埠。
    #[test]
    fn excluded_target_fails_before_open_when_any_level_naming_bluetooth_ports_is_unreadable() {
        let device = format!(r"{BTHENUM}\{BT_SERIAL}");
        let instance = format!(r"{device}\{BT_NODE}1");
        for denied in [BTHENUM.to_string(), device, instance.clone(), format!(r"{instance}\Device Parameters")] {
            for below in [true, false] {
                for com in ["COM5", "COM7", "COM9"] {
                    let refused = select(com, Some(&denied), below).err().map(|e| e.py_message).unwrap_or_default();
                    assert!(refused.starts_with("SHARE_DEVICE_EXCLUDED"), "{denied} 讀不到（下層一併被拒：{below}）時不得開啟 {com}");
                    assert!(com != "COM5" || refused.ends_with(": registry"), "{denied}：{refused}");
                }
            }
        }
    }
    /// 沒有藍牙的電腦沒有這個機碼；真實登錄對不存在的機碼回空清單，不是錯誤。
    #[test]
    fn a_computer_without_bluetooth_has_no_bluetooth_ports() {
        let none = FakeRegistry::new(vec![("usb", "COM5")], &[]);
        assert!(none.enum_subkeys(BTHENUM).unwrap().is_empty());
        assert!(ShareDevice::new("COM5", none, vec![], vec![]).is_ok());
    }
    #[test]
    fn excluded_target_fails_before_open_for_both_physical_names() {
        for com in ["COM5", "com5"] {
            for excluded in ["COM5", r"\\.\COM5", r"\\.\com5"] {
                assert!(ShareDevice::new(com, FakeRegistry::new(vec![("usb", "COM5")], &[]),
                    vec![excluded.into()], vec![]).is_err(), "保留名稱 {excluded} 必須擋下 {com}");
            }
        }
    }
    #[test]
    fn all_open_attempts_stay_on_physical_com5_source_removal_revokes_generation() {
        let guard = guard();
        let (stop, stopped) = crossbeam_channel::bounded(1);
        guard.stop_on_invalidation(stop);
        let (source, _) = FakeDeviceSource::new(vec![]);
        assert!(ShareSource { inner: Box::new(source), guard: guard.clone() }.scan().unwrap().is_empty());
        assert!(guard.check().is_err(), "來源已觀察到拔除，登錄舊快照不得恢復世代");
        assert_eq!(stopped.try_recv(), Ok(()));
    }
    #[test]
    fn all_open_attempts_stay_on_physical_com5_source_only_seen_then_empty_revokes_before_replacement() {
        let reg = Arc::new(SnapshotRegistry(Mutex::new(FakeRegistry::new(vec![], &[]))));
        let guard = ShareDevice::new("COM5", reg.clone(), vec![], vec![]).unwrap();
        let (stop, stopped) = crossbeam_channel::bounded(1);
        guard.stop_on_invalidation(stop);
        let board = vec![("COM5".into(), DeviceInfo::new("COM5", "COM5"))];
        let (inner, script) = FakeDeviceSource::new(board.clone());
        let mut source = ShareSource { inner: Box::new(inner), guard: guard.clone() };
        assert!(reg.enum_values(SERIALCOMM_KEY).unwrap().is_empty(), "A 出現時登錄仍為空");
        assert_eq!(source.scan().unwrap().len(), 1, "登錄尚未看到 A，只有來源看到 A");
        script.set(vec![]);
        assert!(source.scan().unwrap().is_empty());
        assert_eq!(stopped.try_recv(), Ok(()), "空快照當下就必須通知停止");
        // 同號 B 晚到；不能把它當成這一世代的第一塊板。
        let replacement_registry = KnownRegistry::new();
        *replacement_registry.0.lock().unwrap() = Some("BOARD_B".into());
        *reg.0.lock().unwrap() = replacement_registry;
        script.set(board);
        // B 必須同時出現在來源與登錄，否則會誤靠登錄缺席擋下開埠。
        assert!(reg.enum_values(SERIALCOMM_KEY).unwrap().iter().any(|(_, com)| com == "COM5"),
            "替換板 B 的 COM5 必須已登記在 SERIALCOMM");
        let identities = sw_pal::device_source::windows_usb::read_usb_identities(&*reg);
        assert_eq!(identities.get("COM5").map(|id| id.instance.as_str()),
            Some(r"USB\VID_10C4&PID_EA60\BOARD_B"), "替換板 B 必須有可辨識的身分");
        let raw = FakeSerialBackend::new();
        let replacement = raw.add_device("COM5");
        let (_cancel, cancelled) = crossbeam_channel::bounded(0);
        let serial = ShareSerial::new(raw, guard, FakeClock::new(), cancelled);
        let opened = serial.open_exclusive(&DevicePath("COM5".into()), &cfg());
        assert_eq!(replacement.open_attempts(), 0, "B 的底層開埠次數必須為零");
        assert!(opened.is_err());
        assert!(source.scan().unwrap().is_empty(), "B 不得恢復已撤銷的世代");
    }
    #[test]
    fn all_open_attempts_stay_on_physical_com5_unknown_identity_never_adopts_replacement() {
        let reg = KnownRegistry::new();
        *reg.0.lock().unwrap() = None;
        let guard = ShareDevice::new("COM5", reg.clone(), vec![], vec![]).unwrap();
        *reg.0.lock().unwrap() = Some("BOARD_B".into());
        assert!(guard.check().is_err(), "已見過但未知的板不能把後來的身分當成首次識別");
    }
    #[test]
    fn all_open_attempts_stay_on_physical_com5_unknown_identity_cannot_reopen() {
        let raw = FakeSerialBackend::new();
        let five = raw.add_device("COM5");
        let (_cancel, stopped) = crossbeam_channel::bounded(0);
        let serial = ShareSerial::new(raw, guard(), FakeClock::new(), stopped);
        let first = serial.open_exclusive(&DevicePath("COM5".into()), &cfg()).unwrap();
        let (read, write, _, close) = first.split(); let _ = close.close(read, write);
        assert!(serial.open_exclusive(&DevicePath("COM5".into()), &cfg()).is_err());
        assert_eq!(five.open_attempts(), 1);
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
    const USB: &str = r"HKLM\SYSTEM\CurrentControlSet\Enum\USB";
    const FTDIBUS: &str = r"HKLM\SYSTEM\CurrentControlSet\Enum\FTDIBUS";
    const PNP: &str = "PnP 清單";
    /// COM5 是 CP210x，COM6 是 FTDI（序號要由 USB 父節點核對），COM7 沒有 USB 身分，COM8 是沒有序號的 CH340，
    /// 另有一台與序列埠無關的 USB 印表機。
    /// `denied` 是讀不到的機碼，只影響那一層；[`PNP`] 表示列舉不了在場裝置。
    struct UsbPorts { denied: String }
    impl UsbPorts {
        fn read<T>(&self, key: &str, found: T) -> PalResult<T> {
            if key == self.denied { Err(PalError::plain(PalErrorKind::PermissionDenied, "存取被拒")) } else { Ok(found) }
        }
    }
    impl RegistryView for UsbPorts {
        fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
            let rows = [(r"\Device\VCP0", "COM5"), (r"\Device\VCP1", "COM6"), (r"\Device\com0com10", "COM7"), (r"\Device\Serial2", "COM8")];
            self.read(key, if key == SERIALCOMM_KEY { rows.map(|(k, v)| (k.into(), v.into())).to_vec() } else { vec![] })
        }
        fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
            let below = |bus: &str| key.strip_prefix(bus).map(|rest| rest.trim_start_matches('\\').to_string());
            let names: &[&str] = match (below(USB).as_deref(), below(FTDIBUS).as_deref()) {
                (Some(""), _) => &["VID_10C4&PID_EA60", "VID_0403&PID_6001", "VID_1A86&PID_7523", "VID_04A9&PID_1909"],
                (Some("VID_10C4&PID_EA60"), _) => &["BOARD-A17"],
                (Some("VID_0403&PID_6001"), _) => &["FT9XYZ"],
                (Some("VID_1A86&PID_7523"), _) => &["5&1A2B3C&0&2"],
                (Some("VID_04A9&PID_1909"), _) => &["PRINTER"],
                (_, Some("")) => &["VID_0403+PID_6001+FT9XYZA"],
                (_, Some("VID_0403+PID_6001+FT9XYZA")) => &["0000"],
                _ => &[],
            };
            self.read(key, names.iter().map(|n| n.to_string()).collect())
        }
        fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
            let port = |board: &str, com: &str| (name == "PortName" && key.contains(board)).then(|| com.to_string());
            let place = (name == "LocationInformation" && key.ends_with("BOARD-A17")).then(|| "Port_#0002.Hub_#0001".to_string());
            self.read(key, port("BOARD-A17", "COM5").or(port("FTDIBUS", "COM6")).or(port("5&1A2B3C&0&2", "COM8")).or(place))
        }
        fn present_instances(&self) -> PalResult<Vec<String>> {
            self.read(PNP, [r"USB\VID_10C4&PID_EA60\BOARD-A17", r"USB\VID_0403&PID_6001\FT9XYZ", r"USB\VID_04A9&PID_1909\PRINTER",
                r"USB\VID_1A86&PID_7523\5&1A2B3C&0&2", r"FTDIBUS\VID_0403+PID_6001+FT9XYZA\0000"].map(String::from).to_vec())
        }
    }
    /// 情況表〈USB 身分〉：讀得到但沒有身分，與根本讀不到，是兩種不同的拒絕。
    #[test]
    fn an_unreadable_usb_registry_is_not_mistaken_for_a_port_without_identity() {
        use sw_pal::device_source::windows_usb::UsbExclusion;
        let other = UsbExclusion { vid_pid: Some("ffff:0001".into()), ..Default::default() };
        let by_serial = UsbExclusion { serial: Some("ft9xyz".into()), ..Default::default() };
        let by_place = UsbExclusion { location: Some("port_#0002.hub_#0001".into()), ..Default::default() };
        let elsewhere = UsbExclusion { vid_pid: Some("ffff:0001".into()), ..by_place.clone() };
        let board = format!(r"{USB}\VID_10C4&PID_EA60");
        let printer_node = format!(r"{USB}\VID_04A9&PID_1909\PRINTER");
        let printer = format!(r"{printer_node}\Device Parameters");
        let own_node = format!(r"{USB}\VID_1A86&PID_7523\5&1A2B3C&0&2");
        // COM6 自己沒有位置時，改用 USB 父節點的位置；兩個節點都與它有關。
        let channel_node = format!(r"{FTDIBUS}\VID_0403+PID_6001+FT9XYZA\0000");
        let parent_node = format!(r"{USB}\VID_0403&PID_6001\FT9XYZ");
        let mut wrong = Vec::new();
        for (com, rule, denied, wanted) in [
            // 都讀得到。
            ("COM5", Some(&other), String::new(), ""), ("COM7", Some(&other), String::new(), "identity"),
            ("COM6", Some(&by_serial), String::new(), "rule"), ("COM5", Some(&by_place), String::new(), "rule"),
            // 所選 COM 的身分讀不到：每一層都要分辨得出來。
            ("COM5", Some(&other), PNP.into(), "registry"), ("COM5", Some(&other), USB.into(), "registry"),
            ("COM5", Some(&other), board.clone(), "registry"), ("COM6", Some(&other), FTDIBUS.into(), "registry"),
            ("COM5", Some(&other), format!(r"{board}\BOARD-A17\Device Parameters"), "registry"),
            // 認得出是哪一塊，但規則要比對的欄位讀不到：不能當成沒有命中。
            ("COM6", Some(&by_serial), USB.into(), "registry"), ("COM5", Some(&by_place), format!(r"{board}\BOARD-A17"), "registry"),
            // 與判斷無關的裝置讀不到，不影響認得出身分的埠；認不出的埠則無法證明那不是它。
            ("COM5", Some(&other), printer.clone(), ""), ("COM7", Some(&other), printer.clone(), "registry"),
            // CH340 本來就沒有序號，不是讀不到；規則的其他欄位已經不符時，缺的欄位也不影響結果。
            ("COM8", Some(&by_serial), printer.clone(), ""), ("COM8", Some(&elsewhere), printer.clone(), ""),
            // 只有所選 COM 自己的欄位讀不到才算；已查明沒有值的欄位不受別的裝置影響。
            ("COM8", Some(&by_place), String::new(), ""), ("COM8", Some(&by_place), printer.clone(), ""),
            ("COM8", Some(&by_place), printer_node.clone(), ""), ("COM8", Some(&by_place), own_node, "registry"),
            ("COM6", Some(&by_place), printer_node.clone(), ""), ("COM6", Some(&by_place), board.clone(), ""),
            ("COM6", Some(&by_place), channel_node, "registry"), ("COM6", Some(&by_place), parent_node, "registry"),
            // 沒有身分的埠：別的裝置只有位置讀不到，不會把它的身分藏起來。
            ("COM7", Some(&other), printer_node, "identity"),
            // 沒有規則就不需要身分。
            ("COM5", None, PNP.into(), ""), ("COM7", None, USB.into(), ""),
        ] {
            let said = ShareDevice::new(com, Arc::new(UsbPorts { denied: denied.clone() }), vec![], rule.cloned().into_iter().collect())
                .err().map(|e| e.py_message.trim_start_matches("SHARE_DEVICE_EXCLUDED: ").to_string()).unwrap_or_default();
            if said != wanted { wrong.push(format!("{com} 讀不到 {denied:?}：應為 {wanted:?}，實際 {said:?}")); }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
    /// 選定的是 A，daemon 啟動時讀不到 USB 登錄：說的是讀不到，不是換了板子。
    #[test]
    fn an_unreadable_usb_registry_is_not_mistaken_for_another_board() {
        let chosen = |denied: &str, instance: &str| ShareDevice::expecting("COM5", Arc::new(UsbPorts { denied: denied.into() }), vec![], vec![],
            Some(instance.into())).err().map(|e| e.py_message).unwrap_or_default();
        const A: &str = r"USB\VID_10C4&PID_EA60\BOARD-A17";
        assert_eq!(chosen("", A), "", "對照：就是選定的那一塊");
        assert_eq!(chosen("", r"USB\VID_10C4&PID_EA60\BOARD-B22"), "SHARE_DEVICE_EXCLUDED: changed");
        for denied in [PNP, USB] { assert_eq!(chosen(denied, A), "SHARE_DEVICE_EXCLUDED: registry", "{denied}"); }
    }
    /// 換板情況表：登錄快照以字串表示（空字串＝沒有這個 COM，`?`＝有 COM 但認不出身分，其餘為板名）。
    fn snapshot(board: &str) -> Arc<dyn RegistryView + Sync> {
        if board.is_empty() { return FakeRegistry::new(vec![], &[]); }
        let reg = KnownRegistry::new();
        *reg.0.lock().unwrap() = (board != "?").then(|| board.into());
        reg
    }
    fn usb(board: &str) -> sw_pal::device_source::windows_usb::UsbIdentity {
        sw_pal::device_source::windows_usb::read_usb_identities(&*snapshot(board)).remove("COM5").unwrap()
    }
    type Change = Arc<Mutex<Option<&'static str>>>;
    /// 列舉期間登錄才變動的來源；`change` 是列舉結束前的一刻要換上的登錄快照。
    struct Racing { inner: FakeDeviceSource, reg: Arc<SnapshotRegistry>, change: Change }
    impl DeviceSource for Racing {
        fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
            let found = self.inner.scan()?;
            if let Some(board) = self.change.lock().unwrap().take() { *self.reg.0.lock().unwrap() = snapshot(board); }
            Ok(found)
        }
    }
    /// 開埠途中登錄才變動的序列埠。
    struct SwapOnOpen { raw: Arc<FakeSerialBackend>, reg: Arc<SnapshotRegistry>, change: Change }
    impl SerialBackend for SwapOnOpen {
        fn open_exclusive(&self, dev: &DevicePath, cfg: &SerialConfig) -> Result<Box<dyn SerialHandle>, OpenError> {
            let opened = self.raw.open_exclusive(dev, cfg);
            if let Some(board) = self.change.lock().unwrap().take() { *self.reg.0.lock().unwrap() = snapshot(board); }
            opened
        }
    }
    struct Swap {
        reg: Arc<SnapshotRegistry>, guard: Arc<ShareDevice>, stopped: crossbeam_channel::Receiver<()>,
        found: sw_pal::fakes::FakeDeviceScript, source: ShareSource, during_scan: Change, during_open: Change,
        raw: Arc<FakeSerialBackend>, five: sw_pal::fakes::FakeDevice, serial: ShareSerial,
        _cancel: crossbeam_channel::Sender<()>,
    }
    impl Swap {
        fn starting_with(board: &str) -> Self {
            let reg = Arc::new(SnapshotRegistry(Mutex::new(snapshot(board))));
            let guard = ShareDevice::new("COM5", reg.clone(), vec![], vec![]).unwrap();
            Self::guarded(reg, guard)
        }
        /// 使用者選定 `chosen` 之後，daemon 啟動時登錄上是 `now`。
        fn chosen_then(chosen: &str, now: &str) -> PalResult<Self> {
            let reg = Arc::new(SnapshotRegistry(Mutex::new(snapshot(now))));
            let instance = if chosen == "?" { String::new() } else { usb(chosen).instance };
            ShareDevice::expecting("COM5", reg.clone(), vec![], vec![], Some(instance)).map(|guard| Self::guarded(reg, guard))
        }
        fn guarded(reg: Arc<SnapshotRegistry>, guard: Arc<ShareDevice>) -> Self {
            let (stop, stopped) = crossbeam_channel::bounded(1);
            guard.stop_on_invalidation(stop);
            let (inner, found) = FakeDeviceSource::new(vec![]);
            let (during_scan, during_open) = (Change::default(), Change::default());
            let source = ShareSource { inner: Box::new(Racing { inner, reg: reg.clone(), change: during_scan.clone() }), guard: guard.clone() };
            let raw = FakeSerialBackend::new();
            let five = raw.add_device("COM5");
            let (_cancel, cancelled) = crossbeam_channel::bounded(0);
            let slow = Arc::new(SwapOnOpen { raw: raw.clone(), reg: reg.clone(), change: during_open.clone() });
            let serial = ShareSerial::new(slow, guard.clone(), FakeClock::new(), cancelled);
            Self { reg, guard, stopped, found, source, during_scan, during_open, raw, five, serial, _cancel }
        }
        fn registry(&self, board: &str) { *self.reg.0.lock().unwrap() = snapshot(board); }
        /// 來源看到 COM5；`carried` 是來源自己帶出的身分，`later` 是列舉期間登錄換成的快照。
        fn scan(&mut self, carried: Option<&str>, later: Option<&'static str>) -> usize {
            let mut five = DeviceInfo::new("COM5", r"\\.\COM5");
            five.usb = carried.map(usb);
            self.found.set(vec![("COM5".into(), five)]);
            *self.during_scan.lock().unwrap() = later;
            self.source.scan().unwrap().len()
        }
        fn open(&self) -> bool { self.serial.open_exclusive(&DevicePath("COM5".into()), &cfg()).is_ok() }
        /// 替換板已在場：掃描要當成拔除、開埠要在進入底層之前被拒、daemon 要收到停止通知。
        fn assert_replacement_never_opened(mut self) {
            let before = self.five.open_attempts();
            assert!(!self.open(), "不能證明是同一塊板時不得開埠");
            assert_eq!(self.five.open_attempts(), before, "替換板的底層開埠次數必須為零");
            assert_eq!(self.scan(None, None), 0);
            assert_eq!(self.stopped.try_recv(), Ok(()));
            assert!(self.guard.check().is_err());
        }
        fn assert_share_continues(mut self) {
            assert!(self.open(), "正常啟動不得被當成換板");
            assert_eq!(self.five.open_attempts(), 1);
            assert_eq!(self.scan(None, None), 1);
            assert!(self.stopped.try_recv().is_err());
        }
    }
    #[test]
    fn board_identified_from_the_start_is_shared() {
        let mut swap = Swap::starting_with("BOARD_A");
        assert_eq!(swap.scan(None, None), 1);
        swap.assert_share_continues();
    }
    #[test]
    fn board_seen_first_by_registry_is_shared() {
        let swap = Swap::starting_with("");
        swap.registry("BOARD_A");
        swap.assert_share_continues();
    }
    #[test]
    fn late_registry_identity_in_the_same_scan_is_a_normal_start() {
        let mut swap = Swap::starting_with("");
        assert_eq!(swap.scan(None, Some("BOARD_A")), 1, "同一輪列舉中登錄才出現，屬於同一塊板");
        swap.assert_share_continues();
    }
    #[test]
    fn identity_carried_by_source_bridges_a_late_registry() {
        let mut swap = Swap::starting_with("");
        assert_eq!(swap.scan(Some("BOARD_A"), None), 1);
        swap.registry("BOARD_A");
        swap.assert_share_continues();
    }
    #[test]
    fn board_without_any_identity_is_shared_once() {
        let mut swap = Swap::starting_with("");
        assert_eq!(swap.scan(None, Some("?")), 1);
        swap.assert_share_continues();
    }
    #[test]
    fn replacement_after_unidentified_sighting_is_never_opened() {
        // 來源見到 A 時登錄還沒有這個 COM；A 換成同號的 B，中間沒有任何空快照。
        let mut swap = Swap::starting_with("");
        assert_eq!(swap.scan(None, None), 1);
        swap.registry("BOARD_B");
        swap.assert_replacement_never_opened();
    }
    #[test]
    fn identity_that_appears_after_the_sighting_round_cannot_be_proven() {
        // 與上一列的觀察完全相同，只有事實不同；無從區分，因此採保守做法（docs/share.md）。
        let mut swap = Swap::starting_with("");
        assert_eq!(swap.scan(None, None), 1);
        swap.registry("BOARD_A");
        swap.assert_replacement_never_opened();
    }
    #[test]
    fn replacement_after_same_scan_identity_is_never_opened() {
        let mut swap = Swap::starting_with("");
        assert_eq!(swap.scan(None, Some("BOARD_A")), 1);
        swap.registry("BOARD_B");
        swap.assert_replacement_never_opened();
    }
    #[test]
    fn replacement_of_board_identified_only_by_source_is_never_opened() {
        let mut swap = Swap::starting_with("");
        assert_eq!(swap.scan(Some("BOARD_A"), None), 1);
        swap.registry("BOARD_B");
        swap.assert_replacement_never_opened();
    }
    #[test]
    fn replacement_reported_by_source_before_registry_is_never_opened() {
        let mut swap = Swap::starting_with("BOARD_A");
        assert_eq!(swap.scan(Some("BOARD_A"), None), 1);
        assert_eq!(swap.scan(Some("BOARD_B"), None), 0, "登錄還是舊快照，但來源已指出是另一塊板");
        swap.assert_replacement_never_opened();
    }
    #[test]
    fn replacement_during_the_first_scan_is_never_opened() {
        let mut swap = Swap::starting_with("");
        // 來源帶出的身分是 A，列舉結束時登錄已是 B；記住的必須是來源看到的那一塊。
        assert_eq!(swap.scan(Some("BOARD_A"), Some("BOARD_B")), 0);
        swap.assert_replacement_never_opened();
    }
    #[test]
    fn replacement_while_opening_returns_no_handle() {
        let mut swap = Swap::starting_with("BOARD_A");
        assert_eq!(swap.scan(None, None), 1);
        *swap.during_open.lock().unwrap() = Some("BOARD_B");
        assert!(!swap.open(), "開埠途中換板時不得交出 handle");
        assert!(swap.raw.open_exclusive(&DevicePath("COM5".into()), &cfg()).is_ok(), "不採用的 handle 必須已關閉");
        swap.assert_replacement_never_opened();
    }
    #[test]
    fn replacement_after_an_open_without_any_sighting_is_never_opened() {
        // 兩邊都還沒有這個 COM 時就嘗試開埠：之後才出現的身分不屬於這次嘗試。
        let swap = Swap::starting_with("");
        let _ = swap.open();
        swap.registry("BOARD_B");
        swap.assert_replacement_never_opened();
    }
    /// 情況表〈選定之後、隔離 daemon 啟動之前換板〉：建立守衛時就要是選定的那一塊，否則不啟動，也就零開埠。
    #[test]
    fn only_the_chosen_board_may_start_the_share() {
        for (chosen, now, starts) in [
            ("BOARD_A", "BOARD_A", true), ("BOARD_A", "", false), ("BOARD_A", "BOARD_B", false), ("BOARD_A", "?", false),
            ("?", "?", true), ("?", "", false), ("?", "BOARD_B", false),
        ] {
            let started = Swap::chosen_then(chosen, now);
            assert_eq!(started.is_ok(), starts, "選定 {chosen:?}，啟動時 {now:?}");
            if let Ok(swap) = started { swap.assert_share_continues(); }
        }
    }
    #[test]
    fn a_board_that_replaces_the_chosen_one_later_is_never_opened() {
        for (chosen, later) in [("BOARD_A", "BOARD_B"), ("BOARD_A", ""), ("?", "BOARD_B"), ("?", "")] {
            let swap = Swap::chosen_then(chosen, chosen).ok().unwrap();
            swap.registry(later);
            swap.assert_replacement_never_opened();
        }
    }
    #[test]
    fn an_unreadable_choice_is_refused_instead_of_ignored() {
        use sw_pal::share_device::{chosen_in, CHOSEN_FILE};
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(CHOSEN_FILE);
        assert!(matches!(chosen_in(root.path()), Ok(None)), "沒有這個檔案：由第一次看到的板決定");
        for text in ["", r"USB\VID_10C4&PID_EA60\BOARD_A"] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(chosen_in(root.path()).ok().flatten().as_deref(), Some(text));
        }
        std::fs::write(&file, b"\xff\xfe").unwrap();
        assert!(chosen_in(root.path()).is_err(), "內容不是文字");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(chosen_in(root.path()).is_err(), "讀不到內容");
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
        let serial = ShareSerial::new(busy.clone(), ShareDevice::new("COM5", KnownRegistry::new(), vec![], vec![]).unwrap(), clock, stopped);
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

#[cfg(feature = "test-fakes")]
#[test]
fn pick_com_cancel_opens_nothing_when_report_pipe_is_read_end() {
    let (read, writer) = sw_pal::share_pipe::test_pipe().unwrap();
    #[cfg(unix)]
    let raw = { use std::os::fd::AsRawFd; read.as_raw_fd() as u64 };
    #[cfg(windows)]
    let raw = { use std::os::windows::io::AsRawHandle; read.as_raw_handle() as usize as u64 };
    let accepted = sw_pal::share_pipe::SharePipe::inherited(raw).is_ok();
    // 失敗的實作若接管讀端，避免測試再次關閉已移交的 handle。
    if accepted { std::mem::forget(read); }
    drop(sw_pal::share_pipe::SharePipe::inherited(writer).unwrap());
    assert!(!accepted, "回報 pipe 讀端必須在初掃前被拒絕");
}
