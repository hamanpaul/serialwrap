//! issue 414 W5：分享端的選埠、私有設定、固定 console、參數與 RX 紀錄處置；不開任何序列埠。
use std::{
    fs,
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};
use sw_pal::{device_source::windows_usb::UsbIdentity, traits::SERIALCOMM_KEY, PalError, PalErrorKind, PalResult, RegistryView};
use sw_proto::pyjson::PyInt;
use sw_share::host::{
    options::{parse, Command, LogChoice, Start},
    record::{Home, Journal},
    relay::Relay,
    target::{self, Exclusions},
};

/// COM5、COM8 是有序號的 USB 埠，COM6 是藍牙埠，COM22／COM23 是虛擬 console 對。
#[derive(Default)]
struct Ports {
    broken: bool,
    /// 序列埠清單讀得到，但藍牙裝置的登錄資料讀不到。
    hidden: bool,
    /// 列舉不了的 USB 機碼（結尾相符）。
    unread: Option<&'static str>,
}
const ENUM: &str = "HKLM\\SYSTEM\\CurrentControlSet\\Enum";
impl RegistryView for Ports {
    fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
        if self.broken {
            return Err(PalError::plain(PalErrorKind::Io, "登錄不可讀"));
        }
        let rows: &[(&str, &str)] = &[("\\Device\\VCP1", "COM8"), ("\\Device\\VCP0", "COM5"),
            ("\\Device\\BthModem0", "COM6"), ("\\Device\\com0com10", "COM22"), ("\\Device\\com0com20", "COM23")];
        Ok(if key == SERIALCOMM_KEY { rows.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() } else { vec![] })
    }
    fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
        if self.hidden && key.contains("BTHENUM") {
            return Err(PalError::plain(PalErrorKind::PermissionDenied, r"拒絕存取 C:\Users\someone"));
        }
        if self.unread.is_some_and(|end| key.ends_with(end)) {
            return Err(PalError::plain(PalErrorKind::PermissionDenied, "拒絕存取"));
        }
        Ok(if key == format!("{ENUM}\\USB") {
            vec!["VID_10C4&PID_EA60".into(), "VID_0403&PID_6001".into()]
        } else if key == format!("{ENUM}\\USB\\VID_10C4&PID_EA60") {
            vec!["BOARD-A17".into()]
        } else if key == format!("{ENUM}\\USB\\VID_0403&PID_6001") {
            vec!["FT9XYZ".into()]
        } else {
            vec![]
        })
    }
    fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
        Ok(match (key.contains("BOARD-A17"), key.contains("FT9XYZ"), name) {
            (true, _, "PortName") => Some("COM5".into()),
            (_, true, "PortName") => Some("COM8".into()),
            _ => None,
        })
    }
    fn present_instances(&self) -> PalResult<Vec<String>> {
        Ok(vec!["USB\\VID_10C4&PID_EA60\\BOARD-A17".into(), "USB\\VID_0403&PID_6001\\FT9XYZ".into()])
    }
}
fn ports() -> Arc<dyn RegistryView + Sync> {
    Arc::new(Ports::default())
}
const CONFIG: &str = "windows:\n  exclude_coms: [COM8]\n  serial_console:\n    DUT:\n      console_port: COM22\n      peer_port: COM23\n";

#[test]
fn pick_com_cancel_opens_nothing_and_lists_only_shareable_ports() {
    let rules = target::exclusions(Some(CONFIG)).unwrap();
    assert_eq!(target::names(&target::candidates(&ports(), &rules).unwrap()), "COM5");
    let open = target::candidates(&ports(), &Exclusions::default()).unwrap();
    assert_eq!(target::names(&open), "COM5、COM8、COM22、COM23", "依編號排序，藍牙埠不列入");
    assert_eq!(target::pick("com8\r\n", &open).as_ref(), Some(&open[1]));
    assert_eq!(target::pick(" 1 \n", &open).as_ref(), Some(&open[0]));
    for cancelled in ["", "\n", "q\n", "0\n", "5\n", "COM6\n", "COM9\n", "COM05\n", "\\\\.\\COM5\n"] {
        assert_eq!(target::pick(cancelled, &open), None, "{cancelled:?}");
    }
    // 每一列都帶著列出當時看到的裝置；沒有 USB 身分的埠為空。
    let boards: Vec<_> = open.iter().map(|port| port.board.as_ref().and_then(|b| b.serial.as_deref())).collect();
    assert_eq!(boards, [Some("BOARD-A17"), Some("FT9XYZ"), None, None]);
    assert_eq!(target::check("COM5", &ports(), &rules).unwrap(), open[0]);
}
#[test]
fn excluded_target_fails_before_open_with_reason() {
    let rules = target::exclusions(Some(CONFIG)).unwrap();
    assert_eq!(target::check("com5", &ports(), &rules).unwrap().com, "COM5");
    for excluded in ["COM8", "COM22", "COM23", "COM6"] {
        assert_eq!(target::check(excluded, &ports(), &rules).unwrap_err().code, "SHARE_DEVICE_EXCLUDED", "{excluded}");
    }
    let usb = target::exclusions(Some("windows:\n  exclude_usb: [{vid_pid: '10c4:ea60'}]\n")).unwrap();
    assert_eq!(target::check("COM5", &ports(), &usb).unwrap_err().code, "SHARE_DEVICE_EXCLUDED");
    assert_eq!(target::check("COM8", &ports(), &usb).unwrap().com, "COM8");
    let absent = target::check("COM9", &ports(), &rules).unwrap_err();
    assert_eq!(absent.code, "DEVICE_NOT_FOUND");
    assert!(absent.message.contains("COM5"), "{}", absent.message);
    let broken: Arc<dyn RegistryView + Sync> = Arc::new(Ports { broken: true, ..Ports::default() });
    assert_eq!(target::check("COM5", &broken, &rules).unwrap_err().code, "SHARE_DEVICE_EXCLUDED");
}
/// 使用者要看得出是哪一種拒絕，才知道該改設定、換埠還是檢查權限。
#[test]
fn each_refusal_before_the_share_says_why() {
    let usb = "windows:\n  exclude_usb: [{vid_pid: '10c4:ea60'}]\n";
    for (com, config, says) in [
        ("COM8", CONFIG, "排除規則"), ("COM22", CONFIG, "排除規則"), ("COM5", usb, "排除規則"),
        ("COM6", CONFIG, "藍牙"), ("COM22", usb, "沒有 USB 身分"),
    ] {
        let refused = target::check(com, &ports(), &target::exclusions(Some(config)).unwrap()).unwrap_err();
        assert_eq!(refused.code, "SHARE_DEVICE_EXCLUDED");
        assert!(refused.message.contains(com) && refused.message.contains(says), "{com} 應說明「{says}」：{}", refused.message);
    }
}
/// 讀不到登錄不是「在排除清單中」，也不是「沒有可分享的 COM」。
#[test]
fn an_unreadable_registry_is_reported_as_such_instead_of_as_an_exclusion() {
    let hidden: Arc<dyn RegistryView + Sync> = Arc::new(Ports { hidden: true, ..Ports::default() });
    let rules = Exclusions::default();
    for refused in [target::check("COM5", &hidden, &rules).unwrap_err(), target::candidates(&hidden, &rules).unwrap_err()] {
        assert_eq!(refused.code, "SHARE_DEVICE_EXCLUDED");
        assert!(refused.message.contains("登錄"), "{}", refused.message);
        assert!(!refused.message.contains("someone") && !refused.message.contains("排除清單"), "{}", refused.message);
    }
    let absent = target::check("COM9", &hidden, &rules).unwrap_err();
    assert_eq!(absent.code, "DEVICE_NOT_FOUND", "埠不存在仍以不存在回報：{}", absent.message);
}
/// 設了 `exclude_usb` 時，身分讀不到與沒有身分要分開說；只有一個裝置讀不到時，認得出身分的 COM 照樣列得出來。
#[test]
fn unreadable_usb_devices_are_reported_without_hiding_the_ports_that_can_be_proven() {
    let rules = target::exclusions(Some("windows:\n  exclude_usb: [{vid_pid: 'ffff:0001'}]\n")).unwrap();
    let ports = |unread| -> Arc<dyn RegistryView + Sync> { Arc::new(Ports { unread: Some(unread), ..Ports::default() }) };
    let one = ports("VID_0403&PID_6001");
    assert_eq!(target::names(&target::candidates(&one, &rules).unwrap()), "COM5");
    assert_eq!(target::check("COM5", &one, &rules).unwrap().com, "COM5");
    let all = ports("Enum\\USB");
    let mut refused = vec![target::candidates(&all, &rules).unwrap_err()];
    for (com, registry) in [("COM8", &one), ("COM22", &one), ("COM5", &all)] {
        refused.push(target::check(com, registry, &rules).unwrap_err());
    }
    for refused in refused {
        assert_eq!(refused.code, "SHARE_DEVICE_EXCLUDED");
        assert!(refused.message.contains("登錄") && !refused.message.contains("沒有 USB 身分"), "{}", refused.message);
    }
}
#[test]
fn excluded_target_fails_before_open_when_rules_are_unreadable() {
    assert_eq!(target::exclusions(None).unwrap(), Exclusions::default());
    assert_eq!(target::exclusions(Some("socket_path: x\n")).unwrap(), Exclusions::default());
    for bad in [
        "windows: []\n", "windows:\n  exclude_coms: COM5\n", "windows:\n  exclude_coms: [5]\n", "windows:\n  exclude_usb: x\n",
        "windows:\n  exclude_usb: [{vid_pid: 'zz'}]\n", "windows:\n  serial_console: [COM22]\n", "a: [\n",
    ] {
        assert_eq!(target::exclusions(Some(bad)).unwrap_err().code, "SHARE_DEVICE_EXCLUDED", "{bad:?}");
    }
}
#[test]
fn same_board_requires_a_distinguishing_serial() {
    let id = |serial: Option<&str>, location: &str| UsbIdentity {
        vid_pid: "10c4:ea60".into(), instance: format!("USB\\X\\{}", serial.unwrap_or("7&1&0&2")),
        serial: serial.map(str::to_string), location: Some(location.into()),
    };
    let board = id(Some("BOARD-A17"), "Port_#0002");
    assert!(target::same_board(Some(&board), Some(&board)));
    assert!(target::same_board(Some(&board), Some(&id(Some("BOARD-A17"), "Port_#0004"))), "換 USB 插座仍是同一塊");
    assert!(!target::same_board(Some(&board), Some(&id(Some("BOARD-B02"), "Port_#0002"))));
    assert!(!target::same_board(Some(&board), None));
    assert!(!target::same_board(None, Some(&board)));
    // 沒有序號，或序號是晶片出廠的共用值，都不能當作同一塊板的證明。
    for weak in [None, Some("0001"), Some("0000000000"), Some("123456"), Some("0123456789"), Some("")] {
        let a = id(weak, "Port_#0002");
        assert!(!target::same_board(Some(&a), Some(&a)), "{weak:?}");
    }
}
/// 多通道 FTDI 的每個通道各接一條 UART；序號與型號相同，只有裝置 ID 結尾的 A～D 分得出來。
#[test]
fn same_board_requires_the_same_ftdi_channel() {
    let port = |id: &str, node: &str, location: &str| UsbIdentity {
        vid_pid: "0403:6010".into(), instance: format!(r"FTDIBUS\VID_0403+PID_6010+{id}\{node}"),
        serial: Some("FT9XYZ".into()), location: Some(location.into()),
    };
    let first = port("FT9XYZA", "0000", "Port_#0002");
    for (id, node, location, same) in [
        ("FT9XYZA", "0000", "Port_#0002", true), ("ft9xyza", "0001", "Port_#0004", true),
        ("FT9XYZB", "0000", "Port_#0002", false), ("FT9XYZC", "0001", "Port_#0002", false),
        // 裝置 ID 沒有通道，無法證明是原本那一條。
        ("FT9XYZ", "0000", "Port_#0002", false),
    ] {
        assert_eq!(target::same_board(Some(&first), Some(&port(id, node, location))), same, "{id} {node} {location}");
    }
    // 前後都沒有通道可以比：只有完全相同的節點才算。
    let unnamed = port("FT9XYZ", "0000", "Port_#0002");
    assert!(target::same_board(Some(&unnamed), Some(&unnamed)));
    assert!(!target::same_board(Some(&unnamed), Some(&port("FT9XYZ", "0001", "Port_#0002"))));
}
struct Disk;
impl sw_proto::config_types::ProfileFs for Disk {
    fn flavor(&self) -> sw_proto::pypath::PathFlavor {
        match sw_pal::native().caps.path_flavor {
            sw_pal::PalPathFlavor::Posix => sw_proto::pypath::PathFlavor::Posix,
            sw_pal::PalPathFlavor::Windows => sw_proto::pypath::PathFlavor::Windows,
        }
    }
    fn is_dir(&self, p: &str) -> bool {
        Path::new(p).is_dir()
    }
    fn list_dir(&self, p: &str) -> Result<Vec<String>, sw_proto::pycompat::PyOsError> {
        Ok(fs::read_dir(p).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect())
    }
    fn read_bytes(&self, p: &str) -> Result<Vec<u8>, sw_proto::pycompat::PyOsError> {
        Ok(fs::read(p).unwrap())
    }
    fn expanduser(&self, p: &str) -> String {
        p.into()
    }
}
fn load(root: &Path) -> sw_proto::config_types::LoadResult {
    sw_proto::config_types::load_profiles(&root.join("profiles").to_string_lossy(), &Disk).map_err(|_| ()).unwrap()
}
#[test]
fn private_root_has_exactly_one_target_and_stays_inside() {
    let rules = target::exclusions(Some(CONFIG)).unwrap();
    let names = target::profile_names();
    for wanted in ["prpl-template", "op3-template", "brcm-template", "others-template"] {
        assert!(names.iter().any(|n| n == wanted), "{names:?}");
    }
    for name in &names {
        let root = tempfile::tempdir().unwrap();
        target::write_root(root.path(), "COM5", Some(name), Some(57600), &rules, &|_| true).unwrap();
        let loaded = load(root.path());
        assert_eq!(loaded.profiles.len(), 1, "{name}");
        let one = &loaded.profiles[0];
        assert_eq!((one.com.as_str(), one.device_by_id.as_str(), one.template.profile_name.as_str()), ("COM5", "COM5", name.as_str()));
        assert_eq!(one.template.uart.baud, PyInt::Small(57600), "--baud 優先於 template");
        for template in loaded.templates.iter().chain(loaded.profiles.iter().map(|p| &p.template)) {
            assert!(template.env_file.is_none(), "不得指回使用者的帳密檔：{name}");
            assert!(Path::new(template.log_dir.as_deref().unwrap()).starts_with(root.path()));
        }
        // 隔離 daemon 讀到的排除規則與使用者設定相同。
        let copied = fs::read_to_string(root.path().join("config").join("config.yaml")).unwrap();
        let again = target::exclusions(Some(&copied)).unwrap();
        for com in ["COM8", "COM22", "COM23"] {
            assert!(again.coms.iter().any(|c| c == com), "{again:?}");
        }
    }
    let root = tempfile::tempdir().unwrap();
    target::write_root(root.path(), "COM5", None, None, &Exclusions::default(), &|_| true).unwrap();
    let loaded = load(root.path());
    assert_eq!(loaded.profiles[0].template.platform, "passthrough");
    assert_eq!(loaded.profiles[0].template.uart.baud, PyInt::Small(115200));
    let root = tempfile::tempdir().unwrap();
    let unknown = target::write_root(root.path(), "COM5", Some("shell"), None, &Exclusions::default(), &|_| true).unwrap_err();
    assert_eq!(unknown.code, "INVALID_ARGS");
    assert!(unknown.message.contains("op3-template"), "{}", unknown.message);
}
#[test]
fn private_root_keeps_template_semantics_of_the_bundle() {
    let root = tempfile::tempdir().unwrap();
    target::write_root(root.path(), "COM5", Some("brcm-template"), None, &Exclusions::default(), &|_| true).unwrap();
    let mine = load(root.path()).profiles.remove(0).template;
    assert_eq!(mine.platform, "bcm");
    assert_eq!(mine.post_login_cmd, "sh");
    assert_eq!(mine.user_env.as_deref(), Some("BRCM_USER"));
    assert_eq!(mine.prompt_regex, "(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$");
}

/// 帳密檔不帶進私有根。環境變數也沒有值時若仍宣告需要帳密，daemon 會停在帳密未解析、完全不探測，
/// 使用者先登入好的板子也永遠不會 READY。
#[test]
fn a_board_logged_in_beforehand_needs_no_credentials() {
    for name in ["op3-template", "brcm-template"] {
        for known in [0, 1, 2] {
            let root = tempfile::tempdir().unwrap();
            let seen = std::cell::Cell::new(0);
            // 依序只有零、一、兩個變數有值；缺任何一個都無法登入。
            let has = |_: &str| { seen.set(seen.get() + 1); seen.get() <= known };
            target::write_root(root.path(), "COM5", Some(name), None, &Exclusions::default(), &has).unwrap();
            let mine = load(root.path()).profiles.remove(0).template;
            assert_eq!((mine.user_env.is_some(), mine.pass_env.is_some()), (known == 2, known == 2), "{name} {known}");
        }
    }
}

fn server(banner: &'static [u8], seen: Arc<Mutex<Vec<u8>>>) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut socket, _)) = listener.accept() {
            let _ = socket.write_all(banner);
            let mut buf = [0; 256];
            while let Ok(n) = socket.read(&mut buf) {
                seen.lock().unwrap().extend_from_slice(&buf[..n]);
                if n == 0 || buf[..n].contains(&b'Q') {
                    break;
                }
                let _ = socket.write_all(&buf[..n]);
            }
        }
    });
    address
}
fn connect(address: SocketAddr) -> TcpStream {
    let socket = TcpStream::connect(address).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    socket
}
#[test]
fn network_recovers_with_same_alias_and_console_url_fixed_console_follows_current_daemon() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let current = Arc::new(Mutex::new(Some(server(b"one", seen.clone()))));
    let lookup = current.clone();
    let relay = Relay::start(None, Arc::new(move || *lookup.lock().unwrap())).unwrap();
    let address = relay.address();
    assert!(address.ip().is_loopback() && address.is_ipv4() && address.port() != 0);
    let mut buf = [0; 3];
    let mut first = connect(address);
    first.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"one");
    // Telnet 控制位元組雙向原樣轉送。
    first.write_all(&[0xff, 0xfd, 0x03, 0, b'\r']).unwrap();
    let mut echoed = [0; 5];
    first.read_exact(&mut echoed).unwrap();
    assert_eq!(echoed, [0xff, 0xfd, 0x03, 0, b'\r']);
    // 上游消失就關閉這條連線；沒有上游時不緩存按鍵。
    first.write_all(b"Q").unwrap();
    assert!(matches!(first.read(&mut buf), Ok(0) | Err(_)));
    *current.lock().unwrap() = None;
    let mut down = connect(address);
    let _ = down.write_all(b"typed while down");
    assert!(matches!(down.read(&mut buf), Ok(0) | Err(_)));
    *current.lock().unwrap() = Some(server(b"two", seen.clone()));
    let mut again = connect(address);
    again.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"two");
    assert_eq!(relay.address(), address);
    assert!(!String::from_utf8_lossy(&seen.lock().unwrap()).contains("typed"));
    stopped(relay);
    assert!(matches!(again.read(&mut buf), Ok(0) | Err(_)), "停止後既有連線也要關閉");
    buf = [0; 3];
    // 埠可能立刻被其他測試重用，因此確認的是不再轉到這個 daemon。
    let reached = TcpStream::connect(address).and_then(|mut socket| {
        socket.set_read_timeout(Some(Duration::from_secs(1)))?;
        socket.read_exact(&mut buf)
    });
    assert!(reached.is_err() || &buf != b"two", "停止後不得再接受本機連線");
}
/// 停止必須在期限內返回。原生 Windows 曾永遠不返回；逾時要讓測試失敗，不是跟著掛住。
fn stopped(mut relay: Relay) -> Duration {
    let (done, finished) = mpsc::channel();
    let begun = Instant::now();
    std::thread::spawn(move || {
        relay.stop();
        let _ = done.send(());
    });
    finished.recv_timeout(Duration::from_secs(20)).expect("停止沒有在期限內完成");
    begun.elapsed()
}
/// 只接一條連線的上游，扮演 daemon console。
fn relay_to(board: impl FnOnce(TcpStream) + Send + 'static) -> Relay {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || board(listener.accept().unwrap().0));
    Relay::start(None, Arc::new(move || Some(address))).unwrap()
}
/// 第 `from` 個位元組起的輸出；內容隨位置變動，遺失、重複或順序錯都看得出來。
fn output(from: usize, len: usize) -> Vec<u8> {
    (from..from + len).map(|i| (i % 251) as u8).collect()
}
fn same_output(seen: &[u8], len: usize) {
    let differs = seen.iter().zip(output(0, len)).position(|(a, b)| *a != b);
    assert_eq!((seen.len(), differs), (len, None), "輸出不得遺失、重複或改變順序");
}
/// 任一方先結束輸出，另一方向還在路上的內容仍要完整送到。
#[test]
fn the_last_output_arrives_when_either_side_finishes_first() {
    const LEN: usize = 300_000;
    // 終端先結束輸入：板子看到之後才輸出最後一段。
    let (typed, received) = mpsc::channel();
    let relay = relay_to(move |mut board| {
        let mut keys = Vec::new();
        let _ = board.read_to_end(&mut keys);
        typed.send(keys).unwrap();
        let _ = board.write_all(&output(0, LEN));
    });
    let mut console = connect(relay.address());
    console.write_all(b"reboot\r").unwrap();
    console.shutdown(Shutdown::Write).unwrap();
    let mut seen = Vec::new();
    let _ = console.read_to_end(&mut seen);
    assert_eq!(received.recv_timeout(Duration::from_secs(10)).unwrap(), b"reboot\r");
    same_output(&seen, LEN);
    stopped(relay);

    // 板子先結束：終端晚一點才開始讀，也要讀到全部，然後看到連線關閉。
    let relay = relay_to(|mut board| {
        let _ = board.write_all(&output(0, LEN));
    });
    let mut console = connect(relay.address());
    std::thread::sleep(Duration::from_millis(300));
    let mut seen = Vec::new();
    console.read_to_end(&mut seen).unwrap();
    same_output(&seen, LEN);
    stopped(relay);
}
/// 停止之前已經到達的輸出要先送完，才關閉本機連線。
#[test]
fn stopping_first_delivers_the_output_that_has_already_arrived() {
    let (full, filled) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let relay = relay_to(move |mut board| {
        board.set_nonblocking(true).unwrap();
        let (mut sent, mut idle) = (0, Instant::now());
        // 終端還沒開始讀：寫到各段緩衝都滿、一段時間沒有進展為止。
        while idle.elapsed() < Duration::from_millis(500) {
            match board.write(&output(sent, 4096)) {
                Ok(n) => (sent, idle) = (sent + n, Instant::now()),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        full.send(sent).unwrap();
        let _ = held.recv();
    });
    let mut console = connect(relay.address());
    let sent = filled.recv_timeout(Duration::from_secs(30)).unwrap();
    let stopping = std::thread::spawn(move || stopped(relay));
    let mut seen = Vec::new();
    console.read_to_end(&mut seen).unwrap();
    same_output(&seen, sent);
    assert!(stopping.join().unwrap() < Duration::from_secs(10));
    drop(release);
}
/// 停止一開始就不再把按鍵送到板子：這時按下 Enter 不得提交命令；已經到達的輸出照樣送完。
#[test]
fn keys_typed_after_stopping_never_reach_the_board_while_its_output_still_arrives() {
    let (full, filled) = mpsc::channel();
    let (keys, typed) = mpsc::channel();
    let relay = relay_to(move |mut board| {
        // 停止之前輸入的有送到。
        let mut before = [0; 3];
        board.read_exact(&mut before).unwrap();
        board.set_nonblocking(true).unwrap();
        let (mut sent, mut idle) = (0, Instant::now());
        while idle.elapsed() < Duration::from_millis(500) {
            match board.write(&output(sent, 4096)) {
                Ok(n) => (sent, idle) = (sent + n, Instant::now()),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        full.send(sent).unwrap();
        board.set_nonblocking(false).unwrap();
        let mut seen = before.to_vec();
        let _ = board.read_to_end(&mut seen);
        keys.send(seen).unwrap();
    });
    let address = relay.address();
    let mut console = connect(address);
    console.write_all(b"ls\r").unwrap();
    let sent = filled.recv_timeout(Duration::from_secs(30)).unwrap();
    let stopping = std::thread::spawn(move || stopped(relay));
    // 入口關閉之後，停止必定已經開始；輸出還塞著，所以這條連線仍在收尾。
    // Windows 對已關閉的埠會重試約兩秒才回報拒絕，等它就超過收尾期限；還開著的本機入口立即接受，短期限足以分辨。
    std::thread::sleep(Duration::from_millis(100));
    let end = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
        assert!(Instant::now() < end, "停止後入口沒有關閉");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!stopping.is_finished(), "前提：停止還在等輸出送完");
    console.write_all(b"AFTER_STOP\r").unwrap();
    let mut seen = Vec::new();
    console.read_to_end(&mut seen).unwrap();
    same_output(&seen, sent);
    let typed = typed.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(String::from_utf8_lossy(&typed), "ls\r", "停止後輸入的按鍵不得送到板子");
    assert!(stopping.join().unwrap() < Duration::from_secs(10));
}
/// 板子持續輸出時，不論終端還在讀或已經不讀，停止都有上限。
#[test]
fn stopping_is_bounded_while_the_board_keeps_printing() {
    for reading in [true, false] {
        let relay = relay_to(|mut board| while board.write_all(&[b'x'; 4096]).is_ok() {});
        let mut console = connect(relay.address());
        let mut other = console.try_clone().unwrap();
        let terminal = reading.then(|| std::thread::spawn(move || io::copy(&mut other, &mut io::sink())));
        std::thread::sleep(Duration::from_millis(300));
        let took = stopped(relay);
        assert!(took < Duration::from_secs(10), "reading={reading}：{took:?}");
        match terminal {
            Some(terminal) => assert!(terminal.join().unwrap().is_ok(), "正常關閉，不是重置"),
            None => assert!(console.read(&mut [0]).is_ok()),
        }
    }
}
#[test]
fn fixed_console_prefers_com_port_and_falls_back_when_taken() {
    let holder = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let taken = holder.local_addr().unwrap().port();
    let relay = Relay::start(Some(taken), Arc::new(|| None)).unwrap();
    assert_ne!(relay.address().port(), taken);
    assert!(relay.address().ip().is_loopback());
    drop(relay);
    drop(holder);
    let relay = Relay::start(Some(taken), Arc::new(|| None)).unwrap();
    assert_eq!(relay.address().port(), taken);
}

fn args(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_string).collect()
}
#[test]
fn options_accept_documented_forms_only() {
    let start = |com: Option<&str>| Start { com: com.map(str::to_string), profile: None, baud: None, json: false, log: LogChoice::Ask };
    assert_eq!(parse(&args("")).unwrap(), Command::Start(start(None)));
    assert_eq!(parse(&args("COM5")).unwrap(), Command::Start(start(Some("COM5"))));
    assert_eq!(
        parse(&args("--json com5 --profile op3-template --baud=9600 --discard-log")).unwrap(),
        Command::Start(Start { com: Some("COM5".into()), profile: Some("op3-template".into()), baud: Some(9600), json: true, log: LogChoice::Discard })
    );
    assert_eq!(parse(&args("stop")).unwrap(), Command::Stop(LogChoice::Ask));
    assert_eq!(parse(&args("stop --keep-log out.log")).unwrap(), Command::Stop(LogChoice::Keep(std::path::absolute("out.log").unwrap())));
    assert_eq!(parse(&args("status")).unwrap(), Command::Status);
    for help in ["--help", "-h", "stop --help"] {
        assert_eq!(parse(&args(help)).unwrap(), Command::Help);
    }
    for bad in [
        "COM5 COM6", "ttyUSB0", "COM0", "COM05", "\\\\.\\COM5", "--profile", "--baud 0", "--baud x", "--keep-log", "--baud 1 --baud 2",
        "--keep-log a --discard-log", "stop COM5", "stop --profile x", "status --discard-log", "--unknown", "stop extra",
    ] {
        assert!(parse(&args(bad)).is_err(), "{bad}");
    }
}

fn wal_line(com: &str, dir: &str, payload: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    format!("{}\n", serde_json::json!({"seq":1,"com":com,"dir":dir,"source":"device","payload_b64":STANDARD.encode(payload)}))
}
/// 建立一場已結束、紀錄待處置的分享：輪替檔、目前檔、TX、其他 COM 與未寫完的最後一行。
fn ended(base: &Path) -> (Home, PathBuf) {
    let home = Home::open(base).unwrap();
    let journal = Journal { generation: "a".repeat(32), com: "COM5".into(), ..Journal::default() };
    let root = home.create(&journal).unwrap();
    home.save(&journal).unwrap();
    let wal = root.join("wal");
    fs::create_dir_all(&wal).unwrap();
    fs::write(wal.join("raw.wal.ndjson.20270101T000000Z"), wal_line("COM5", "RX", b"old\xff\n")).unwrap();
    fs::write(wal.join("raw.wal.ndjson.20270102T000000Z"), wal_line("COM5", "RX", b"mid\n")).unwrap();
    let current = [
        wal_line("COM5", "TX", b"password\n"), wal_line("COM6", "RX", b"other board\n"),
        wal_line("COM5", "RX", b"new\n"), "{\"seq\":9,\"com\":\"COM5\",\"dir\":\"RX\",\"payl".to_string(),
    ];
    fs::write(wal.join("raw.wal.ndjson"), current.concat()).unwrap();
    (home, root)
}
const RX: &[u8] = b"old\xff\nmid\nnew\n";
#[test]
fn stop_log_disposition_is_retryable() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("work");
    let (home, root) = ended(&base);
    // 沒有指定處置：保留待選，再執行一次仍可續做。
    for _ in 0..2 {
        assert_eq!(home.finish(&LogChoice::Ask).unwrap_err().code, "SHARE_CLEANUP_PENDING");
        assert!(root.join("wal/raw.wal.ndjson").exists());
    }
    // 匯出目的不可覆寫、不可建立：來源保留。
    let taken = temp.path().join("taken.log");
    fs::write(&taken, "使用者既有檔案").unwrap();
    for bad in [taken.clone(), temp.path().join("missing/dir/out.log")] {
        assert_eq!(home.finish(&LogChoice::Keep(bad)).unwrap_err().code, "SHARE_CLEANUP_PENDING");
        assert!(root.join("wal/raw.wal.ndjson").exists());
    }
    assert_eq!(fs::read_to_string(&taken).unwrap(), "使用者既有檔案");
    let out = temp.path().join("rx.log");
    let done = home.finish(&LogChoice::Keep(out.clone())).unwrap();
    assert_eq!(fs::read(&out).unwrap(), RX, "只含所選 COM 的 RX，依時間排序");
    assert_eq!(done["ok"], true);
    assert_eq!(done["log"], out.to_string_lossy().as_ref());
    assert_eq!(done["skipped_records"], 1, "無法解讀的紀錄要明示");
    assert!(!root.exists());
    assert!(home.journal().unwrap().is_none());
    // 冪等：再停一次沒有東西可做，也不影響已匯出的檔案。
    assert_eq!(home.finish(&LogChoice::Discard).unwrap()["ok"], true);
    assert_eq!(fs::read(&out).unwrap(), RX);
}
#[test]
fn stop_log_disposition_is_retryable_discard_removes_everything_of_this_share() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("work");
    let (home, root) = ended(&base);
    fs::write(base.join("unrelated.txt"), "x").unwrap();
    home.finish(&LogChoice::Discard).unwrap();
    assert!(!root.exists());
    assert!(home.journal().unwrap().is_none());
    assert!(base.join("unrelated.txt").exists(), "只清可證明屬於本次分享的資源");
}
#[test]
fn stop_log_disposition_is_retryable_after_export_succeeded_but_removal_failed() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("work");
    let (home, root) = ended(&base);
    // 工作目錄混入硬連結：不刪除、不跨根，但匯出已完成。
    let outside = temp.path().join("outside.txt");
    fs::write(&outside, "外部檔案").unwrap();
    fs::hard_link(&outside, root.join("linked.txt")).unwrap();
    let out = temp.path().join("rx.log");
    let failure = home.finish(&LogChoice::Keep(out.clone())).unwrap_err();
    assert_eq!(failure.code, "SHARE_CLEANUP_PENDING");
    assert_eq!(fs::read(&out).unwrap(), RX);
    assert_eq!(home.journal().unwrap().unwrap().exported.as_deref(), Some(out.as_path()));
    fs::remove_file(root.join("linked.txt")).unwrap();
    // 不論這次給什麼選項，都只續做清理，不重複匯出或覆寫。
    let done = home.finish(&LogChoice::Ask).unwrap();
    assert_eq!(done["log"], out.to_string_lossy().as_ref());
    assert!(!root.exists());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "外部檔案");
}
/// 只有不會被本次清理刪除或覆寫的位置才能匯出；拒絕時來源與記錄都保留，換位置即可續做。
#[test]
fn stop_log_disposition_is_retryable_when_the_destination_would_be_removed_with_the_share() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("work");
    let (home, root) = ended(&base);
    let journal = home.journal().unwrap();
    let own = home.work(journal.as_ref().unwrap());
    fs::create_dir(temp.path().join("logs")).unwrap();
    for bad in [
        own.join("saved.log"), root.join("wal").join("saved.log"), base.join("saved.log"),
        // 存檔時會改寫同名的暫存檔。
        base.join("journal.new"),
        temp.path().join("logs").join("..").join("work").join("saved.log"),
    ] {
        let failure = home.finish(&LogChoice::Keep(bad.clone())).unwrap_err();
        assert_eq!(failure.code, "SHARE_CLEANUP_PENDING");
        assert!(failure.message.contains("工作目錄"), "要說明為什麼不能放在這裡：{}", failure.message);
        assert!(!bad.exists(), "{bad:?}");
        assert!(root.join("wal/raw.wal.ndjson").exists(), "{bad:?}");
        assert_eq!(home.journal().unwrap(), journal, "{bad:?}");
    }
    // 名稱只是開頭相同的旁邊目錄不受影響。
    let beside = temp.path().join("work-logs");
    fs::create_dir(&beside).unwrap();
    let out = beside.join("rx.log");
    assert_eq!(home.finish(&LogChoice::Keep(out.clone())).unwrap()["ok"], true);
    assert_eq!(fs::read(&out).unwrap(), RX);
    assert!(!root.exists());
}
/// 把分享記錄改成「已匯出到 `path`」，其餘欄位不動；`extra` 補上其他欄位。
fn recorded(base: &Path, path: &Path, extra: serde_json::Value) {
    let file = base.join("journal.json");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    value["exported"] = path.to_string_lossy().as_ref().into();
    value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    fs::write(file, value.to_string()).unwrap();
}
/// 記錄裡的匯出位置也要重新確認：在會被清理的範圍內時不得清理，換到外面匯出後才能刪除來源。
#[test]
fn stop_log_disposition_is_retryable_when_the_recorded_export_is_inside_the_share() {
    for place in ["generation", "wal", "base"] {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("work");
        let (home, root) = ended(&base);
        let own = home.work(&home.journal().unwrap().unwrap());
        let inside = match place { "generation" => own.clone(), "wal" => root.join("wal"), _ => base.clone() }.join("saved.log");
        fs::write(&inside, RX).unwrap();
        recorded(&base, &inside, serde_json::json!({}));
        for choice in [LogChoice::Ask, LogChoice::Keep(own.join("again.log")), LogChoice::Keep(inside.clone())] {
            let failure = home.finish(&choice).unwrap_err();
            assert_eq!(failure.code, "SHARE_CLEANUP_PENDING", "{place} {choice:?}");
            assert!(failure.message.contains("--keep-log"), "要說明怎麼續做：{}", failure.message);
            assert_eq!(fs::read(&inside).unwrap(), RX, "{place} {choice:?}");
            assert!(root.join("wal/raw.wal.ndjson").exists(), "{place} {choice:?}");
            assert!(home.journal().unwrap().is_some());
        }
        let out = temp.path().join("comb.log");
        let done = home.finish(&LogChoice::Keep(out.clone())).unwrap();
        assert_eq!(done["log"], out.to_string_lossy().as_ref(), "回報的必須是真的留下來的那一份");
        assert_eq!(fs::read(&out).unwrap(), RX);
        assert!(!own.exists() && home.journal().unwrap().is_none());
    }
}
/// 匯出檔在清理之前遺失、被截短或改動：來源還在，就不能當成已經保留。
#[test]
fn stop_log_disposition_is_retryable_when_the_recorded_export_is_lost_or_changed() {
    let digest = "0".repeat(64);
    for (content, extra) in [
        (None, serde_json::json!({})), (Some(&RX[..3]), serde_json::json!({})), (Some(RX), serde_json::json!({"sha256":digest})),
        (Some(&b"edited"[..]), serde_json::json!({"sha256":digest})),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("work");
        let (home, root) = ended(&base);
        let before = temp.path().join("before.log");
        if let Some(content) = content {
            fs::write(&before, content).unwrap();
        }
        recorded(&base, &before, extra);
        assert_eq!(home.finish(&LogChoice::Ask).unwrap_err().code, "SHARE_CLEANUP_PENDING", "{content:?}");
        assert!(root.join("wal/raw.wal.ndjson").exists(), "{content:?}");
        let out = temp.path().join("rx.log");
        assert_eq!(home.finish(&LogChoice::Keep(out.clone())).unwrap()["log"], out.to_string_lossy().as_ref());
        assert_eq!(fs::read(&out).unwrap(), RX);
        assert!(!root.exists());
        assert_eq!(fs::read(&before).ok().as_deref(), content, "不動使用者的檔案");
    }
}
/// 明確指定丟棄時照做，但不得宣稱仍有保留的紀錄。
#[test]
fn stop_log_disposition_is_retryable_discard_never_reports_a_log_it_removed() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("work");
    let (home, root) = ended(&base);
    let inside = root.join("saved.log");
    fs::write(&inside, RX).unwrap();
    recorded(&base, &inside, serde_json::json!({}));
    let done = home.finish(&LogChoice::Discard).unwrap();
    assert!(done["log"].is_null(), "{done}");
    assert!(!root.exists() && home.journal().unwrap().is_none());
}
#[test]
fn journal_rejects_foreign_or_malformed_records() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("work");
    let (home, _) = ended(&base);
    let text = fs::read_to_string(base.join("journal.json")).unwrap();
    for (from, to) in [("a".repeat(32), "../escape".to_string()), ("COM5".into(), "COM5/..".into())] {
        fs::write(base.join("journal.json"), text.replace(&from, &to)).unwrap();
        assert_eq!(home.finish(&LogChoice::Discard).unwrap_err().code, "SHARE_CLEANUP_PENDING");
    }
    fs::write(base.join("journal.json"), "{").unwrap();
    assert_eq!(home.journal().unwrap_err().code, "SHARE_CLEANUP_PENDING");
}
/// 還在等候選擇就中斷的分享：沒有 RX，任何選項都直接清掉，也不匯出空檔；有 WAL 卻沒有 COM 的記錄則不可信。
#[test]
fn a_record_without_a_chosen_port_is_cleaned_unless_it_has_a_log() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("work");
    let out = temp.path().join("rx.log");
    for choice in [LogChoice::Ask, LogChoice::Discard, LogChoice::Keep(out.clone())] {
        let home = Home::open(&base).unwrap();
        let journal = Journal { generation: "a".repeat(32), ..Journal::default() };
        home.save(&journal).unwrap();
        let root = home.create(&journal).unwrap();
        assert_eq!(home.journal().unwrap(), Some(journal));
        assert_eq!(home.finish(&choice).unwrap(), serde_json::json!({"ok":true}));
        assert!(!root.exists() && !out.exists() && home.journal().unwrap().is_none());
    }
    let (home, root) = ended(&base);
    let text = fs::read_to_string(base.join("journal.json")).unwrap();
    fs::write(base.join("journal.json"), text.replace("COM5", "")).unwrap();
    assert_eq!(home.finish(&LogChoice::Discard).unwrap_err().code, "SHARE_CLEANUP_PENDING");
    assert!(root.join("wal").exists());
}
#[test]
fn stop_request_wakes_waiters_immediately() {
    let stop = sw_share::host::Stop::default();
    let other = stop.clone();
    let begun = Instant::now();
    let waiter = std::thread::spawn(move || other.wait_beyond(0, Duration::from_secs(30)));
    stop.request();
    assert!(waiter.join().unwrap());
    assert!(begun.elapsed() < Duration::from_secs(10));
    assert!(!stop.wait_beyond(1, Duration::from_millis(1)));
}

#[cfg(all(test, unix))]
mod links {
    use super::*;
    fn link(at: PathBuf, target: &Path) {
        sw_pal::native_client().fs.symlink_file(&at, target).unwrap();
    }
    #[test]
    fn stop_log_disposition_is_retryable_when_a_link_leads_back_into_the_share() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("work");
        let (home, root) = ended(&base);
        let own = home.work(&home.journal().unwrap().unwrap());
        link(temp.path().join("inside"), &own);
        let bad = temp.path().join("inside").join("saved.log");
        assert_eq!(home.finish(&LogChoice::Keep(bad)).unwrap_err().code, "SHARE_CLEANUP_PENDING");
        assert!(!own.join("saved.log").exists());
        assert!(root.join("wal/raw.wal.ndjson").exists());
        // 連到別處的目錄仍可匯出，並回報使用者給的路徑。
        fs::create_dir(temp.path().join("logs")).unwrap();
        link(temp.path().join("outside"), &temp.path().join("logs"));
        let good = temp.path().join("outside").join("saved.log");
        assert_eq!(home.finish(&LogChoice::Keep(good.clone())).unwrap()["log"], good.to_string_lossy().as_ref());
        assert_eq!(fs::read(temp.path().join("logs/saved.log")).unwrap(), RX);
    }
}
