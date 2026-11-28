//! issue 309：background capture 只在命令終態後依 quiet window 收尾。
#![cfg(feature = "test-fakes")]
mod support;

use std::time::Duration;

use support::{wait_until, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_pal::fakes::FakeDevice;
use sw_proto::pyjson::{PyDict, PyValue};

const QUIET_WINDOW_PLUS: Duration = Duration::from_millis(1_100);

fn i309_rig() -> ServiceRig {
    ServiceRig::build(RigSpec {
        yaml: format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 20.0\n    quiet_window_s: 1.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".into()],
    })
}

fn i309_last_rx_at(rig: &ServiceRig) -> String {
    rig.session("COM0")
        .and_then(|session| {
            session
                .get("last_rx_at")
                .and_then(PyValue::as_str)
                .map(str::to_string)
        })
        .expect("READY session 已有 last_rx_at")
}

fn i309_wait_rx_at_change(rig: &ServiceRig, before: &str) {
    wait_until("actor 已處理新 RX", || i309_last_rx_at(rig) != before);
}

fn i309_submit(
    rig: &ServiceRig,
    dev: &FakeDevice,
    command: &str,
    reply: &[u8],
) -> (String, String) {
    let before_rx = i309_last_rx_at(rig);
    rig.clock.advance(Duration::from_millis(100));
    dev.on_tx_reply(format!("{command}\n").as_bytes(), reply);
    let submitted = rig.call(
        "command.submit",
        &format!(r#"{{"selector":"COM0","cmd":"{command}","mode":"bg","timeout_s":20.0}}"#),
    );
    assert_eq!(
        submitted.get("ok"),
        Some(&PyValue::Bool(true)),
        "{submitted:?}"
    );
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("background submit 回傳 cmd_id")
        .to_string();
    (cmd_id, before_rx)
}

fn i309_wait_command_status(rig: &ServiceRig, cmd_id: &str, wanted: &str) {
    wait_until(&format!("command {cmd_id} status={wanted}"), || {
        rig.registry
            .get(cmd_id)
            .and_then(|record| {
                record
                    .get("status")
                    .and_then(PyValue::as_str)
                    .map(str::to_string)
            })
            .as_deref()
            == Some(wanted)
    });
}

fn i309_start_running(rig: &ServiceRig, dev: &FakeDevice, command: &str) -> String {
    let (cmd_id, before_rx) = i309_submit(rig, dev, command, b"EARLY\r\n");
    i309_wait_command_status(rig, &cmd_id, "running");
    i309_wait_rx_at_change(rig, &before_rx);
    cmd_id
}

fn i309_finish_with_late_output(rig: &ServiceRig, dev: &FakeDevice, cmd_id: &str) {
    let before_rx = i309_last_rx_at(rig);
    rig.clock.advance(Duration::from_millis(100));
    dev.push_rx(b"LATE\r\nroot@t:/# ");
    i309_wait_rx_at_change(rig, &before_rx);
    i309_wait_command_status(rig, cmd_id, "done");
}

fn i309_tail(rig: &ServiceRig, cmd_id: &str) -> PyDict {
    rig.call(
        "command.result_tail",
        &format!(r#"{{"cmd_id":"{cmd_id}","from_chunk":0,"limit":200}}"#),
    )
}

fn i309_status(tail: &PyDict) -> &str {
    tail.get("status")
        .and_then(PyValue::as_str)
        .expect("result-tail 回傳 status")
}

fn i309_chunks(tail: &PyDict) -> String {
    let Some(PyValue::List(chunks)) = tail.get("chunks") else {
        panic!("result-tail 回傳 chunks list：{tail:?}");
    };
    chunks.iter().fold(String::new(), |mut text, chunk| {
        text.push_str(chunk.as_str().expect("capture chunk 為文字"));
        text
    })
}

fn i309_wait_reader_settled(rig: &ServiceRig) {
    assert!(
        rig.mgr
            .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)),
        "reader watermark 須先完成 actor dispatch，才可推進 FakeClock"
    );
}

fn i309_wait_actor_finalized(rig: &ServiceRig, cmd_id: &str) {
    wait_until(&format!("actor 自主完成 capture {cmd_id}"), || {
        rig.mgr.background_capture_active_for_test(cmd_id) == Some(false)
    });
}

#[test]
fn silent_running_query_does_not_close_and_late_rx_is_kept() {
    let rig = i309_rig();
    let dev = rig.device(REAL_A).clone();
    let cmd_id = i309_start_running(&rig, &dev, "i309-silent");

    i309_wait_reader_settled(&rig);
    rig.clock.advance(QUIET_WINDOW_PLUS);
    let after_silence = i309_tail(&rig, &cmd_id);
    assert_eq!(
        i309_status(&after_silence),
        "active",
        "命令仍 running 時，result-tail 不得因靜默收尾：{after_silence:?}"
    );
    assert!(i309_chunks(&after_silence).contains("EARLY"));

    i309_finish_with_late_output(&rig, &dev, &cmd_id);
    i309_wait_reader_settled(&rig);
    let after_terminal = i309_tail(&rig, &cmd_id);
    assert_eq!(
        i309_status(&after_terminal),
        "active",
        "命令終態後仍須保留 quiet window：{after_terminal:?}"
    );
    assert!(i309_chunks(&after_terminal).contains("LATE"));

    rig.clock.advance(QUIET_WINDOW_PLUS);
    i309_wait_actor_finalized(&rig, &cmd_id);
    assert_eq!(
        rig.mgr.background_capture_active_for_test(&cmd_id),
        Some(false),
        "終態後 quiet window 到期應由 actor 自行收尾"
    );
    let final_tail = i309_tail(&rig, &cmd_id);
    assert_eq!(i309_status(&final_tail), "done");
    assert!(i309_chunks(&final_tail).contains("EARLY"));
    assert!(i309_chunks(&final_tail).contains("LATE"));
}

#[test]
fn fast_background_completion_preserves_issue159_output() {
    let rig = i309_rig();
    let dev = rig.device(REAL_A).clone();
    let command = "i309-fast";
    let before_rx = i309_last_rx_at(&rig);
    let mut reply = format!("{command}\r\n");
    let lines = (1..=50)
        .map(|index| format!("I309-LINE-{index:02}\r\n"))
        .collect::<String>();
    reply.push_str(&lines);
    reply.push_str("root@t:/# ");
    rig.clock.advance(Duration::from_millis(100));
    dev.on_tx_reply(format!("{command}\n").as_bytes(), reply.as_bytes());
    let submitted = rig.call(
        "command.submit",
        &format!(r#"{{"selector":"COM0","cmd":"{command}","mode":"bg","timeout_s":20.0}}"#),
    );
    assert_eq!(
        submitted.get("ok"),
        Some(&PyValue::Bool(true)),
        "{submitted:?}"
    );
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("background submit 回傳 cmd_id")
        .to_string();
    i309_wait_command_status(&rig, &cmd_id, "done");
    i309_wait_rx_at_change(&rig, &before_rx);

    i309_wait_reader_settled(&rig);
    rig.clock.advance(QUIET_WINDOW_PLUS);
    i309_wait_actor_finalized(&rig, &cmd_id);
    let tail = i309_tail(&rig, &cmd_id);
    assert_eq!(i309_status(&tail), "done", "{tail:?}");
    let actual = i309_chunks(&tail);
    for index in 1..=50 {
        let line = format!("I309-LINE-{index:02}");
        assert!(
            actual.contains(&line),
            "快速完成命令缺少 {line}：{actual:?}"
        );
        assert_eq!(
            actual.matches(&line).count(),
            1,
            "快速完成命令重複收錄 {line}：{actual:?}"
        );
    }
    assert_eq!(tail.get("lost"), Some(&PyValue::Bool(false)));
}

fn i309_final_bytes_with_polling(poll: bool) -> String {
    let rig = i309_rig();
    let dev = rig.device(REAL_A).clone();
    let cmd_id = i309_start_running(&rig, &dev, "i309-poll");
    i309_wait_reader_settled(&rig);

    if poll {
        let initial = i309_tail(&rig, &cmd_id);
        assert_eq!(i309_status(&initial), "active");
        rig.clock.advance(QUIET_WINDOW_PLUS);
        let first_poll_after_quiet = i309_tail(&rig, &cmd_id);
        assert_eq!(
            i309_status(&first_poll_after_quiet),
            "active",
            "多次輪詢不可結束仍 running 的 capture：{first_poll_after_quiet:?}"
        );
        rig.clock.advance(QUIET_WINDOW_PLUS);
        let second_poll_after_quiet = i309_tail(&rig, &cmd_id);
        assert_eq!(i309_status(&second_poll_after_quiet), "active");
    } else {
        rig.clock.advance(QUIET_WINDOW_PLUS + QUIET_WINDOW_PLUS);
        let first = rig.call("session.get_state", r#"{"selector":"COM0"}"#);
        assert_eq!(first.get("ok"), Some(&PyValue::Bool(true)));
        assert_eq!(
            rig.mgr.background_capture_active_for_test(&cmd_id),
            Some(true),
            "未終態的命令不可因 quiet window 自行收尾"
        );
    }

    i309_finish_with_late_output(&rig, &dev, &cmd_id);
    i309_wait_reader_settled(&rig);
    rig.clock.advance(QUIET_WINDOW_PLUS);
    i309_wait_actor_finalized(&rig, &cmd_id);
    assert_eq!(
        rig.mgr.background_capture_active_for_test(&cmd_id),
        Some(false),
        "終態後到期時必須收尾"
    );
    let final_tail = i309_tail(&rig, &cmd_id);
    assert_eq!(i309_status(&final_tail), "done");
    i309_chunks(&final_tail)
}

#[test]
fn polling_and_no_polling_produce_identical_capture_bytes() {
    let polled = i309_final_bytes_with_polling(true);
    let unpolled = i309_final_bytes_with_polling(false);
    assert_eq!(
        polled.as_bytes(),
        unpolled.as_bytes(),
        "輪詢次數不得改變 capture 最終位元組"
    );
    assert!(polled.contains("EARLY"));
    assert!(polled.contains("LATE"));
}

#[test]
fn unpolled_capture_finalizes_after_terminal_quiet_window() {
    let rig = i309_rig();
    let dev = rig.device(REAL_A).clone();
    let cmd_id = i309_start_running(&rig, &dev, "i309-no-poll");

    i309_wait_reader_settled(&rig);
    rig.clock.advance(QUIET_WINDOW_PLUS);
    let state = rig.call("session.get_state", r#"{"selector":"COM0"}"#);
    assert_eq!(state.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(
        rig.mgr.background_capture_active_for_test(&cmd_id),
        Some(true),
        "命令 running 時，即使沒有讀取也不可因靜默結束"
    );

    i309_finish_with_late_output(&rig, &dev, &cmd_id);
    i309_wait_reader_settled(&rig);
    rig.clock.advance(QUIET_WINDOW_PLUS);
    i309_wait_actor_finalized(&rig, &cmd_id);
    assert_eq!(
        rig.mgr.background_capture_active_for_test(&cmd_id),
        Some(false),
        "命令終態且 quiet window 到期後，不輪詢也必須結束"
    );
    let tail = i309_tail(&rig, &cmd_id);
    assert_eq!(i309_status(&tail), "done");
    assert!(i309_chunks(&tail).contains("EARLY"));
    assert!(i309_chunks(&tail).contains("LATE"));
}
