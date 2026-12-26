//! BC-50 L7：真 CLI 與 POSIX router 經隔離 socket 取得慢 actor 的清單，不開 UART。
#![cfg(feature = "test-fakes")]

mod support;
#[path = "support/handoff_cli.rs"]
mod handoff_cli;

use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::*;
use sw_core::session_core::SessionRequest;
use sw_daemon::framing::{RpcHandler, RpcServer};
use sw_pal::traits::ListenOptions;
use sw_proto::pycompat::PyErr;
use sw_proto::pyjson::{loads, PyDict, PyValue};

struct Handler {
    manager: Arc<sw_core::session_manager::SessionManager>,
    vtty: String,
    attached: Mutex<Vec<String>>,
}

impl RpcHandler for Handler {
    fn call(&self, method: &str, params: &PyDict) -> Result<PyDict, PyErr> {
        Ok(match method {
            "session.list" => {
                // 模擬掃描與分派成本；actor 已由下方交握暫停，不靠這段時間猜進度。
                std::thread::sleep(Duration::from_millis(350));
                sw_proto::pydict! { "ok" => true, "sessions" => self.manager.list_sessions().into_iter().map(PyValue::Dict).collect::<Vec<_>>() }
            }
            "session.console_attach" => {
                self.attached.lock().unwrap().push(params.get("selector").and_then(PyValue::as_str).unwrap().into());
                sw_proto::pydict! { "ok" => true, "client_id" => "test-console", "vtty" => self.vtty.clone() }
            }
            _ => sw_proto::pydict! { "ok" => true },
        })
    }
    fn request_stop(&self) {}
}

#[test]
fn bc50_default_cli_and_posix_router_receive_list_with_unresponsive_com0() {
    let env = isolated_env();
    let rig = ServiceRig::two_shells();
    let sid = rig.mgr.resolve("COM0").unwrap();
    let (entered, resume) = rig.mgr.pause_next_request_for_test(&sid).unwrap();
    let manager = rig.mgr.clone();
    let paused = std::thread::spawn(move || manager.route(&sid, SessionRequest::GetState, Duration::from_secs(60)));
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let vtty = env.root.join("console-file");
    std::fs::write(&vtty, "").unwrap();
    let handler = Arc::new(Handler { manager: rig.mgr.clone(), vtty: vtty.display().to_string(), attached: Mutex::new(Vec::new()) });
    let platform = sw_pal::native();
    let listener = platform.rpc_listen.bind(&endpoint_spec(&env.socket), &ListenOptions {
        mode: 0o600, group: None, ensure_dir_mode: Some(0o700),
    }).unwrap();
    let server = RpcServer::start(listener, handler.clone());
    let cli = handoff_cli::feature_cli_path();
    // 同一隔離服務同時承接兩筆預設五秒查詢；不得被測試掛鉤表的鎖串行化。
    let start_list = || Command::new(&cli).args(["--socket", &env.endpoint, "session", "list"])
        .envs(&env.vars).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let first = start_list();
    let second = start_list();
    let mut lists = vec![first.wait_with_output().unwrap(), second.wait_with_output().unwrap()];
    // 先收尾 actor／server 再斷言，紅燈也不得留下暫停的工作。
    let mut router_results = Vec::new();
    if platform.caps.path_flavor == sw_pal::PalPathFlavor::Posix {
        let minicom = env.root.join("minicom");
        std::fs::write(&minicom, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(Command::new("chmod").arg("+x").arg(&minicom).status().unwrap().success());
        for selector in [Some("COM0"), None] {
            // 明確選列與自動選列也必須在另一筆清單查詢進行中收到回覆。
            let concurrent = start_list();
            let mut command = Command::new("bash");
            command.arg(data_root().join("sw_core/assets/tools/minicom_router.sh"));
            if let Some(selector) = selector { command.arg(selector); }
            router_results.push(command.envs(&env.vars)
                .env("SERIALWRAP_BIN", &cli).env("SERIALWRAP_SOCKET", &env.endpoint)
                .env("SERIALWRAP_AUTO_START_DAEMON", "0").env("SERIALWRAP_ATTACH_WHEN_NOT_READY", "0")
                .env("MINICOM_BIN", &minicom).env("MINICOM_AUTO_CAPTURE", "0")
                .env("BLOG_DIR", &env.log_dir).env("TMPDIR", &env.root)
                .output().unwrap());
            lists.push(concurrent.wait_with_output().unwrap());
        }
    }
    resume.send(()).unwrap();
    paused.join().unwrap().unwrap();
    assert!(server.join_handlers(Instant::now() + Duration::from_secs(10)).is_empty());
    for list in &lists { assert_list(list); }
    if !router_results.is_empty() {
        let explicit = &router_results[0];
        assert_eq!(explicit.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&explicit.stderr).contains("未回應"), "{}", String::from_utf8_lossy(&explicit.stderr));
        assert!(router_results[1].status.success(), "{}", String::from_utf8_lossy(&router_results[1].stderr));
        assert_eq!(*handler.attached.lock().unwrap(), vec!["COM1"]);
    }
}

fn assert_list(list: &Output) {
    assert!(list.status.success(), "預設五秒 CLI 應收到清單：{}", String::from_utf8_lossy(&list.stdout));
    let reply = loads(std::str::from_utf8(&list.stdout).unwrap()).unwrap();
    let rows = reply["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["com"], "COM0");
    assert_eq!(rows[0]["stale"], true);
    assert_eq!(rows[1]["com"], "COM1");
    assert_eq!(rows[1]["state"], "READY");
    let PyValue::Dict(healthy) = &rows[1] else { panic!("正常列應為物件"); };
    assert!(healthy.get("stale").is_none());
}
