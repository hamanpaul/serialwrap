//! 0.5.3 D2（記憶體第二段）：落地檔在 RPC 與 daemon 行程層的行為。
//!
//! - P3：落地內容讀不到時，`command.result_tail` 與 `command.get` 回 RPC 例外（framing 的 `EXCEPTION`），
//!   不回 `ok:true` 加空內容（service 原本會把 session 的失敗回應吞掉、改回 fallback 的空 chunks）。
//! - P1／P5／P7（真 daemon、PTY 假 DUT，POSIX）：`<state_dir>/spool` 0700、檔案 0600；啟動清掉前一次的殘留、
//!   別人的檔案不動；正常停止刪除、被 kill 後由下一次啟動清掉；落地檔不含密碼、每一行都在 WAL RX 裡。
#![cfg(feature = "test-fakes")]

mod support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::*;
use sw_core::spool::{Spool, is_spool_file_name, spool_dir_for};
use sw_pal::spool_fs::fault::{FaultPlan, FaultSpoolFs};
use sw_proto::pyjson::{PyDict, PyValue};

fn unique_root(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("sw-v053-d2r-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("建立測試目錄");
    root
}

fn spool_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|it| {
            it.map(|e| e.expect("目錄項"))
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| is_spool_file_name(n))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn cmd_id(reply: &PyDict) -> String {
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    reply
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("submit 回 cmd_id")
        .to_string()
}

fn wait_done(rig: &ServiceRig, id: &str) {
    wait_until(&format!("command {id} done"), || {
        rig.registry
            .get_meta(id)
            .and_then(|r| r.get("status").and_then(PyValue::as_str).map(str::to_string))
            .as_deref()
            == Some("done")
    });
}

/// P3：RPC 層讀取失敗回例外；恢復後回應與失敗前相同。
#[test]
fn p3_rpc_read_failure_is_exception_not_empty_success() {
    let root = unique_root("p3");
    let plan = FaultPlan::new();
    let fs = FaultSpoolFs::new(sw_pal::spool_fs::native(), plan.clone());
    let warnings = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = warnings.clone();
    let spool = Spool::open(
        &*fs,
        &spool_dir_for(&root),
        Arc::new(move |m: String| sink.lock().unwrap().push(m)),
    )
    .expect("開啟落地檔目錄");
    let rig = ServiceRig::build(RigSpec {
        yaml: format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 20.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".into()],
    });
    assert!(rig.registry.set_spool(spool.clone()));
    rig.mgr.set_capture_spool(spool.clone());
    let dev = rig.device(REAL_A).clone();

    rig.clock.advance(Duration::from_millis(100));
    dev.on_tx_reply(b"dmesg\n", b"dmesg\r\nline1\r\nline2\r\nroot@t:/# ");
    let bg = cmd_id(&rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"dmesg","mode":"bg","timeout_s":20.0}"#,
    ));
    wait_done(&rig, &bg);

    let big: String = (0..40).map(|i| format!("out-{i:03} {}\r\n", "b".repeat(40))).collect();
    rig.clock.advance(Duration::from_millis(100));
    dev.on_tx_reply(b"cat big\n", format!("cat big\r\n{big}root@t:/# ").as_bytes());
    let fg = cmd_id(&rig.call("command.submit", r#"{"selector":"COM0","cmd":"cat big","timeout_s":20.0}"#));
    wait_done(&rig, &fg);
    assert!(spool.wait_idle(Duration::from_secs(10)));
    let files = spool_files(&spool_dir_for(&root));
    assert!(files.iter().any(|n| n.contains("-c")) && files.iter().any(|n| n.contains("-o")), "{files:?}");

    let tail_params = format!(r#"{{"cmd_id":"{bg}","from_chunk":0,"limit":200}}"#);
    let get_params = format!(r#"{{"cmd_id":"{fg}"}}"#);
    let tail_ok = rig.call("command.result_tail", &tail_params);
    assert_eq!(tail_ok.get("ok"), Some(&PyValue::Bool(true)), "{tail_ok:?}");
    assert!(format!("{tail_ok:?}").contains("line1"), "{tail_ok:?}");
    let get_ok = rig.call("command.get", &get_params);
    assert!(format!("{get_ok:?}").contains("out-039"), "{get_ok:?}");

    *plan.read_error.lock().unwrap() = Some(FaultPlan::eio());
    let e = rig.call_err("command.result_tail", &tail_params);
    assert!(e.message.contains("[Errno 5]"), "{}", e.message);
    let e = rig.call_err("command.get", &get_params);
    assert!(e.message.contains("[Errno 5]"), "{}", e.message);

    *plan.read_error.lock().unwrap() = None;
    assert_eq!(rig.call("command.result_tail", &tail_params), tail_ok);
    assert_eq!(rig.call("command.get", &get_params), get_ok);
    assert!(warnings.lock().unwrap().is_empty(), "{:?}", warnings.lock().unwrap());
    drop(rig);
    spool.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// D6／G3：真的 capture 由 framing 分頁讀回。writer 已收工時，讀到空頁即整理一次空頁、不另建 writer；讀回前後的
/// 內容、游標與丟棄計數完全相同。
#[test]
fn d6_read_back_releases_heap_without_changing_the_capture() {
    use sw_daemon::framing::{serve_connection, ConnStop, RpcStopAccept};
    use sw_proto::pyjson;
    struct Requests(std::io::Cursor<Vec<u8>>, Arc<Mutex<Vec<u8>>>);
    impl std::io::Read for Requests {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> { self.0.read(buf) }
    }
    impl std::io::Write for Requests {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> { self.1.lock().unwrap().write(buf) }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    impl sw_pal::traits::RpcServerStream for Requests {
        fn shutdown_read(&mut self) -> sw_pal::traits::PalResult<()> { Ok(()) }
        fn set_read_timeout(&mut self, _d: Option<Duration>) -> sw_pal::traits::PalResult<()> { Ok(()) }
    }

    let root = unique_root("d6");
    let spool = Spool::open_with(
        &*sw_pal::spool_fs::native(),
        &spool_dir_for(&root),
        Arc::new(|m| panic!("不應有警告：{m}")),
        sw_core::spool::SpoolOptions { writer_idle: Duration::from_millis(20), ..Default::default() },
    )
    .expect("開啟落地檔目錄");
    let rig = ServiceRig::build(RigSpec {
        yaml: format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 20.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".into()],
    });
    assert!(rig.registry.set_spool(spool.clone()));
    rig.mgr.set_capture_spool(spool.clone());
    rig.clock.advance(Duration::from_millis(100));
    let output: String = (0..6000).map(|i| format!("row-{i:05} {}\r\n", "c".repeat(48))).collect();
    rig.device(REAL_A).on_tx_reply(b"dmesg\n", format!("dmesg\r\n{output}root@t:/# ").as_bytes());
    let bg = cmd_id(&rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"dmesg","mode":"bg","timeout_s":20.0}"#,
    ));
    wait_done(&rig, &bg);
    let page = |from: u64| format!(r#"{{"cmd_id":"{bg}","from_chunk":{from},"limit":1000000}}"#);
    wait_until("capture 結案", || {
        rig.clock.advance(Duration::from_millis(100));
        rig.call("command.result_tail", &page(0)).get("status") == Some(&PyValue::from("done"))
    });
    assert!(spool.wait_writer_stopped(Duration::from_secs(30)), "寫入執行緒應已收工");
    let before = rig.call("command.result_tail", &page(0));
    let trims = (spool.heap_trims(), spool.writer_spawn_count());

    let (stop, _stopped) = crossbeam_channel::bounded(1);
    let handler = sw_daemon::service::ServiceHandler::new(rig.svc.clone(), stop, RpcStopAccept::new());
    let written = Arc::new(Mutex::new(Vec::new()));
    let input: String = [0, 1_000_000]
        .map(|from| format!("{{\"method\":\"command.result_tail\",\"params\":{}}}\n", page(from)))
        .concat();
    let stream = Requests(std::io::Cursor::new(input.into_bytes()), written.clone());
    serve_connection(Box::new(stream), &handler, &ConnStop::new());
    assert_eq!((spool.heap_trims(), spool.writer_spawn_count()), (trims.0 + 1, trims.1));

    let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
    let mut pages = text.lines().map(|line| match pyjson::loads(line).unwrap() {
        PyValue::Dict(page) => page,
        other => panic!("回應不是物件：{other:?}"),
    });
    let (first, last) = (pages.next().unwrap(), pages.next().unwrap());
    let content: String = first.get("chunks").and_then(PyValue::as_array).unwrap()
        .iter().filter_map(PyValue::as_str).collect();
    // capture 存的是換行正規化後的內容。
    assert!(content.contains(&output.replace("\r\n", "\n")), "內容不完整：{} bytes", content.len());
    assert!(last.get("chunks").and_then(PyValue::as_array).unwrap().is_empty());
    for key in ["chunks", "next_chunk", "dropped_chunks", "status", "from_seq", "last_seq"] {
        assert_eq!(first.get(key), before.get(key), "{key}");
    }
    assert_eq!(rig.call("command.result_tail", &page(0)), before, "讀回之後再查，結果相同");
    drop(rig);
    spool.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// 標準 base64 解碼（測試用；不引入相依套件）。
#[cfg(all(test, unix))]
fn b64(s: &str) -> Vec<u8> {
    let val = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("非 base64 字元 {c}"),
        }
    };
    let bytes: Vec<u8> = s.bytes().filter(|&c| c != b'=').collect();
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= val(c) << (18 - 6 * i);
        }
        for i in 0..chunk.len().saturating_sub(1) {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    out
}

/// 送出命令並等到 done，回 cmd_id。
#[cfg(all(test, unix))]
fn submit_done(env: &IsolatedEnv, params: &str) -> String {
    let r = rpc_value(&env.socket, "command.submit", params);
    let id = r["cmd_id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "submit 未取得 cmd_id：{r:?}");
    let deadline = std::time::Instant::now() + LONG;
    while command_get(&env.socket, &id)["status"] != "done" {
        assert!(std::time::Instant::now() < deadline, "命令未完成：{id}");
        std::thread::sleep(Duration::from_millis(50));
    }
    id
}

#[cfg(all(test, unix))]
fn wait_files(dir: &Path, what: &str, mut cond: impl FnMut(&[String]) -> bool) -> Vec<String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let files = spool_files(dir);
        if cond(&files) {
            return files;
        }
        assert!(std::time::Instant::now() < deadline, "等待落地檔逾時：{what}：{files:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 真 daemon（PTY 假 DUT、帳密登入）：落地目錄的位置、權限、啟動清殘留、正常停止與被 kill 後重啟的清理，
/// 以及落地檔不含密碼、每一行都在 WAL RX 裡。
#[cfg(all(test, unix))]
#[test]
fn real_daemon_spool_lifecycle_and_no_secret() {
    use sw_pal::spool_fs::fault::mode_bits;
    let password = "PwMark-d2-5e17";
    let env = isolated_env_with_pty_target_password(password);
    // 測試環境的 WAL 目錄不在 `<state_dir>/wal`，等同使用者把 WAL 改放別處：落地檔跟著 WAL，state 目錄不得出現。
    let dir = env.wal_dir.join("spool");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("swsp-abc-c1.spool"), b"leftover").unwrap();
    std::fs::write(dir.join("notes.txt"), b"foreign").unwrap();

    let mut d = DaemonProc::spawn(&env, &[]);
    wait_ready(&env, "COM0");
    assert!(spool_files(&dir).is_empty(), "啟動時清掉前一次的殘留：{:?}", spool_files(&dir));
    assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"foreign", "別人的檔案不動");
    assert_eq!(mode_bits(&dir), Some(0o700), "目錄 0700");

    let long = "d2".repeat(800);
    let bg = submit_done(
        &env,
        &format!(r#"{{"selector":"COM0","cmd":"echo bg-{long}","mode":"bg","timeout_s":20.0}}"#),
    );
    let fg = submit_done(&env, &format!(r#"{{"selector":"COM0","cmd":"echo fg-{long}","timeout_s":20.0}}"#));
    let files = wait_files(&dir, "capture 與大輸出", |f| {
        f.iter().any(|n| n.contains("-c")) && f.iter().any(|n| n.contains("-o"))
    });
    for f in &files {
        assert_eq!(mode_bits(&dir.join(f)), Some(0o600), "檔案 0600：{f}");
    }
    let tail = rpc_value(
        &env.socket,
        "command.result_tail",
        &format!(r#"{{"cmd_id":"{bg}","from_chunk":0,"limit":200}}"#),
    );
    assert!(format!("{tail:?}").contains("bg-d2d2"), "{tail:?}");
    assert!(command_get(&env.socket, &fg)["stdout"].as_str().is_some_and(|s| s.contains("fg-d2d2")));

    let wal = std::fs::read_to_string(env.wal_dir.join("raw.wal.ndjson")).expect("讀 WAL");
    let wal_rx: String = wal
        .lines()
        .filter_map(|l| sw_proto::pyjson::loads(l).ok())
        .filter_map(|v| match v {
            PyValue::Dict(d) if d.get("dir").and_then(PyValue::as_str) == Some("RX") => {
                d.get("payload_b64").and_then(PyValue::as_str).map(|p| String::from_utf8_lossy(&b64(p)).into_owned())
            }
            _ => None,
        })
        .collect();
    assert!(!wal_rx.contains(password), "前提：WAL 不含密碼");
    for f in &files {
        let text = String::from_utf8(std::fs::read(dir.join(f)).unwrap()).expect("落地檔是 UTF-8");
        assert!(!text.contains(password), "落地檔不含密碼：{f}");
        for line in text.split(['\r', '\n']).filter(|l| !l.is_empty()) {
            assert!(wal_rx.contains(line), "落地檔內容都在 WAL RX 裡：{f}：{line:?}");
        }
    }

    rpc_once(&env.socket, STOP);
    assert_eq!(d.wait(LONG).code(), Some(0), "{}", d.stderr());
    assert!(spool_files(&dir).is_empty(), "正常停止刪除：{:?}", spool_files(&dir));
    assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"foreign");
    assert!(!d.stderr().contains("落地檔"), "正常路徑不告警：{}", d.stderr());

    // 被 kill（SIGKILL）後留下的落地檔由下一次啟動清掉。
    let d2 = DaemonProc::spawn(&env, &[]);
    wait_ready(&env, "COM0");
    let _ = submit_done(
        &env,
        &format!(r#"{{"selector":"COM0","cmd":"echo k-{long}","mode":"bg","timeout_s":20.0}}"#),
    );
    let _ = wait_files(&dir, "kill 前已落地", |f| !f.is_empty());
    drop(d2); // DaemonProc 的 Drop 送 SIGKILL
    std::thread::sleep(Duration::from_millis(200));
    assert!(!spool_files(&dir).is_empty(), "kill 後留下殘留");
    // 被 kill 的 daemon 沒有解除假 DUT PTY 的獨占（TIOCEXCL），重啟後不一定接得上 COM0；落地檔的清理在
    // 開始服務 RPC 之前就完成，這裡只等 socket 可用。
    let mut d3 = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, SHORT);
    assert!(spool_files(&dir).is_empty(), "重啟時清掉：{:?}", spool_files(&dir));
    assert!(!env.state_dir.join("spool").exists(), "WAL 改放別處時 state 目錄不得有落地檔目錄");
    assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"foreign");
    rpc_once(&env.socket, STOP);
    assert_eq!(d3.wait(LONG).code(), Some(0), "{}", d3.stderr());
}
