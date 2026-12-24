//! self-test 期限補判（裁決 v053「測試的決定性」第 6 點；issue 358 第 2 支暴露的產品弱點）：期限到時，先以目前視窗
//! 內容補判一次再回報逾時。
//!
//! 情況表：
//! - 回應在期限前已進 RX 視窗，判斷執行緒還沒看到就到期 → 判通過（`probe_ok=true`、`execution_marker=true`）。
//! - 真的沒有回應 → 照舊逾時（`probe_ok=false`、`execution_marker=false`）。
//!
//! 「判斷執行緒還沒看到」以受控時鐘決定性地構造：測試先持有 `FakeClock::sleeps` 鎖，self-test 的 marker 等待看過一次
//! 不含回應的視窗後進入時鐘等待時就停在該鎖；測試把回應寫進視窗、把時鐘推過期限，再放開鎖。之後 marker 等待醒來時
//! 期限已過、視窗裡已有回應。持鎖期間沒有其他執行緒需要 FakeClock 的 sleep（reader、actor、TX writer 不 sleep）。

#![cfg(feature = "test-fakes")]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::*;
use sw_core::session_core::SessionRequest;
use sw_proto::pyjson::{PyDict, PyValue};

const PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: 'echo __READY__${nonce}'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, act_no: 1, alias: t+1, device_by_id: /s/by-id/usb-A}\n";
const PROMPT: &str = "root@t:/# ";

/// 受控時鐘 READY 測試台：登入 probe 與 attach 時的 nonce 照常回應；self-test 的 probe 只記下送出的行、不回應，
/// 由測試決定回應何時進視窗。
fn ready_rig() -> (ActorRig, Arc<Mutex<Option<String>>>) {
    let h = ActorRig::new_with_controlled_clock(PROFILE);
    let probe_line = Arc::new(Mutex::new(None));
    let captured = Arc::clone(&probe_line);
    h.dev.on_tx_reply(b"\n", PROMPT.as_bytes());
    h.dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(move |line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            if text.contains("__SW_ST_") {
                *captured.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
                return Vec::new();
            }
            let token: String = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect();
            format!("__READY__{token}\r\n{PROMPT}").into_bytes()
        }),
    );
    let h = h.attach();
    h.wait_state("READY");
    (h, probe_line)
}

/// 依送出的 self-test probe 行組出目標的完整回應（nonce 行、marker 行、prompt）。
fn reply_for(line: &str) -> Vec<u8> {
    let token: String = line
        .split("__READY__")
        .nth(1)
        .unwrap_or("")
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    let marker = line
        .split_once("&& printf '\\n__SW_ST_%s_OK__\\n' '")
        .and_then(|(_, rest)| rest.split('\'').next())
        .expect("self-test probe 行含 marker nonce");
    format!("__READY__{token}\r\n__SW_ST_{marker}_OK__\r\n{PROMPT}").into_bytes()
}

/// 讓 marker 等待在看過一次不含回應的視窗後停在時鐘等待；`with_reply` 決定到期前是否把回應寫進視窗。
fn run_deadline_case(with_reply: bool) -> PyDict {
    let (h, probe_line) = ready_rig();
    let checks_before = h.rx.regex_wait_checks_for_test();
    let frozen = h.clock.sleeps.lock().unwrap_or_else(|e| e.into_inner());
    let self_test = h.request_async(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    h.wait_for("self-test probe 已送出", |_| {
        probe_line
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    });
    h.wait_for("marker 等待已看過不含回應的視窗", |h| {
        h.rx.regex_wait_checks_for_test() > checks_before
    });
    if with_reply {
        let line = probe_line
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("已記下 probe 行");
        h.inject_rx_reader_processed(&reply_for(&line));
        assert!(
            h.rx.snapshot_from(0).text.contains("_OK__"),
            "前置：回應已在 RX 視窗"
        );
    }
    // 期限在判斷執行緒再看視窗之前到。
    h.clock.advance(Duration::from_millis(2_001));
    drop(frozen);
    self_test
        .recv_timeout(Duration::from_secs(10))
        .expect("self-test 回覆")
        .expect("self-test 回 RPC dict")
}

fn evidence(result: &PyDict, key: &str) -> PyValue {
    match result.get("probe_evidence") {
        Some(PyValue::Dict(evidence)) => evidence[key].clone(),
        other => panic!("回應缺 probe_evidence：{other:?}；{result:?}"),
    }
}

#[test]
fn self_test_reply_in_window_when_deadline_hits_is_judged_pass() {
    let result = run_deadline_case(true);
    assert_eq!(
        result.get("probe_ok"),
        Some(&PyValue::Bool(true)),
        "回應在期限前已進視窗，期限到時補判應通過：{result:?}"
    );
    assert_eq!(evidence(&result, "execution_marker"), PyValue::Bool(true));
    assert_eq!(
        evidence(&result, "prompt_after_marker"),
        PyValue::Bool(true)
    );
}

#[test]
fn self_test_without_reply_still_times_out() {
    let result = run_deadline_case(false);
    assert_eq!(
        result.get("probe_ok"),
        Some(&PyValue::Bool(false)),
        "沒有回應照舊逾時：{result:?}"
    );
    assert_eq!(evidence(&result, "execution_marker"), PyValue::Bool(false));
}
