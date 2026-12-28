//! P8 Task 6：`file.push`／`file.pull` 的 daemon 級端到端（`Service::rpc` → `SessionManager::file_transfer` →
//! session actor → OpRunner → `OpTransferPort` → TxWriter → FakeDevice → RX → 引擎 → 回應）。
//!
//! 行為基準＝origin/main `sw_core/service.py` 的 `file.push`／`file.pull` 分支（轉型、`check_source`、
//! `_annotate_source`）與 `session_manager.py::file_push`／`file_pull`。DUT 以 FakeDevice 的逐行回應扮演 busybox
//! shell（decoder／encoder probe、chunk 解碼、md5sum、mv、pull 編碼）；外部證據取自裝置實際寫出與其虛擬檔案系統。
#![cfg(feature = "test-fakes")]

mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use support::*;
use sw_core::file_transfer::templates as t;
use sw_pal::fakes::serial::FakeDevice;
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyjson::{self, PyDict, PyInt, PyValue};

type Fs = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

fn keys(d: &PyDict) -> Vec<&str> {
    d.0.keys().map(String::as_str).collect()
}

fn wire(d: &PyDict) -> String {
    pyjson::dumps(&PyValue::Dict(d.clone()), &pyjson::RPC_WIRE)
}

/// 去掉 shell 單引號與結尾 `;` 的詞（測試路徑與 base64 皆不含空白）。
fn words(cmd: &str) -> Vec<String> {
    cmd.split(' ').map(|w| w.replace('\'', "").trim_end_matches(';').to_string()).collect()
}

/// busybox shell 的最小解譯（只認 T3 樣板）；回傳 prompt 之前的輸出。
fn mini_shell(fs: &Fs, cmd: &str) -> String {
    if cmd == t::with_status(&t::decoder_probe_command()) {
        return format!("{}\r\n", t::DECODER_B64_SENTINEL);
    }
    if cmd == t::with_status(&t::encoder_probe_command()) {
        return format!("{}\r\n", t::ENCODER_B64_SENTINEL);
    }
    let w = words(cmd);
    let mut fs = fs.lock().unwrap();
    match w.first().map(String::as_str) {
        Some("printf") if w.get(1).map(String::as_str) == Some("%s") => {
            // printf '%s' <b64> | base64 -d <op> <path>; ...
            let data = a2b_base64_lenient(w[2].as_bytes()).expect("chunk base64");
            let (op, path) = (w[6].as_str(), w[7].clone());
            if op == ">" {
                fs.insert(path, data);
            } else {
                fs.entry(path).or_default().extend_from_slice(&data);
            }
            format!("{}\r\n", t::CHUNK_SENTINEL)
        }
        Some("printf") => {
            // pull：printf '%s\n' <BEGIN> && base64 < <path> && printf '%s\n' <END> || ...
            let at = w.iter().position(|x| x == "<").expect("pull 命令含 <");
            let data = fs.get(&w[at + 1]).cloned().unwrap_or_default();
            let b64 = t::b64encode(&data);
            let body: String = b64
                .as_bytes()
                .chunks(76)
                .map(|c| format!("{}\r\n", String::from_utf8_lossy(c)))
                .collect();
            format!("{}\r\n{body}{}\r\n", t::SENTINEL_BEGIN, t::SENTINEL_END)
        }
        Some("(set") => {
            // (set …; printf SW'_<id>=%b=<id>\n' $(md5sum < <path>; …))
            let at = w.iter().position(|word| word == "<").expect("md5sum < <path>");
            let data = fs.get(&w[at + 1]).cloned().unwrap_or_default();
            let mark = w.iter().find_map(|word| word.strip_prefix("SW_")).expect("checksum 的標記");
            let [open, close] = t::checksum_marks(mark.split('=').next().unwrap_or_default());
            format!("{open}{}{close}\r\n{}\r\n", t::md5_hex(&data), t::MD5_SENTINEL)
        }
        Some("mv") => {
            let data = fs.remove(&w[1]).unwrap_or_default();
            fs.insert(w[2].clone(), data);
            format!("{}\r\n", t::MV_SENTINEL)
        }
        Some("rm") => {
            fs.remove(&w[2]);
            format!("{}\r\n", t::CLEANUP_SENTINEL)
        }
        _ => format!("sh: {cmd}: not found\r\n"),
    }
}

/// 對含 `SW_XFER_` 的每個已確認 TX 行回應輸出與 prompt。
fn install_xfer_shell(dev: &FakeDevice) -> Fs {
    let fs: Fs = Arc::new(Mutex::new(BTreeMap::new()));
    let f = Arc::clone(&fs);
    dev.on_tx_match(
        "SW_XFER_",
        Box::new(move |line: &[u8]| {
            let cmd = String::from_utf8_lossy(line).trim_end_matches(['\r', '\n']).to_string();
            format!("{}root@t:/# ", mini_shell(&f, &cmd)).into_bytes()
        }),
    );
    fs
}

/// 裝置實際收到的完整 TX 行。
fn dut_lines(dev: &FakeDevice) -> Vec<String> {
    let tx = dev.tx_since(0);
    String::from_utf8_lossy(&tx).split('\n').map(str::to_string).collect()
}

struct Tmp(std::path::PathBuf);
impl Tmp {
    fn new() -> Tmp {
        let p = std::env::temp_dir().join(format!("sw-p8t6-rpc-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn file_push_and_pull_rpc_end_to_end() {
    let rig = ServiceRig::ready_shell();
    let dev = rig.device(REAL_A);
    let fs = install_xfer_shell(dev);
    let tmp = Tmp::new();
    let data: Vec<u8> = (0..700u32).map(|i| (i % 253) as u8).collect();
    let local = tmp.path("src.bin");
    std::fs::write(&local, &data).unwrap();

    // bare human 依 OD-74 正規化為 human:cli；成功回應附 source／source_normalized_from（`_annotate_source`）。
    let r = rig.call(
        "file.push",
        &format!(r#"{{"selector":"COM0","local_path":{},"remote_path":"/tmp/r.bin","ack_mode":"none","source":"human"}}"#, json_string(&local)),
    );
    assert_eq!(
        keys(&r),
        ["ok", "bytes", "chunks", "md5", "remote_path", "source", "source_normalized_from", "version"],
        "{}",
        wire(&r)
    );
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(r.get("bytes"), Some(&PyValue::Int(PyInt::Small(700))));
    assert_eq!(r.get("chunks"), Some(&PyValue::Int(PyInt::Small(2))));
    assert_eq!(r.get("md5"), Some(&PyValue::from(t::md5_hex(&data))));
    assert_eq!(r.get("source"), Some(&PyValue::from("human:cli")));
    assert_eq!(r.get("source_normalized_from"), Some(&PyValue::from("human")));
    assert_eq!(fs.lock().unwrap().get("/tmp/r.bin"), Some(&data), "外部 oracle：DUT 端檔案內容");
    let chunk_lines = dut_lines(dev).into_iter().filter(|l| l.contains("SW_XFER_CHUNK_")).count();
    assert_eq!(chunk_lines, 2, "DUT 收到的 chunk 命令恰 2 行（不重送）");
    let wal_bytes = rig.wfs.contents(&rig.wal.wal_path()).unwrap_or_default();
    let tx_ids: Vec<String> = String::from_utf8_lossy(&wal_bytes)
        .lines()
        .filter_map(|l| match pyjson::loads(l) {
            Ok(PyValue::Dict(row)) => Some(row),
            _ => None,
        })
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("TX"))
        .filter_map(|row| row.get("cmd_id").and_then(PyValue::as_str).map(str::to_string))
        .collect();
    assert!(tx_ids.iter().any(|id| id.starts_with("ft-") && id.ends_with("-1")), "{tx_ids:?}");

    // pull：未帶 source 時不附來源標註。
    let out = tmp.path("back.bin");
    let r = rig.call("file.pull", &format!(r#"{{"selector":"COM0","remote_path":"/tmp/r.bin","local_path":{}}}"#, json_string(&out)));
    assert_eq!(keys(&r), ["ok", "bytes", "md5", "local_path", "version"], "{}", wire(&r));
    assert_eq!(r.get("local_path"), Some(&PyValue::from(out.clone())));
    assert_eq!(std::fs::read(&out).unwrap(), data);
    let s = rig.session("COM0").expect("COM0");
    assert_eq!(s.get("foreground_busy"), Some(&PyValue::Bool(false)), "傳輸結束後釋放前景槽");
}

#[test]
fn file_pull_local_write_error_matches_python_via_rpc() {
    let rig = ServiceRig::ready_shell();
    let dev = rig.device(REAL_A);
    let fs = install_xfer_shell(dev);
    fs.lock().unwrap().insert("/tmp/source.bin".into(), b"payload".to_vec());
    let tmp = Tmp::new();
    let local = std::path::Path::new(&tmp.0)
        .join("missing")
        .join("pull.bin")
        .to_string_lossy()
        .into_owned();
    let params = format!(
        r#"{{"selector":"COM0","remote_path":"/tmp/source.bin","local_path":{}}}"#,
        json_string(&local)
    );

    let error = rig.call_err("file.pull", &params);
    assert!(error.message.contains("No such file or directory"), "{}", error.message);
    assert!(
        dut_lines(dev).iter().any(|line| line.contains("base64 <")),
        "pull 已經經由 RPC 送到 DUT，再因本機寫入失敗：{:?}",
        dut_lines(dev)
    );
    assert_eq!(
        rig.session("COM0").unwrap().get("foreground_busy"),
        Some(&PyValue::Bool(false)),
        "本機寫入失敗後要釋放傳輸中的前景槽"
    );

    if sw_pal::native().caps.path_flavor == sw_pal::PalPathFlavor::Windows {
        let root = json_string(&tmp.0.to_string_lossy());
        let root = &root[1..root.len() - 1];
        let got = error.message.replace(root, "<tmp>");
        let golden = pyjson::loads(include_str!("../../../contracts/golden/p7/windows_os_errors.json"))
            .expect("Python 3.12 Windows OSError golden");
        assert_eq!(
            got,
            golden["pull_local_write_error"].as_str().unwrap(),
            "file.pull 本機 open(..., 'wb') 應保留 Python OSError errno、訊息與 filename repr"
        );
    }
}

/// 向同機 Python 取得 `os.makedirs(log_dir, exist_ok=True)` 的實際 `str(OSError)` 與 `repr(log_dir)`。
/// 強制 UTF-8 輸出，避免繁中 Windows（cp950）管線解碼失敗。
fn python_makedirs_error_and_repr(log_dir: &str) -> (String, String) {
    let python = std::env::var("SW_TEST_PYTHON")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "python3".to_string());
    let out = std::process::Command::new(&python)
        .env("PYTHONUTF8", "1")
        .args([
            "-X",
            "utf8",
            "-c",
            "import json, os, sys\ntry:\n os.makedirs(sys.argv[1], exist_ok=True)\nexcept OSError as e:\n sys.stdout.buffer.write(json.dumps([str(e), repr(sys.argv[1])], ensure_ascii=False).encode('utf-8'))",
            log_dir,
        ])
        .output()
        .unwrap_or_else(|e| panic!("啟動 Python ({python:?}) 比對 os.makedirs 錯誤失敗：{e}"));
    assert!(
        out.status.success(),
        "Python 比對命令非零退出：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("Python OSError 須為 UTF-8");
    let PyValue::List(items) = pyjson::loads(&text).expect("Python 輸出應為 JSON 陣列") else {
        panic!("Python 輸出應為陣列：{text:?}");
    };
    assert_eq!(items.len(), 2, "Python 輸出應含 [str(e), repr(path)]：{text:?}");
    let py_err = items[0].as_str().expect("str(e)").to_string();
    let py_repr = items[1].as_str().expect("repr(path)").to_string();
    (py_err, py_repr)
}

fn assert_log_dir_create_error_matches_python(log_dir: &str) -> String {
    let rig = ServiceRig::ready_shell();
    // 走 env fallback 提供原生路徑，避免這個錯誤格式案例依賴尚未承接的 ProfileFs Windows flavor。
    rig.set_env("SERIALWRAP_LOG_DIR", log_dir);
    let error = rig.call_err("session.log_start", r#"{"selector":"COM0"}"#);
    let (py_expected, py_repr) = python_makedirs_error_and_repr(log_dir);
    let expected_suffix = format!(": {py_repr}");
    if sw_pal::native().caps.path_flavor == sw_pal::PalPathFlavor::Windows {
        assert!(
            py_expected.starts_with("[WinError 183] "),
            "Python 須回傳 WinError 183，實際：{py_expected:?}"
        );
        assert!(
            error.message.starts_with("[WinError 183] ") && error.message.ends_with(&expected_suffix),
            "session.log_start 錯誤應維持 WinError 183 與同機 Python repr(log_dir) 後綴：{:?} vs {expected_suffix:?}",
            error.message
        );
    } else {
        assert!(
            error.message.contains("File exists") && error.message.ends_with(&expected_suffix),
            "POSIX session.log_start 錯誤應維持 File exists 與 Python repr(log_dir) 後綴：{:?} vs {expected_suffix:?}",
            error.message
        );
    }
    assert_eq!(
        error.message, py_expected,
        "session.log_start 的 os.makedirs 應與同機 Python OSError 逐字元一致"
    );
    py_repr
}

#[test]
fn session_log_dir_create_error_matches_python_via_rpc() {
    // 獨立驗證 contracts/golden/p7/windows_os_errors.json 的固定範例契約（不假設隨機系統暫存目錄不含單引號；
    // V053-e4151c9-4）。
    let golden = pyjson::loads(include_str!("../../../contracts/golden/p7/windows_os_errors.json"))
        .expect("Python 3.12 Windows OSError golden");
    let golden_msg = golden["log_dir_create_error"]
        .as_str()
        .expect("golden 須包含 log_dir_create_error 字串");
    assert!(
        golden_msg.starts_with("[WinError 183] ")
            && golden_msg.ends_with(": '<tmp>\\\\not-a-directory'"),
        "golden log_dir_create_error 固定範例結構契約異常：{golden_msg:?}"
    );

    let tmp = Tmp::new();
    let blocker = std::path::Path::new(&tmp.0).join("not-a-directory");
    std::fs::write(&blocker, b"file blocks directory creation").unwrap();
    let log_dir = blocker.to_string_lossy().into_owned();
    let _ = assert_log_dir_create_error_matches_python(&log_dir);

    // V053-e4151c9-4：路徑含單引號時 Python 與 Rust 的 repr 皆改以雙引號包住，不得以固定單引號後綴拒絕合法表示。
    let quoted_parent = std::path::Path::new(&tmp.0).join("O'Brien");
    std::fs::create_dir_all(&quoted_parent).unwrap();
    let quoted_blocker = quoted_parent.join("not-a-directory");
    std::fs::write(&quoted_blocker, b"file blocks directory creation").unwrap();
    let quoted_log_dir = quoted_blocker.to_string_lossy().into_owned();
    // 完整 oracle 比對由 helper 內的同機 Python 逐字元比對負責；不另對絕對路徑外層引號做斷言，
    // 因為系統暫存根本身可能含 `"`，使 Python 改用單引號並跳脫內部單引號（V053-04c1eff-4）。
    let _ = assert_log_dir_create_error_matches_python(&quoted_log_dir);
}

#[test]
fn file_rpc_rejections_have_no_side_effects() {
    let rig = ServiceRig::ready_shell();
    let before = rig.side_effect_fingerprint();
    let v = &rig.version;
    for m in ["file.push", "file.pull"] {
        assert_eq!(
            wire(&rig.call(m, "{}")),
            format!(r#"{{"ok":false,"error_code":"INVALID_ARGS","version":"{v}"}}"#),
            "{m}"
        );
        let r = rig.call(m, r#"{"selector":"COM0","local_path":"/l","remote_path":"/r","source":"system:recover"}"#);
        assert_eq!(keys(&r), ["ok", "error_code", "field", "value", "reserved_prefix", "hint", "version"], "{m}");
        assert_eq!(r.get("error_code"), Some(&PyValue::from("SOURCE_RESERVED")));
        assert_eq!(
            wire(&rig.call(m, r#"{"selector":"COM9","local_path":"/l","remote_path":"/r"}"#)),
            format!(r#"{{"ok":false,"error_code":"SESSION_NOT_FOUND","selector":"COM9","version":"{v}"}}"#),
            "{m}"
        );
        assert_eq!(
            wire(&rig.call(m, r#"{"selector":"COM0","local_path":"/l","remote_path":"/r","ack_mode":"ehco"}"#)),
            format!(r#"{{"ok":false,"error_code":"INVALID_ARGS","version":"{v}"}}"#),
            "{m}"
        );
    }
    assert_eq!(rig.side_effect_fingerprint(), before, "拒絕路徑不得碰 WAL／state／UART");
}

#[test]
fn file_rpc_rejected_during_boot_quiet_returns_autoboot_quiet_zero_tx() {
    let rig = ServiceRig::ready_shell();
    let dev = rig.device(REAL_A);
    let _fs = install_xfer_shell(dev);
    let tmp = Tmp::new();
    let local = tmp.path("q.bin");
    std::fs::write(&local, b"payload").unwrap();

    // 自發重開機 banner 武裝 boot quiet
    dev.push_rx(b"\r\nU-Boot 2022.04-rc1 (May 01 2022 - 00:00:00 +0000)\r\n");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Some(session) = rig.session("COM0") {
            if let Some(v) = session.get("boot_quiet_remaining_s") {
                if !v.is_null() {
                    break;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let before = rig.side_effect_fingerprint();
    let v = &rig.version;

    // file.push 於 boot quiet 期間被拒（SC-03，OD-79 撤回 SC-33）：回 AUTOBOOT_QUIET
    let r_push = rig.call(
        "file.push",
        &format!(r#"{{"selector":"COM0","local_path":{},"remote_path":"/tmp/q.bin"}}"#, json_string(&local)),
    );
    assert_eq!(
        keys(&r_push),
        ["ok", "error_code", "retry_after_s", "hint", "session", "version"],
        "push: {}",
        wire(&r_push)
    );
    assert_eq!(r_push.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(r_push.get("error_code"), Some(&PyValue::from("AUTOBOOT_QUIET")));
    match r_push.get("retry_after_s") {
        Some(PyValue::Float(s)) => assert!(*s > 0.0 && *s <= 180.0, "retry_after_s 範圍：{s}"),
        other => panic!("retry_after_s 應為浮點：{other:?}"),
    }
    assert_eq!(
        r_push.get("hint"),
        Some(&PyValue::from("boot quiet window 進行中（疑似板卡自發重開機）；等 session 重新確認 READY 後重送"))
    );
    let s_push = match r_push.get("session") {
        Some(PyValue::Dict(d)) => d,
        other => panic!("session 應為 dict：{other:?}"),
    };
    assert_eq!(s_push.get("com"), Some(&PyValue::from("COM0")));
    assert_eq!(s_push.get("state"), Some(&PyValue::from("READY")));
    assert_eq!(r_push.get("version"), Some(&PyValue::from(v.as_str())));

    // file.pull 於 boot quiet 期間亦回 AUTOBOOT_QUIET
    let r_pull = rig.call(
        "file.pull",
        r#"{"selector":"COM0","remote_path":"/tmp/q.bin"}"#,
    );
    assert_eq!(
        keys(&r_pull),
        ["ok", "error_code", "retry_after_s", "hint", "session", "version"],
        "pull: {}",
        wire(&r_pull)
    );
    assert_eq!(r_pull.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(r_pull.get("error_code"), Some(&PyValue::from("AUTOBOOT_QUIET")));
    match r_pull.get("retry_after_s") {
        Some(PyValue::Float(s)) => assert!(*s > 0.0 && *s <= 180.0, "retry_after_s 範圍：{s}"),
        other => panic!("retry_after_s 應為浮點：{other:?}"),
    }
    assert_eq!(r_pull.get("version"), Some(&PyValue::from(v.as_str())));

    // 零 TX、不碰 WAL／state
    assert_eq!(rig.side_effect_fingerprint(), before, "boot quiet 拒絕路徑零 TX 且不碰 WAL／state");
}

#[test]
fn file_pull_over_rx_window_succeeds_od80_df26() {
    let rig = ServiceRig::ready_shell();
    let dev = rig.device(REAL_A);
    let fs: Fs = Arc::new(Mutex::new(BTreeMap::new()));
    let f = Arc::clone(&fs);
    let d = dev.clone();
    let feeder_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let feeder_slot = Arc::clone(&feeder_handle);
    dev.on_tx_match(
        "SW_XFER_",
        Box::new(move |line: &[u8]| {
            let cmd = String::from_utf8_lossy(line).trim_end_matches(['\r', '\n']).to_string();
            let w = words(&cmd);
            if w.first().map(String::as_str) == Some("printf") && w.iter().any(|x| x == "<") {
                // 大檔 pull：FakeDevice 沒有 baudrate 限速，而產品 collect_until_prompt 以 PULL_POLL_SLICE（250 ms）
                // 輪詢搬移 RX 視窗（131072 字元，詳見 crates/sw-core/src/file_transfer.rs 設計取捨）；
                // 故背景 thread 分段送出並等 reader 讀空，模擬實體序列埠流速，總回應仍超過 RX 視窗。
                let at = w.iter().position(|x| x == "<").expect("pull 命令含 <");
                let data = f.lock().unwrap().get(&w[at + 1]).cloned().unwrap_or_default();
                let b64 = t::b64encode(&data);
                let body: String = b64
                    .as_bytes()
                    .chunks(76)
                    .map(|c| format!("{}\r\n", String::from_utf8_lossy(c)))
                    .collect();
                let full = format!("{}\r\n{body}{}\r\nroot@t:/# ", t::SENTINEL_BEGIN, t::SENTINEL_END);
                let full_bytes = full.into_bytes();
                let dev_thread = d.clone();
                // 插樁後產品處理一段 RX 慢一個數量級；餵流跟著放慢，模擬的仍是「產品來得及搬移視窗」的序列埠流速。
                let instrumented = std::env::var("SW_COVERAGE_INSTRUMENTED").as_deref() == Ok("1");
                let pace = std::time::Duration::from_millis(if instrumented { 800 } else { 150 });
                let handle = std::thread::spawn(move || {
                    for chunk in full_bytes.chunks(8192) {
                        dev_thread.push_rx(chunk);
                        let wait_limit =
                            std::time::Instant::now() + sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
                        while dev_thread.rx_bytes_pending() > 0
                            && std::time::Instant::now() < wait_limit
                        {
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        assert_eq!(
                            dev_thread.rx_bytes_pending(),
                            0,
                            "背景餵流等待 reader 讀空逾時（仍殘留 {} bytes）",
                            dev_thread.rx_bytes_pending()
                        );
                        std::thread::sleep(pace);
                    }
                });
                *feeder_slot.lock().unwrap() = Some(handle);
                return Vec::new();
            }
            format!("{}root@t:/# ", mini_shell(&f, &cmd)).into_bytes()
        }),
    );
    let tmp = Tmp::new();
    // 150 KiB 原始資料 → base64 約 204800 字元，超過 131072 字元 RX 視窗上限（OD-80／DF-26）
    let data: Vec<u8> = (0..150 * 1024u32).map(|i| (i % 251) as u8).collect();
    fs.lock().unwrap().insert("/tmp/large.bin".to_string(), data.clone());

    let out = tmp.path("large_back.bin");
    let r = rig.call(
        "file.pull",
        &format!(r#"{{"selector":"COM0","remote_path":"/tmp/large.bin","local_path":{}}}"#, json_string(&out)),
    );
    if let Some(handle) = feeder_handle.lock().unwrap().take() {
        handle.join().expect("大檔 pull 背景餵流執行緒不得逾時或 panic");
    }
    assert_eq!(keys(&r), ["ok", "bytes", "md5", "local_path", "version"], "{}", wire(&r));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(r.get("bytes"), Some(&PyValue::Int(PyInt::Small(data.len() as i128))));
    assert_eq!(r.get("md5"), Some(&PyValue::from(t::md5_hex(&data))));
    assert_eq!(r.get("local_path"), Some(&PyValue::from(out.clone())));
    assert_eq!(std::fs::read(&out).unwrap(), data);
}


/// BC-22 h4c9（裁決第 24 點缺口 3）：產品 Q（不覆寫為 0）、時鐘只由測試推進的 rig 上，經真 `Service::rpc` 的
/// `file.push`／`file.pull` 不等 Q。傳輸內部的每一行命令若套用 Q，時鐘凍結下會永遠等不到 due；
/// 證據是兩個 RPC 都在時鐘凍結（0 ns）下回覆成功、DUT 端檔案內容正確，且 COM0 的 RX 上沒有任何靜置事件。
/// 最後以一般 `command.submit` 對照：同一個 hook 在 line 命令上確實會收到 `Armed`（證明「沒有事件」不是 hook 失效）。
#[test]
fn bc22_rpc_file_transfer_does_not_wait_for_q_under_product_quiet() {
    use sw_core::uart_bridge::LineQuietEvent;
    use sw_pal::Clock;

    const Q_115200: u64 = 55_555_555;
    let rig = ServiceRig::build_formula_line_quiet(RigSpec {
        yaml: format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".to_string()],
    });
    assert_eq!(rig.clock.mono_ns(), 0, "bootstrap 到 READY 全程沒有時間消耗");
    let sid = rig.mgr.resolve("COM0").expect("COM0 已建立");
    let (rx, _data, _probe, _epoch) = rig.mgr.actor_snapshot_for_test(&sid).expect("COM0 有 actor");
    assert_eq!(rx.line_quiet_override_for_test(), Some(Q_115200), "公式 Q rig：注入公式值");
    let (event_tx, events) = crossbeam_channel::unbounded();
    rx.set_line_quiet_hook_for_test(Some(Arc::new(move |event| {
        let _ = event_tx.send(event);
    })));
    let dev = rig.device(REAL_A);
    let fs = install_xfer_shell(dev);
    let tmp = Tmp::new();
    let data: Vec<u8> = (0..700u32).map(|i| (i % 253) as u8).collect();
    let local = tmp.path("q-src.bin");
    std::fs::write(&local, &data).unwrap();

    let pushed = rig.call(
        "file.push",
        &format!(r#"{{"selector":"COM0","local_path":{},"remote_path":"/tmp/q.bin","ack_mode":"none"}}"#, json_string(&local)),
    );
    assert_eq!(pushed.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&pushed));
    assert_eq!(pushed.get("bytes"), Some(&PyValue::Int(PyInt::Small(700))));
    assert_eq!(pushed.get("chunks"), Some(&PyValue::Int(PyInt::Small(2))));
    assert_eq!(fs.lock().unwrap().get("/tmp/q.bin"), Some(&data), "外部 oracle：DUT 端檔案內容");
    assert_eq!(rig.clock.mono_ns(), 0, "file.push 不等 Q：時鐘全程凍結");

    let back = tmp.path("q-back.bin");
    let pulled = rig.call(
        "file.pull",
        &format!(r#"{{"selector":"COM0","remote_path":"/tmp/q.bin","local_path":{}}}"#, json_string(&back)),
    );
    assert_eq!(pulled.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&pulled));
    assert_eq!(std::fs::read(&back).unwrap(), data);
    assert_eq!(rig.clock.mono_ns(), 0, "file.pull 不等 Q：時鐘全程凍結");
    assert_eq!(events.try_recv().ok(), None, "檔案傳輸不得產生任何靜置事件（Armed／Deferred／Committed）");
    assert_eq!(
        rig.session("COM0").unwrap().get("foreground_busy"),
        Some(&PyValue::Bool(false)),
        "傳輸結束後釋放前景槽"
    );

    // 對照：同一個 session 的一般 line 命令會等 Q，hook 收得到 `Armed`。
    let reply: &[u8] = b"printf X\r\nX\r\nroot@t:/# ";
    let base = rx_baseline(&rx);
    dev.on_tx_reply(b"printf X\n", reply);
    let submitted = rig.call("command.submit", r#"{"selector":"COM0","cmd":"printf X","timeout_s":2.0}"#);
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&submitted));
    let cmd_id = submitted.get("cmd_id").and_then(PyValue::as_str).expect("cmd_id").to_string();
    // `Armed` 在 reader 讀到回覆時就會發出（早於發布）；先等整段回覆發布，才可以推進時鐘（rc2fix-1，見 `wait_reply_published`）。
    wait_reply_published(&rx, &base, reply, "命令的整段回覆");
    let armed = events.recv_timeout(std::time::Duration::from_secs(10)).expect("line 命令應發出 Armed");
    let LineQuietEvent::Armed { at_ns, due_ns } = armed else {
        panic!("第一個靜置事件應為 Armed：{armed:?}");
    };
    assert_eq!(due_ns, at_ns + Q_115200, "line 命令等產品 Q");
    rig.clock.advance(std::time::Duration::from_nanos(Q_115200));
    wait_until("一般命令在 Q 採用後完成", || {
        let got = rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
        matches!(got.get("command"), Some(PyValue::Dict(record)) if record.get("status").and_then(PyValue::as_str) == Some("done"))
    });
}
