#![cfg(feature = "test-fakes")]

mod support;

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use support::*;
use sw_pal::fakes::serial::{FakeDevice, FakeWriteStep};
use sw_proto::pyjson::{PyDict, PyValue};

fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(Instant::now() < deadline, "等待逾時：{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

struct TempTransferDir(std::path::PathBuf);

impl TempTransferDir {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "sw-i306-rpc-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for TempTransferDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tx_records(rig: &ServiceRig) -> usize {
    let bytes = rig.wfs.contents(&rig.wal.wal_path()).unwrap_or_default();
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| match row {
            PyValue::Dict(row) => row.get("dir").and_then(PyValue::as_str) == Some("TX"),
            _ => false,
        })
        .count()
}

#[derive(Debug)]
struct TxSnapshot {
    tx_len: usize,
    write_calls: usize,
    os_submits: usize,
    wal_tx: usize,
    last_probe_at: PyValue,
}

fn tx_snapshot(rig: &ServiceRig, dev: &FakeDevice) -> TxSnapshot {
    TxSnapshot {
        tx_len: dev.tx_len(),
        write_calls: dev.write_calls(),
        os_submits: dev.os_submits(),
        wal_tx: tx_records(rig),
        last_probe_at: rig.session("COM0").unwrap()["last_probe_at"].clone(),
    }
}

fn rx_window_bytes(rig: &ServiceRig) -> u64 {
    rig.session("COM0")
        .expect("COM0 session")
        .get("rx_bytes_last_10s")
        .and_then(PyValue::as_i64)
        .and_then(|bytes| u64::try_from(bytes).ok())
        .expect("READY session 應回報 RX bytes")
}

fn rx_snapshot_len(rig: &ServiceRig) -> u64 {
    let sid = rig.mgr.resolve("COM0").expect("COM0 session id");
    let (rx, _, _, _) = rig
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("COM0 actor RX snapshot");
    rx.snapshot_len()
}

fn push_rpc_rx_and_wait(rig: &ServiceRig, dev: &FakeDevice, bytes: &[u8], before: u64, what: &str) {
    let expected_activity = before + bytes.len() as u64;
    let expected_snapshot = rx_snapshot_len(rig) + bytes.len() as u64;
    dev.push_rx(bytes);
    wait_for(what, || {
        rx_window_bytes(rig) >= expected_activity && rx_snapshot_len(rig) >= expected_snapshot
    });
}

/// 時鐘只由測試推進的 rig：probe 期限不會被等待者在主機忙時自行推進吃掉（issue 358）。
fn ready_reconfirm_pending_rig() -> ServiceRig {
    let rig = ServiceRig::build_controlled_clock(RigSpec {
        yaml: "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: 'echo __READY__${nonce}'\n    boot_done_regex: 'BOOT_DONE'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, device_by_id: /s/by-id/usb-A}\n".to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".into()],
    });
    let dev = rig.device(REAL_A);
    dev.push_rx(b"\r\nU-Boot 2024.01 (Jan 01)\r\n");
    wait_for("boot banner 建立 reconfirm pending", || {
        rig.session("COM0").is_some_and(|session| {
            session["ready_reconfirm_pending"] == PyValue::Bool(true)
                && !session["boot_quiet_remaining_s"].is_null()
        })
    });
    dev.push_rx(b"\r\nBOOT_DONE\r\n");
    wait_for(
        "boot_done_regex 清 quiet 並保留 reconfirm pending",
        || {
            rig.session("COM0").is_some_and(|session| {
                session["ready_reconfirm_pending"] == PyValue::Bool(true)
                    && session["boot_quiet_remaining_s"].is_null()
            })
        },
    );
    rig
}

fn ready_reconfirm_pending_nonzero_probe_rig() -> ServiceRig {
    let rig = ServiceRig::build(RigSpec {
        yaml: r#"profiles:
  t:
    platform: shell
    prompt_regex: '(?m)^root@t:.*# '
    ready_probe: >-
      printf '__SW_ST_%s_OK__\n' '${nonce}'; false
    boot_done_regex: 'BOOT_DONE'
    timeout_s: 2.0
targets:
  - {com: COM0, profile: t, device_by_id: /s/by-id/usb-A}
"#
        .to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".into()],
    });
    let dev = rig.device(REAL_A);
    dev.push_rx(b"\r\nU-Boot 2024.01 (Jan 01)\r\n");
    wait_for("boot banner 建立 reconfirm pending", || {
        rig.session("COM0").is_some_and(|session| {
            session["ready_reconfirm_pending"] == PyValue::Bool(true)
                && !session["boot_quiet_remaining_s"].is_null()
        })
    });
    dev.push_rx(b"\r\nBOOT_DONE\r\n");
    wait_for("boot_done_regex 清 quiet 並保留 reconfirm pending", || {
        rig.session("COM0").is_some_and(|session| {
            session["ready_reconfirm_pending"] == PyValue::Bool(true)
                && session["boot_quiet_remaining_s"].is_null()
        })
    });
    rig
}

fn probe_nonce_from_printf(tx: &str) -> String {
    tx.split_once("printf '__SW_ST_%s_OK__\\n' '")
        .and_then(|(_, rest)| rest.split('\'').next())
        .expect("TX 應含 ready_probe marker nonce")
        .to_string()
}

fn framework_marker_nonce_from_tx(tx: &str) -> String {
    tx.split_once("&& printf '\\n__SW_ST_%s_OK__\\n' '")
        .and_then(|(_, rest)| rest.split('\'').next())
        .expect("TX 應含框架 execution marker nonce")
        .to_string()
}

fn ready_newline_prompt_rig() -> ServiceRig {
    let rig = ServiceRig::build(RigSpec {
        yaml: "profiles:\n  t:\n    platform: shell\n    prompt_regex: '\\r?\\nroot@t:/# '\n    ready_probe: 'echo __READY__${nonce}'\n    timeout_s: 5.0\ntargets:\n  - {com: COM0, profile: t, device_by_id: /s/by-id/usb-A}\n".to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    });
    rig.device(REAL_A).push_rx(b"\r\nroot@t:/# ");
    rig.wait_state("COM0", "READY");
    rig
}

fn ready_any_line_prompt_rig() -> ServiceRig {
    let rig = ServiceRig::build(RigSpec {
        yaml: "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^.*'\n    ready_probe: 'echo __READY__${nonce}'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, device_by_id: /s/by-id/usb-A}\n".to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    });
    rig.device(REAL_A).push_rx(b"\r\nroot@t:/# ");
    rig.wait_state("COM0", "READY");
    rig
}

fn assert_busy(reply: &PyDict) {
    assert_eq!(reply["ok"], PyValue::Bool(true), "{reply:?}");
    assert!(
        matches!(
            reply.get("classification").and_then(PyValue::as_str),
            Some("SESSION_BUSY" | "SESSION_INTERACTIVE_BUSY")
        ),
        "忙碌 RPC 分類：{reply:?}"
    );
    assert_eq!(reply["recommended_action"], PyValue::from("wait"));
    assert!(
        reply.get("probe_ok").is_none(),
        "busy 不應宣稱探測結果：{reply:?}"
    );
    assert!(
        reply.get("probe_evidence").is_none(),
        "busy 不應捏造 probe_evidence：{reply:?}"
    );
}

fn assert_no_probe_delta(rig: &ServiceRig, dev: &FakeDevice, before: &TxSnapshot, scenario: &str) {
    assert_eq!(
        dev.tx_len(),
        before.tx_len,
        "{scenario}：busy RPC 不得新增 UART bytes"
    );
    assert_eq!(
        dev.write_calls(),
        before.write_calls,
        "{scenario}：busy RPC 不得新增 writer submit"
    );
    assert_eq!(
        dev.os_submits(),
        before.os_submits,
        "{scenario}：busy RPC 不得新增 OS submit"
    );
    assert_eq!(
        tx_records(rig),
        before.wal_tx,
        "{scenario}：busy RPC 不得新增 WAL TX"
    );
    assert_eq!(
        rig.session("COM0").unwrap()["last_probe_at"],
        before.last_probe_at,
        "{scenario}：busy RPC 不得更新 last_probe_at"
    );
}

fn advance_clock_until(rig: &ServiceRig, handle: &thread::JoinHandle<PyDict>, scenario: &str) {
    for _ in 0..80 {
        if handle.is_finished() {
            return;
        }
        rig.clock.advance(Duration::from_secs(1));
        rig.mgr.on_tick();
        // 測試決定性（二）T5：推進後等到靜止；2 ms 為步速上限（RPC 由未追蹤的執行緒送入，保留清單）。
        rig.settle();
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        handle.is_finished(),
        "{scenario}：FakeClock 前進後背景 RPC 應完成"
    );
}

fn echo_only_target(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line);
            let nonce = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(char::is_ascii_hexdigit)
                .collect::<String>();
            format!("__READY__{nonce}\r\nroot@t:/# ").into_bytes()
        }),
    );
}

#[test]
fn rpc_probe_evidence_preserves_each_boolean() {
    let rig = ServiceRig::ready_shell();
    let dev = rig.device(REAL_A);
    let tx_start = dev.tx_len();
    let reply = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
    assert_eq!(reply["probe_ok"], PyValue::Bool(true), "{reply:?}");
    let evidence = match &reply["probe_evidence"] {
        PyValue::Dict(evidence) => evidence,
        other => panic!("RPC 必須保留 probe_evidence object：{other:?}"),
    };
    for name in [
        "tx_complete",
        "execution_marker",
        "probe_rc_zero",
        "prompt_after_marker",
    ] {
        assert_eq!(evidence.get(name), Some(&PyValue::Bool(true)), "{reply:?}");
    }
    let tx = String::from_utf8_lossy(&dev.tx_since(tx_start)).into_owned();
    assert!(
        tx.contains("( echo __READY__"),
        "UART 應收到完整 probe 框架：{tx:?}"
    );
    let nonce = tx
        .split("__READY__")
        .nth(1)
        .unwrap()
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect::<String>();
    let marker_nonce = framework_marker_nonce_from_tx(&tx);
    assert_eq!(nonce.len(), 8);
    assert_eq!(marker_nonce.len(), 32);
    assert!(
        !tx.contains(&format!("__SW_ST_{marker_nonce}_OK__")),
        "預期執行標記不得出現在 UART TX：{tx:?}"
    );
    println!("UART_TX={tx:?}");
}

#[test]
fn rpc_echo_only_target_remains_unconfirmed() {
    let rig = Arc::new(ServiceRig::ready_shell());
    let dev = rig.device(REAL_A);
    echo_only_target(dev);
    let tx_start = dev.tx_len();
    let rpc_rig = Arc::clone(&rig);
    let handle = thread::spawn(move || {
        rpc_rig.call(
            "session.self_test",
            r#"{"selector":"COM0","timeout_s":0.1}"#,
        )
    });
    wait_for("echo-only probe TX", || dev.tx_len() > tx_start);
    advance_clock_until(&rig, &handle, "echo-only self-test");
    let reply = handle.join().unwrap();
    assert_eq!(reply["probe_ok"], PyValue::Bool(false), "{reply:?}");
    let evidence = match &reply["probe_evidence"] {
        PyValue::Dict(evidence) => evidence,
        other => panic!("probe_evidence object：{other:?}"),
    };
    assert_eq!(evidence["tx_complete"], PyValue::Bool(true));
    assert_eq!(evidence["execution_marker"], PyValue::Bool(false));
    assert_eq!(evidence["probe_rc_zero"], PyValue::Bool(false));
    assert_eq!(evidence["prompt_after_marker"], PyValue::Bool(false));
    assert_eq!(
        reply["classification"],
        PyValue::from("TARGET_UNRESPONSIVE")
    );
}

#[test]
fn rpc_probe_printed_marker_then_nonzero_rc_does_not_confirm_ready() {
    let rig = Arc::new(ready_reconfirm_pending_nonzero_probe_rig());
    let dev = rig.device(REAL_A);
    assert_eq!(
        rig.session("COM0").unwrap()["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "測試前置必須保留 reconfirm pending"
    );
    dev.clear_replies();

    let tx_start = dev.tx_len();
    let rpc_rig = Arc::clone(&rig);
    let handle = thread::spawn(move || {
        rpc_rig.call(
            "session.self_test",
            r#"{"selector":"COM0","timeout_s":0.5}"#,
        )
    });
    wait_for("非零 marker RPC probe TX", || dev.tx_len() > tx_start);
    let tx = String::from_utf8_lossy(&dev.tx_since(tx_start)).into_owned();
    let probe_nonce = probe_nonce_from_printf(&tx);
    let marker_nonce = framework_marker_nonce_from_tx(&tx);
    let response = format!("__SW_ST_{probe_nonce}_OK__\r\nroot@t:/# ");
    let rx_before = rx_window_bytes(&rig);
    push_rpc_rx_and_wait(
        &rig,
        dev,
        response.as_bytes(),
        rx_before,
        "RPC reader 已收到自訂 probe marker 與 prompt",
    );
    advance_clock_until(&rig, &handle, "自訂非零 marker RPC self-test");

    let reply = handle.join().unwrap();
    assert_eq!(reply["probe_ok"], PyValue::Bool(false), "{reply:?}");
    assert_eq!(reply["probe_evidence"]["tx_complete"], PyValue::Bool(true));
    assert_eq!(
        reply["probe_evidence"]["execution_marker"],
        PyValue::Bool(false)
    );
    assert_eq!(
        reply["probe_evidence"]["probe_rc_zero"],
        PyValue::Bool(false)
    );
    assert_eq!(
        reply["probe_evidence"]["prompt_after_marker"],
        PyValue::Bool(false)
    );
    assert_ne!(
        probe_nonce, marker_nonce,
        "框架 marker nonce 必須獨立於 ready_probe nonce"
    );
    assert_eq!(
        rig.session("COM0").unwrap()["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "失敗的 probe 不得呼叫 confirm_ready"
    );
}

/// `rpc_probe_evidence_reports_failure_scenarios_and_pending_state` 各情境的 DUT 回覆。
fn scenario_response(scenario: usize, tx: &[u8], nonce: &str, marker_nonce: &str) -> Vec<u8> {
    match scenario {
        // 完整實際 TX 回顯不能把 printf 格式字串當執行標記。
        0 => tx.to_vec(),
        // marker 有完整行界，但 marker 後沒有 prompt。
        1 => format!("__SW_ST_{marker_nonce}_OK__\r\n").into_bytes(),
        // nonce 回顯後，執行標記被其他輸出插斷，並帶有 prompt。
        2 => format!("__READY__{nonce}\r\n__SW_ST_{marker_nonce}_\r\nnoise_OK__\r\nroot@t:/# ")
            .into_bytes(),
        // marker 前後雜訊不影響完整 marker 與後續 prompt。
        _ => format!("noise before\r\n__SW_ST_{marker_nonce}_OK__\r\nnoise after\r\nroot@t:/# ")
            .into_bytes(),
    }
}

#[test]
fn rpc_probe_evidence_reports_failure_scenarios_and_pending_state() {
    for scenario in [0, 1, 2, 3] {
        // 時鐘只由測試推進：0.5 秒 probe 期限不會被等待者在主機忙時自行推進吃掉，只在測試確認等待者已看過
        // 完整回應後、由下方 `advance_clock_until` 推進到期（issue 358）。
        let rig = Arc::new(ready_reconfirm_pending_rig());
        let dev = rig.device(REAL_A);
        dev.clear_replies();
        let pending_before = rig.session("COM0").unwrap()["ready_reconfirm_pending"].clone();
        assert_eq!(
            pending_before,
            PyValue::Bool(true),
            "驗收前置必須是 READY reconfirm pending，而不是只記錄 READY 初值"
        );
        let tx_start = dev.tx_len();
        let snapshot_before = rx_snapshot_len(&rig);
        // DUT 回覆在完整 probe 行寫出的當下觸發（同 rpc_newline_prefixed_prompt_after_marker_confirms_ready）：
        // 測試執行緒觀察 TX 後才補推 RX，排程延遲可能耗盡 0.5 秒的 probe 視窗。
        let replied_chars = Arc::new(std::sync::Mutex::new(None::<u64>));
        let replied_chars_in_reply = Arc::clone(&replied_chars);
        dev.on_tx_match(
            r"__SW_ST_",
            Box::new(move |line: &[u8]| {
                let tx_text = String::from_utf8_lossy(line).into_owned();
                let nonce = tx_text
                    .split("__READY__")
                    .nth(1)
                    .unwrap_or("")
                    .chars()
                    .take_while(char::is_ascii_hexdigit)
                    .collect::<String>();
                let marker_nonce = framework_marker_nonce_from_tx(&tx_text);
                let response = scenario_response(scenario, line, &nonce, &marker_nonce);
                *replied_chars_in_reply.lock().unwrap() =
                    Some(String::from_utf8_lossy(&response).chars().count() as u64);
                response
            }),
        );
        let rpc_rig = Arc::clone(&rig);
        let handle = thread::spawn(move || {
            rpc_rig.call(
                "session.self_test",
                r#"{"selector":"COM0","timeout_s":0.5}"#,
            )
        });
        wait_for("RPC probe TX", || dev.tx_len() > tx_start);
        let tx = dev.tx_since(tx_start);
        let tx_text = String::from_utf8_lossy(&tx).into_owned();
        let nonce = tx_text
            .split("__READY__")
            .nth(1)
            .unwrap_or("")
            .chars()
            .take_while(char::is_ascii_hexdigit)
            .collect::<String>();
        let marker_nonce = framework_marker_nonce_from_tx(&tx_text);
        assert_eq!(nonce.len(), 8, "probe TX 應含完整 nonce：{tx_text:?}");
        assert_eq!(
            marker_nonce.len(),
            32,
            "框架 marker nonce 應獨立產生：{tx_text:?}"
        );
        let expected_tx = format!(
            "( echo __READY__{nonce} ) && printf '\\n__SW_ST_%s_OK__\\n' '{marker_nonce}'\n"
        );
        assert_eq!(tx_text, expected_tx, "測試 DUT 只依完整 shell 框架回覆");
        assert!(!tx_text.contains(&format!("__SW_ST_{marker_nonce}_OK__")));
        wait_for("DUT 已依完整 probe 行回覆", || replied_chars.lock().unwrap().is_some());
        let expected_snapshot = snapshot_before + replied_chars.lock().unwrap().unwrap_or(0);
        wait_for("RPC reader 已把完整情境回應寫入 RX snapshot", || {
            rx_snapshot_len(&rig) >= expected_snapshot
        });
        // 回應進入視窗不代表 self-test 等待者已重新檢查過視窗：期限若在它醒來之前到期，證據就以舊視窗判定
        //（scenario 1 的 execution_marker=false，issue 358）。推進時鐘前先等等待者看過完整回應這個明確事件；
        // 判定欄位仍由產品依它看到的內容決定，期望值不變。
        let rx = {
            let sid = rig.mgr.resolve("COM0").expect("COM0 session id");
            rig.mgr
                .actor_snapshot_for_test(&sid)
                .expect("COM0 actor RX snapshot")
                .0
        };
        wait_for("self-test 等待者已看過完整情境回應", || {
            rx.regex_wait_snapshot_end_for_test() >= expected_snapshot
        });

        let expected = match scenario {
            0 | 2 => [true, false, false, false],
            1 => [true, true, true, false],
            _ => [true, true, true, true],
        };
        if expected.iter().all(|value| *value) {
            wait_for("完整 marker 與後續 prompt 完成 RPC", || {
                handle.is_finished()
            });
        } else {
            advance_clock_until(&rig, &handle, "RPC self-test evidence scenario");
        }
        let reply = handle.join().unwrap();
        assert_eq!(
            reply["probe_ok"],
            PyValue::Bool(expected.iter().all(|value| *value)),
            "scenario={scenario}: {reply:?}"
        );
        let evidence = match &reply["probe_evidence"] {
            PyValue::Dict(evidence) => evidence,
            other => panic!("probe_evidence object：{other:?}"),
        };
        for (name, expected_value) in [
            "tx_complete",
            "execution_marker",
            "probe_rc_zero",
            "prompt_after_marker",
        ]
        .into_iter()
        .zip(expected)
        {
            assert_eq!(
                evidence.get(name),
                Some(&PyValue::Bool(expected_value)),
                "scenario={scenario}, field={name}: {reply:?}"
            );
        }
        let expected_pending = PyValue::Bool(!expected.iter().all(|value| *value));
        assert_eq!(
            rig.session("COM0").unwrap()["ready_reconfirm_pending"],
            expected_pending,
            "scenario={scenario}：失敗須保留 pending，完整成功才可清除"
        );
    }
}

#[test]
fn rpc_newline_prefixed_prompt_after_marker_confirms_ready() {
    let rig = ready_newline_prompt_rig();
    let dev = rig.device(REAL_A);
    dev.clear_replies();
    let tx_start = dev.tx_len();
    dev.on_tx_match(
        r"__SW_ST_",
        Box::new(|line: &[u8]| {
            let tx_text = String::from_utf8_lossy(line);
            let marker_nonce = framework_marker_nonce_from_tx(&tx_text);
            format!("__SW_ST_{marker_nonce}_OK__\r\nroot@t:/# ").into_bytes()
        }),
    );
    let reply = rig.call(
        "session.self_test",
        r#"{"selector":"COM0","timeout_s":0.5}"#,
    );
    let tx = dev.tx_since(tx_start);
    let tx_text = String::from_utf8_lossy(&tx);
    let nonce = tx_text
        .split("__READY__")
        .nth(1)
        .unwrap_or("")
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect::<String>();
    let marker_nonce = framework_marker_nonce_from_tx(&tx_text);
    assert_eq!(nonce.len(), 8, "probe TX 應含完整 nonce：{tx_text:?}");
    assert_eq!(
        marker_nonce.len(),
        32,
        "框架 marker nonce 應獨立產生：{tx_text:?}"
    );

    assert_eq!(reply["probe_ok"], PyValue::Bool(true), "{reply:?}");
    assert_eq!(
        reply["probe_evidence"],
        PyValue::Dict(sw_proto::pydict! {
            "tx_complete" => true,
            "execution_marker" => true,
            "probe_rc_zero" => true,
            "prompt_after_marker" => true,
        })
    );
}

#[test]
fn rpc_any_line_prompt_after_marker_confirms_ready() {
    let rig = ready_any_line_prompt_rig();
    let dev = rig.device(REAL_A);
    dev.clear_replies();
    let tx_start = dev.tx_len();
    // DUT 回覆在完整 probe 行寫出的當下觸發（同 `rpc_newline_prefixed_prompt_after_marker_confirms_ready`），不再由測試
    // 執行緒觀察 TX 後才補推 RX：自行推進的假時鐘不會因測試執行緒的排程或 reader 被延遲而先耗盡 2 秒 probe 視窗。
    // 回覆沿用 probe 指令真正的輸出形狀：`printf '\n__SW_ST_%s_OK__\n'` 先輸出換行，所以 marker 一定在行首；
    // 原本的回覆省略了這個換行，只在「probe 起點之後的第一個位元組就是 marker」時才成立——reader 每筆被延遲時，
    // 起點之後會先收進前一輪遺留的位元組，marker 落在行中而不被 `(?m)^` 比對到。marker 與 any-line prompt 仍在同一個 chunk。
    dev.on_tx_match(
        r"__SW_ST_",
        Box::new(|line: &[u8]| {
            let tx_text = String::from_utf8_lossy(line);
            let marker_nonce = framework_marker_nonce_from_tx(&tx_text);
            format!("\r\n__SW_ST_{marker_nonce}_OK__\r\nroot@t:/# ").into_bytes()
        }),
    );
    let reply = rig.call(
        "session.self_test",
        r#"{"selector":"COM0","timeout_s":2.0}"#,
    );
    let tx = dev.tx_since(tx_start);
    let tx_text = String::from_utf8_lossy(&tx);
    let nonce = tx_text
        .split("__READY__")
        .nth(1)
        .unwrap_or("")
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect::<String>();
    let marker_nonce = framework_marker_nonce_from_tx(&tx_text);
    assert_eq!(nonce.len(), 8, "probe TX 應含完整 nonce：{tx_text:?}");
    assert_eq!(
        marker_nonce.len(),
        32,
        "框架 marker nonce 應獨立產生：{tx_text:?}"
    );
    assert_eq!(reply["probe_ok"], PyValue::Bool(true), "{reply:?}");
    assert_eq!(
        reply["probe_evidence"],
        PyValue::Dict(sw_proto::pydict! {
            "tx_complete" => true,
            "execution_marker" => true,
            "probe_rc_zero" => true,
            "prompt_after_marker" => true,
        })
    );
}

/// 提交前 drain 的拒絕須經實際 RPC framing 與 golden 錯誤碼一致，且不得提交任何 UART 位元組。
#[test]
fn rpc_self_test_drain_before_submit_matches_golden() {
    use std::io::{Read, Write};
    use sw_daemon::framing::{serve_connection, ConnStop, RpcStopAccept};
    use sw_daemon::service::ServiceHandler;
    use sw_pal::fakes::mem_stream::MemStream;

    let rig = ServiceRig::build_controlled_clock(RigSpec {
        yaml: "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: 'echo __READY__${nonce}'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, device_by_id: /s/by-id/usb-A}\n".into(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".into()],
    });
    rig.clock.advance(Duration::from_secs(11));
    rig.settle();
    let dev = rig.device(REAL_A);
    let submits = dev.os_submits();
    dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    struct Resume<'a>(&'a FakeDevice);
    impl Drop for Resume<'_> {
        fn drop(&mut self) {
            self.0.release_pause();
        }
    }
    let resume = Resume(dev);
    let (mut client, server) = MemStream::pair();
    let (stop, _stop_rx) = crossbeam_channel::bounded(1);
    let handler = ServiceHandler::new(Arc::clone(&rig.svc), stop, RpcStopAccept::new());
    let rpc = thread::spawn(move || serve_connection(Box::new(server), &handler, &ConnStop::new()));
    client
        .write_all(b"{\"id\":1,\"method\":\"session.self_test\",\"params\":{\"selector\":\"COM0\"}}\n")
        .unwrap();
    client.close_write();
    assert!(
        dev.wait_paused(sw_pal::fakes::settle::SETTLE_HARD_LIMIT),
        "probe 應停在提交之前"
    );
    let fence = rig.mgr.fence_for_test("COM0").expect("COM0 fence");
    let svc = Arc::clone(&rig.svc);
    let release = thread::spawn(move || {
        let mut params = PyDict::new();
        params.insert("selector", PyValue::from("COM0"));
        svc.rpc("device.release", &params)
    });
    let deadline = Instant::now() + sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
    while !fence.with(|f| f.frozen) {
        assert!(Instant::now() < deadline, "release 應先凍結 fence");
        thread::sleep(Duration::from_millis(1));
    }
    drop(resume);
    let mut wire = Vec::new();
    client.read_to_end(&mut wire).expect("讀取 RPC 回覆");
    rpc.join().expect("RPC 結束");
    let released = release.join().expect("release 執行緒").expect("release RPC");
    assert_eq!(released["ok"], PyValue::Bool(true), "{released:?}");
    let reply = sw_proto::pyjson::loads(std::str::from_utf8(&wire).unwrap()).expect("RPC JSON");
    let PyValue::Dict(reply) = reply else {
        panic!("RPC 必須回傳物件")
    };
    let golden = sw_proto::pyjson::loads(include_str!("../../../contracts/golden/selftest_refused.json"))
        .unwrap();
    let PyValue::Dict(golden) = golden else {
        panic!("golden 必須為物件")
    };
    let PyValue::Dict(drain) = &golden["drain"] else {
        panic!("缺 drain golden")
    };
    assert_eq!(reply["ok"], drain["ok"]);
    assert_eq!(reply["error_code"], drain["error_code"]);
    let len = format!(
        "( echo __READY__00000000 ) && printf '\\n__SW_ST_%s_OK__\\n' '{}'\n",
        "0".repeat(32)
    ).len();
    let message = drain["message"].as_str().unwrap().replace("0/23", &format!("0/{len}"));
    assert_eq!(reply["message"], PyValue::from(message));
    assert_eq!(dev.os_submits(), submits, "提交前 drain 不得送出 probe");
}

#[test]
fn rpc_self_test_busy_has_zero_probe_tx() {
    // 前景 line command。
    {
        let rig = ServiceRig::ready_shell();
        let dev = rig.device(REAL_A);
        dev.on_tx_reply(b"sleep 99", b"root@t:/# ");
        dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
        let sub = rig.call(
            "command.submit",
            r#"{"selector":"COM0","cmd":"sleep 99","timeout_s":30}"#,
        );
        let cmd_id = sub["cmd_id"].as_str().unwrap().to_string();
        wait_for("前景 command running", || {
            let got = rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
            matches!(got.get("command"), Some(PyValue::Dict(row)) if row.get("status") == Some(&PyValue::from("running")))
        });
        assert!(
            dev.wait_paused(Duration::from_secs(2)),
            "line command 停在提交前"
        );
        let before = tx_snapshot(&rig, dev);
        let reply = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
        assert_busy(&reply);
        assert_no_probe_delta(&rig, dev, &before, "foreground line");
        dev.release_pause();
        wait_for("line command timeout 收尾", || {
            let got = rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
            matches!(got.get("command"), Some(PyValue::Dict(row)) if row.get("status") == Some(&PyValue::from("done")))
        });
    }

    // 背景命令已完成，但 result capture 仍為 active。
    {
        let rig = ServiceRig::ready_shell();
        let dev = rig.device(REAL_A);
        dev.on_tx_reply(b"sleep 30", b"root@t:/# ");
        let sub = rig.call(
            "command.submit",
            r#"{"selector":"COM0","cmd":"sleep 30","mode":"background","timeout_s":30}"#,
        );
        let cmd_id = sub["cmd_id"].as_str().unwrap().to_string();
        wait_for("background command 完成", || {
            let got = rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
            matches!(got.get("command"), Some(PyValue::Dict(row)) if row.get("status") == Some(&PyValue::from("done")))
        });
        wait_for("background capture active", || {
            let tail = rig.call(
                "command.result_tail",
                &format!(r#"{{"cmd_id":"{cmd_id}","from_chunk":0,"limit":200}}"#),
            );
            tail.get("status") == Some(&PyValue::from("active"))
        });
        let before = tx_snapshot(&rig, dev);
        let reply = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
        assert_busy(&reply);
        assert_no_probe_delta(&rig, dev, &before, "active background capture");
        rig.clock.advance(Duration::from_secs(90));
        rig.mgr.on_tick();
    }

    // Agent interactive lease。
    {
        let rig = ServiceRig::ready_shell();
        let dev = rig.device(REAL_A);
        let opened = rig.call(
            "session.interactive_open",
            r#"{"selector":"COM0","owner":"agent:i306"}"#,
        );
        let interactive_id = opened["interactive_id"].as_str().unwrap().to_string();
        let before = tx_snapshot(&rig, dev);
        let reply = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
        assert_busy(&reply);
        assert_eq!(
            reply["classification"],
            PyValue::from("SESSION_INTERACTIVE_BUSY")
        );
        assert_no_probe_delta(&rig, dev, &before, "agent lease");
        rig.call(
            "session.interactive_close",
            &format!(r#"{{"interactive_id":"{interactive_id}"}}"#),
        );
    }

    // Recover 由 RPC 啟動並停在 Ctrl-C 後的 RX 等待。
    {
        let rig = Arc::new(ServiceRig::ready_shell());
        let dev = rig.device(REAL_A);
        let tx_start = dev.tx_len();
        let wal_tx_start = tx_records(&rig);
        let wal_start = rig.wal.current_seq();
        let rpc_rig = Arc::clone(&rig);
        let handle = thread::spawn(move || {
            rpc_rig.call("session.recover", r#"{"selector":"COM0","timeout_s":30}"#)
        });
        wait_for("Recover 救援鍵 TX", || dev.tx_len() > tx_start);
        wait_for("Recover 救援鍵 TX 已寫入 WAL", || {
            rig.wal_row_count_since(
                wal_start,
                "COM0",
                "TX",
                "system:recover",
                "Aw==",
            ) > 0
        });
        wait_for("Recover 救援鍵 WAL", || tx_records(&rig) > wal_tx_start);
        let before = tx_snapshot(&rig, dev);
        let reply = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
        assert_busy(&reply);
        assert_no_probe_delta(&rig, dev, &before, "Recover");
        dev.push_rx(b"root@t:/# ");
        let _recover = handle.join().unwrap();
    }

    // 另一個 probe 已取得前景槽，停在第一次實際提交前。
    {
        let rig = Arc::new(ServiceRig::ready_shell());
        let dev = rig.device(REAL_A);
        let tx_start = dev.tx_len();
        dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
        let rpc_rig = Arc::clone(&rig);
        let handle =
            thread::spawn(move || rpc_rig.call("session.self_test", r#"{"selector":"COM0"}"#));
        assert!(
            dev.wait_paused(Duration::from_secs(2)),
            "第一個 probe 應停在提交前"
        );
        let before = tx_snapshot(&rig, dev);
        let reply = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
        assert_busy(&reply);
        assert_no_probe_delta(&rig, dev, &before, "another probe");
        dev.release_pause();
        assert_eq!(handle.join().unwrap()["probe_ok"], PyValue::Bool(true));
        assert!(dev.tx_len() > tx_start);
    }

    // file.push／file.pull 各自先取得前景槽，再由假 writer 停在提交前。
    for push in [true, false] {
        let rig = Arc::new(ServiceRig::ready_shell());
        let dev = rig.device(REAL_A);
        dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
        let tmp = TempTransferDir::new();
        if push {
            std::fs::write(tmp.path("source.bin"), b"i306").unwrap();
        }
        let params = if push {
            format!(
                r#"{{"selector":"COM0","local_path":{},"remote_path":"/tmp/i306"}}"#,
                json_string(&tmp.path("source.bin"))
            )
        } else {
            format!(
                r#"{{"selector":"COM0","local_path":{},"remote_path":"/tmp/i306"}}"#,
                json_string(&tmp.path("destination.bin"))
            )
        };
        let rpc_rig = Arc::clone(&rig);
        let method = if push { "file.push" } else { "file.pull" };
        let handle = thread::spawn(move || rpc_rig.call(method, &params));
        if !dev.wait_paused(Duration::from_secs(2)) {
            let finished = handle.is_finished();
            let result = finished.then(|| handle.join().unwrap());
            panic!("{method} 未停在 UART 提交前；finished={finished} result={result:?}");
        }
        let before = tx_snapshot(&rig, dev);
        let reply = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
        assert_busy(&reply);
        assert_no_probe_delta(&rig, dev, &before, method);
        dev.release_pause();
        advance_clock_until(&rig, &handle, method);
        let _transfer = handle.join().unwrap();
    }
}

#[test]
fn rpc_probe_and_submit_have_deterministic_order() {
    // Probe 先取得槽：command submit 只能排在整個 probe 後面。
    {
        let rig = Arc::new(ServiceRig::ready_shell());
        let dev = rig.device(REAL_A);
        dev.on_tx_reply(b"echo after", b"root@t:/# ");
        let tx_start = dev.tx_len();
        dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
        let rpc_rig = Arc::clone(&rig);
        let probe =
            thread::spawn(move || rpc_rig.call("session.self_test", r#"{"selector":"COM0"}"#));
        assert!(dev.wait_paused(Duration::from_secs(2)), "probe 停在提交前");
        let command = rig.call(
            "command.submit",
            r#"{"selector":"COM0","cmd":"echo after","timeout_s":10}"#,
        );
        let cmd_id = command["cmd_id"].as_str().unwrap().to_string();
        assert_eq!(
            dev.tx_len(),
            tx_start,
            "probe 尚未提交時 command 不得插入 UART"
        );
        dev.release_pause();
        assert_eq!(probe.join().unwrap()["probe_ok"], PyValue::Bool(true));
        wait_for("probe 後的 command 完成", || {
            let got = rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
            matches!(got.get("command"), Some(PyValue::Dict(row)) if row.get("status") == Some(&PyValue::from("done")))
        });
        let tx = String::from_utf8_lossy(&dev.tx_since(tx_start)).into_owned();
        let command_pos = tx.find("echo after\n").expect("UART command bytes");
        let probe_end = tx.find("\n").expect("probe TX line") + 1;
        assert!(command_pos >= probe_end, "UART TX 不得穿插：{tx:?}");
    }

    // Command 先取得槽：self-test 被動回覆，command TX 不被打斷。
    {
        let rig = Arc::new(ServiceRig::ready_shell());
        let dev = rig.device(REAL_A);
        dev.on_tx_reply(b"echo first", b"root@t:/# ");
        let tx_start = dev.tx_len();
        dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
        let rpc_rig = Arc::clone(&rig);
        let command = thread::spawn(move || {
            rpc_rig.call(
                "command.submit",
                r#"{"selector":"COM0","cmd":"echo first","timeout_s":10}"#,
            )
        });
        assert!(
            dev.wait_paused(Duration::from_secs(2)),
            "command 停在提交前"
        );
        let before = tx_snapshot(&rig, dev);
        let busy = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
        assert_busy(&busy);
        assert_no_probe_delta(&rig, dev, &before, "command first");
        dev.release_pause();
        let command = command.join().unwrap();
        let cmd_id = command["cmd_id"].as_str().unwrap().to_string();
        wait_for("先行 command 完成", || {
            let got = rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
            matches!(got.get("command"), Some(PyValue::Dict(row)) if row.get("status") == Some(&PyValue::from("done")))
        });
        let tx = String::from_utf8_lossy(&dev.tx_since(tx_start)).into_owned();
        assert!(
            tx.contains("echo first\n"),
            "先行 UART command bytes：{tx:?}"
        );
        assert!(!tx.contains("__SW_ST_"), "busy probe 不得 TX：{tx:?}");
    }
}
