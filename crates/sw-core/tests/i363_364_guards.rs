//! issue 363／364 批 0 守門測試：鎖住「現在成立、且後續批次（恢復靜置觀察期 Q、加上 500 ms 上限、
//! 新增人機仲裁閘門）完成後仍必須成立」的命令完成行為。
//!
//! 共同約定：
//! - 一律使用只由測試推進的 FakeClock（`h.clock.advance` 加 `ControlEvent::Tick`）；只等明確事件
//!   （`wait_tx`、`inject_rx_reader_processed`、`LineQuietEvent`），不以牆鐘 sleep 等待。
//! - 後續批次會改變完成的確切時刻，因此本檔**不斷言完成的確切時刻**；要等完成時一律先把時鐘推進到
//!   回應批發布時刻 tP 加 900 ms 以上再斷言。
//! - 每個測試台建立後都以 `set_line_quiet_override_for_test(None)` 清除 ActorRig 預設的靜置覆寫（Some(0)），
//!   使本檔跟隨產品的靜置觀察期 Q（0.5.2 起為公式值，並有 500 ms 飢餓上限，BC-30）。
//! - human 列同樣使用受控時鐘：本檔在受控時鐘測試台旁接上一個以 `h.clock` 建立的 ConsoleHub（PTY 替身），
//!   human 按鍵一律由 `console.push_input` 經 hub 送進 actor。

#![cfg(feature = "test-fakes")]

mod support;

use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_core::human_console::hub::{spawn_hub_with, HubCmd, HubHandle};
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::{PtyInfo, SessionRequest};
use sw_core::uart_bridge::LineQuietEvent;
use sw_pal::traits::Clock;
use sw_proto::pyjson::{PyDict, PyValue};

const READY_PROMPT: &str = "root@t:/# ";
const NOISE_PERIOD: Duration = Duration::from_millis(45);

/// 受控時鐘測試台，並清除靜置覆寫，使 Q 取自產品碼。
fn guard_rig(profile_yaml: &str) -> ActorRig {
    let h = ActorRig::new_with_controlled_clock(profile_yaml);
    h.rx.set_line_quiet_override_for_test(None);
    h.ready_with_prompt(READY_PROMPT.as_bytes())
}

/// 等 WAL 出現指定 TX（OpRunner 已送出）。
fn wait_tx(h: &ActorRig, payload: &[u8]) {
    h.wait_for("TX 寫出", |h| h.wal_tx_payloads().iter().any(|p| p == payload));
}

fn wal_tx_bytes_since(h: &ActorRig, count: usize) -> Vec<u8> {
    h.wal_tx_payloads().into_iter().skip(count).flatten().collect()
}

/// 只推進受控時鐘並送一次 Tick（不等待牆鐘）。
fn advance_tick(h: &ActorRig, d: Duration) {
    h.clock.advance(d);
    h.send_control(ControlEvent::Tick);
}

/// 雜訊批第 k 筆：`KDBG:tick:k\r\n`。
fn noise(k: usize) -> String {
    format!("KDBG:tick:{k}\r\n")
}

/// 推進一個雜訊週期後發布第 k 筆雜訊。
fn noise_after_period(h: &ActorRig, k: usize) {
    advance_tick(h, NOISE_PERIOD);
    h.inject_rx_reader_processed(noise(k).as_bytes());
}

fn prompt_decision_metas(h: &ActorRig, cmd_id: &str) -> Vec<PyDict> {
    h.wal_all_rows()
        .into_iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("cmd_id").and_then(PyValue::as_str) == Some(cmd_id)
                && row
                    .get("meta")
                    .and_then(|v| v.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("command_prompt_decision")
        })
        .collect()
}

fn stdout_of(result: &PyDict) -> String {
    result["stdout"].as_str().unwrap_or_default().to_string()
}

fn stdout_lines(result: &PyDict) -> Vec<String> {
    stdout_of(result).split('\n').map(str::to_string).collect()
}

fn tail_text(tail: &PyDict) -> String {
    let PyValue::List(chunks) = &tail["chunks"] else {
        panic!("result-tail chunks 應為 list：{tail:?}");
    };
    chunks
        .iter()
        .map(|chunk| chunk.as_str().expect("capture chunk 為文字"))
        .collect()
}

fn quiet_events() -> (
    crossbeam_channel::Sender<LineQuietEvent>,
    crossbeam_channel::Receiver<LineQuietEvent>,
) {
    crossbeam_channel::unbounded()
}

/// ① prompt 前同一批夾帶 log、之後沒有任何 RX：命令以 done 完成，log 留在 stdout。
#[test]
fn i363_guard_log_before_prompt_same_write() {
    let h = guard_rig(SHELL_PROFILE);
    let id = h.submit_ok("printf X");
    wait_tx(&h, b"printf X\n");
    let t_p = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nKDBG:tick:0\r\nroot@t:/# ");
    advance_tick(&h, Duration::from_millis(900));
    assert!(h.clock.mono_ns() >= t_p + 900_000_000);
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("X\nKDBG:tick:0"), "{result:?}");
}

/// ② TX 前視窗尾端的舊 prompt 不得完成新命令；持續雜訊期間命令維持 running，回應到達後才完成。
#[test]
fn i363_guard_old_prompt_never_completes_new_command() {
    let h = guard_rig(SHELL_PROFILE);
    assert!(
        h.rx.snapshot_from(0).text.ends_with(READY_PROMPT),
        "TX 前視窗尾端應為 READY 留下的 prompt"
    );
    let tx_count = h.wal_tx_payloads().len();
    // 雜訊從 TX 前就開始：第 0 筆在送出前發布，之後每 45 ms 一筆。
    let mut k = 0;
    noise_after_period(&h, k);
    k += 1;
    let id = h.submit_ok("printf X");
    wait_tx(&h, b"printf X\n");
    let t0 = h.clock.mono_ns();
    let mut last_noise = t0;
    while last_noise + 45_000_000 < t0 + 300_000_000 {
        noise_after_period(&h, k);
        k += 1;
        last_noise += 45_000_000;
    }
    advance_tick(&h, Duration::from_nanos(t0 + 300_000_000 - 1 - h.clock.mono_ns()));
    assert_eq!(h.clock.mono_ns(), t0 + 300_000_000 - 1);
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "回應未到達前，舊 prompt 不得完成新命令"
    );
    let metas = prompt_decision_metas(&h, &id);
    assert!(metas.is_empty(), "回應前不得寫 command_prompt_decision META：{metas:?}");

    advance_tick(&h, Duration::from_nanos(1));
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/# ");
    // R 發布後雜訊照舊。
    while last_noise + 45_000_000 <= t0 + 1_200_000_000 {
        let next = last_noise + 45_000_000;
        advance_tick(&h, Duration::from_nanos(next - h.clock.mono_ns()));
        h.inject_rx_reader_processed(noise(k).as_bytes());
        k += 1;
        last_noise = next;
    }
    advance_tick(&h, Duration::from_nanos(t0 + 1_200_000_000 - h.clock.mono_ns()));
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(stdout_lines(&result)[0], "X", "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n", "此命令的 TX 只有命令本身");
}

/// ③ 明示 completion_regex 的命令不經靜置觀察：持續雜訊下回應一到即完成，且沒有任何 LineQuietEvent。
#[test]
fn i363_guard_completion_regex_ignores_quiet() {
    let h = guard_rig(SHELL_PROFILE);
    let (event_tx, events) = quiet_events();
    h.rx.set_line_quiet_hook_for_test(Some(Arc::new(move |event| {
        let _ = event_tx.send(event);
    })));
    let id = h.submit_with("printf __M__", |request| {
        request.completion_regex = Some("__M__".into());
    });
    wait_tx(&h, b"printf __M__\n");
    for k in 0..3 {
        noise_after_period(&h, k);
    }
    h.inject_rx_reader_processed(b"printf __M__\r\n__M__\r\nroot@t:/# ");
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    let seen: Vec<LineQuietEvent> = events.try_iter().collect();
    assert!(seen.is_empty(), "completion_regex 命令不得進入靜置觀察：{seen:?}");
}

/// ④ background 命令不經靜置觀察：持續雜訊時 capture 照常累積，且沒有任何 LineQuietEvent。
#[test]
fn i363_guard_background_ignores_quiet() {
    let h = guard_rig(SHELL_PROFILE);
    let (event_tx, events) = quiet_events();
    h.rx.set_line_quiet_hook_for_test(Some(Arc::new(move |event| {
        let _ = event_tx.send(event);
    })));
    let mut req = agent_submit("printf X");
    req.mode = "background".into();
    let resp = h.request(SessionRequest::Submit(req));
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    let id = resp
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("background 啟動回應應帶 capture id（cmd_id）")
        .to_string();
    wait_tx(&h, b"printf X\n");
    let t0 = h.clock.mono_ns();
    let mut k = 0;
    while h.clock.mono_ns() + 45_000_000 <= t0 + 200_000_000 {
        noise_after_period(&h, k);
        k += 1;
    }
    advance_tick(&h, Duration::from_nanos(t0 + 200_000_000 - h.clock.mono_ns()));
    // inject_rx_reader_processed 只等資料進接收視窗，不等 actor 把資料派送進 capture；
    // control／request 車道優先於 data 車道，故先等最後一筆雜訊確實進入 capture 再斷言。
    let last_noise = noise(k - 1).trim_end().to_string();
    h.wait_for("最後一筆雜訊進入 background capture", |h| {
        let tail = h.request(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 0,
            limit: 200,
        });
        tail.get("ok") == Some(&PyValue::Bool(true)) && tail_text(&tail).contains(&last_noise)
    });
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 200,
    });
    assert_eq!(tail.get("ok"), Some(&PyValue::Bool(true)), "{tail:?}");
    assert_eq!(tail["cmd_id"], PyValue::from(id.clone()), "{tail:?}");
    let text = tail_text(&tail);
    assert!(
        text.split('\n').any(|line| line.starts_with("KDBG:tick:")),
        "background capture 應含雜訊行：{text:?}"
    );
    let seen: Vec<LineQuietEvent> = events.try_iter().collect();
    assert!(seen.is_empty(), "background 命令不得進入靜置觀察：{seen:?}");
}

/// ⑤ 以 `=>` 結尾（含後面黏 log）的行不得當成 prompt；真 prompt 到達後才完成。
#[test]
fn i363_guard_arrow_tail_with_glued_log_not_prompt() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
    let h = guard_rig(&profile);
    let id = h.submit_ok("get X");
    wait_tx(&h, b"get X\n");
    let t_p = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"get X\r\nX.Timeout => 0\r\nX.DNSServer => KDBG:tick:0\r\n");
    let mut k = 1;
    let mut last_noise = t_p;
    while last_noise + 45_000_000 < t_p + 300_000_000 {
        noise_after_period(&h, k);
        k += 1;
        last_noise += 45_000_000;
    }
    advance_tick(&h, Duration::from_nanos(t_p + 300_000_000 - 1 - h.clock.mono_ns()));
    assert_eq!(h.clock.mono_ns(), t_p + 300_000_000 - 1);
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "`=>` 結尾的行不得完成命令"
    );
    let metas = prompt_decision_metas(&h, &id);
    assert!(metas.is_empty(), "真 prompt 前不得寫 command_prompt_decision META：{metas:?}");

    advance_tick(&h, Duration::from_nanos(1));
    h.inject_rx_reader_processed(b"after\r\nroot@t:/# ");
    while last_noise + 45_000_000 <= t_p + 1_200_000_000 {
        let next = last_noise + 45_000_000;
        advance_tick(&h, Duration::from_nanos(next - h.clock.mono_ns()));
        h.inject_rx_reader_processed(noise(k).as_bytes());
        k += 1;
        last_noise = next;
    }
    advance_tick(&h, Duration::from_nanos(t_p + 1_200_000_000 - h.clock.mono_ns()));
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    let lines = stdout_lines(&result);
    assert!(lines.iter().any(|l| l == "X.Timeout => 0"), "{result:?}");
    assert!(lines.iter().any(|l| l == "after"), "{result:?}");
}

/// 以 `h.clock` 建立、接在受控時鐘測試台旁的 ConsoleHub（PTY 替身）；drop 時讓 hub thread 結束。
struct GuardHub {
    hub: HubHandle,
    control: sw_core::mailbox::ControlReceiver,
}

impl GuardHub {
    fn spawn(h: &ActorRig, fake: &sw_pal::fakes::console::FakeConsoleFactory) -> GuardHub {
        let (control_tx, control) = sw_core::mailbox::control_channel_unbounded();
        let input_epoch = Arc::new(AtomicU64::new(h.fence.with(|f| f.input_epoch)));
        let hub = spawn_hub_with(
            "COM0".into(),
            Arc::new(fake.clone()),
            control_tx,
            h.data_sender(),
            h.clock.clone(),
            input_epoch,
        )
        .expect("ConsoleMux 建立");
        GuardHub { hub, control }
    }

    /// 把 hub 送往 control lane 的事件轉交 actor（測試台的 control sender 不對外，故由測試在固定點轉送）。
    fn forward_control(&self, h: &ActorRig) {
        for ev in self.control.try_iter() {
            h.send_control(ev);
        }
    }
}

impl Drop for GuardHub {
    fn drop(&mut self) {
        teardown_hub(&self.hub);
    }
}

/// ⑥ human 已閒置（其命令已回 prompt）時，agent 命令不需等待任何仲裁即送出並完成。
///
/// raw owner console 以 `SessionRequest::ConsoleAttach` 登記，其 PTY 由本測試以 `HubCmd::AdoptPty` 交給
/// 以 `h.clock` 建立的 hub（受控時鐘測試台的 executor 沒有 hub，會忽略 `ConsoleAdopt`）；human 按鍵由
/// `console.push_input` 經 hub 送進 actor。時鐘只由本測試以 `clock.advance` 加 `Tick` 推進。
#[test]
fn i364_guard_no_wait_when_human_idle() {
    const CID: &str = "i364-guard-human-idle";
    let h = guard_rig(SHELL_PROFILE);
    let fake = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty);
    let hub = GuardHub::spawn(&h, &fake);
    let io = sw_pal::fakes::console::FakeIo::unbounded();
    let console = io.reference();
    console.set_client_id(CID);
    let pair = fake.pty_pair_from(io);
    let attach = h.request(SessionRequest::ConsoleAttach {
        label: None,
        pty: Some(PtyInfo {
            token: 1,
            slave_path: pair.slave_path.clone(),
            client_id: CID.into(),
        }),
    });
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "console attach：{attach:?}");
    assert_eq!(
        attach.get("interactive_owner"),
        Some(&PyValue::Bool(true)),
        "第一個 console 應為 raw owner：{attach:?}"
    );
    hub.hub
        .cmd
        .send(HubCmd::AdoptPty {
            client_id: CID.into(),
            // 本測試台沒有哨兵 console，此為 core 配發的第一個 lifetime。
            client_lifetime: 1,
            label: "console".into(),
            pair,
            close_generation: hub.hub.close_generation(),
        })
        .expect("hub 命令佇列可送");
    hub.hub.waker.wake();
    hub.forward_control(&h);

    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"echo H\r");
    h.wait_for("raw owner 的 human TX 已寫出", |h| {
        wal_tx_bytes_since(h, tx_count)
            .windows(b"echo H\r".len())
            .any(|w| w == b"echo H\r")
    });
    h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# ");
    advance_tick(&h, Duration::from_secs(1));
    hub.forward_control(&h);

    let agent_tx_count = h.wal_tx_payloads().len();
    let before_submit = h.clock.mono_ns();
    let id = h.submit_ok("printf X");
    // 不推進時鐘：agent TX 必須直接送出。
    wait_tx(&h, b"printf X\n");
    assert_eq!(h.clock.mono_ns(), before_submit, "agent 送出前時鐘不得被推進");
    let arbitration: Vec<PyDict> = h
        .wal_meta_events()
        .into_iter()
        .filter(|meta| meta.get("event").and_then(PyValue::as_str) == Some("command_human_arbitration"))
        .collect();
    assert!(arbitration.is_empty(), "human 閒置時不得有仲裁 META：{arbitration:?}");
    let t_p = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/# ");
    advance_tick(&h, Duration::from_millis(900));
    assert!(h.clock.mono_ns() >= t_p + 900_000_000);
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("X"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, agent_tx_count), b"printf X\n");
}
