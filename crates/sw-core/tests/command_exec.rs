//! Slice 2.1 Task 14：命令執行（line／background／completion_regex）、逾時救援、reboot、recover 與 passthrough
//! 命令路徑的紅燈測試（plan 06 Task 14 Step 1；parity-amendments-2026-10-26 #34、#45、#55、#94）。
//!
//! 斷言值以 Python 基線（`sw_core/session_manager.py` 的 `_execute_command_inner`、`_recover_after_failure`、
//! `_handle_reboot_command`、`recover_session`、`_force_recover`、`get_background_result`）為準。
//! - 需要真 actor thread 的列以 `ActorRig` 驅動（OpRunner 於 FakeClock 上等待；測試以 `advance_until` 推進）；
//! - capture 淘汰等 sans-IO 列以 `CoreHarness` 驅動。

#![cfg(feature = "test-fakes")]

mod support;

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::bounded;
use support::*;
use sw_core::capture::{BG_CAPTURE_MAX_BYTES, BackgroundCapture};
use sw_core::mailbox::{ControlEvent, DataEvent, OpenFailure};
use sw_core::op_runner::{OpOutcome, extract_command_stdout};
use sw_core::session_core::{Effect, SessionRequest};
use sw_core::state_store::LoadedState;
use sw_core::tx_writer::OpId;
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::traits::{Clock, PalError};
use sw_proto::pycompat::{PyErr, clean_text, py_strip, splitlines};
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::pyre::{PyFlags, compile};

const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n";

fn shell_profile_with_two_recovery_keys() -> String {
    SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    timeout_recovery_keys: [CTRL_C, CTRL_D]\n",
    )
}

fn pget(d: &PyDict, k: &str) -> PyValue {
    d.get(k).cloned().unwrap_or(PyValue::Null)
}

fn keys(d: &PyDict) -> Vec<String> {
    d.0.keys().cloned().collect()
}

fn is_done(h: &ActorRig, id: &str) -> bool {
    h.command_get(id)
        .get("done_at")
        .is_some_and(|v| !v.is_null())
}

/// 等待 reader 在途閘門喚醒 actor 並完成已到期 capture 的收尾。
fn settle_pending_capture_finalize(h: &ActorRig) {
    assert!(
        h.rx
            .wait_for_reader_finalize_for_test(Duration::from_secs(5)),
        "reader 結束在途 read 後應喚醒 actor 收尾"
    );
    let _ = h.get_state();
}

fn i309_tail_text(tail: &PyDict) -> String {
    let PyValue::List(chunks) = &tail["chunks"] else {
        panic!("result-tail chunks 應為 list：{tail:?}");
    };
    chunks
        .iter()
        .map(|chunk| chunk.as_str().expect("capture chunk 為文字"))
        .collect()
}

fn i309_rx_wal_seq(h: &ActorRig, payload: &[u8]) -> i64 {
    h.wal_all_rows()
        .into_iter()
        .find(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX") && b64(row) == payload)
        .and_then(|row| row.get("seq").and_then(PyValue::as_i64))
        .expect("WAL 已記錄指定 RX seq")
}

fn i309_tail_after_reader_dispatch(
    h: &ActorRig,
    cmd_id: &str,
    data_before: u64,
) -> PyDict {
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= data_before || h.data_backlog() > 0 {
        assert!(Instant::now() < deadline, "actor 尚未 dispatch 受控 RX");
        std::thread::yield_now();
    }
    // 以一個明確 Tick 驅動無輪詢收尾，再用 GetState 作為 actor FIFO 屏障。
    h.send_control(ControlEvent::Tick);
    let _ = h.get_state();
    assert!(
        h.rx
            .wait_for_reader_finalize_for_test(Duration::from_secs(5)),
        "reader 在途階段結束後應完成非阻塞收尾"
    );
    h.request(SessionRequest::ResultTail {
        cmd_id: cmd_id.to_string(),
        from_chunk: 0,
        limit: 10,
    })
}

/// 以小步推進 FakeClock（每步投遞 Tick 並讓出實時），直到條件成立（真實時間 10 s 上限）。
fn advance_until(
    h: &ActorRig,
    step: Duration,
    what: &str,
    mut cond: impl FnMut(&ActorRig) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if cond(h) {
            return;
        }
        assert!(Instant::now() < deadline, "推進逾時：{what}");
        h.clock.advance(step);
        h.send_control(ControlEvent::Tick);
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// 送出非同步 RPC，推進時鐘直到回覆。
fn request_advancing(h: &ActorRig, req: SessionRequest, step: Duration) -> Result<PyDict, PyErr> {
    let rx = h.request_async(req);
    let got: RefCell<Option<Result<PyDict, PyErr>>> = RefCell::new(None);
    advance_until(h, step, "RPC 回覆", |_| {
        if got.borrow().is_some() {
            return true;
        }
        if let Ok(result) = rx.try_recv() {
            *got.borrow_mut() = Some(result);
            return true;
        }
        false
    });
    got.into_inner().expect("已收到回覆")
}

fn tx_rows(h: &ActorRig) -> Vec<PyDict> {
    h.wal_all_rows()
        .into_iter()
        .filter(|r| r.get("dir").and_then(PyValue::as_str) == Some("TX"))
        .collect()
}

fn b64(row: &PyDict) -> Vec<u8> {
    use std::collections::HashMap;
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let map: HashMap<u8, u32> = alphabet
        .iter()
        .enumerate()
        .map(|(i, c)| (*c, i as u32))
        .collect();
    let s = row
        .get("payload_b64")
        .and_then(PyValue::as_str)
        .unwrap_or("");
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for c in s.bytes() {
        let Some(v) = map.get(&c) else { continue };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    out
}

fn wal_tx_has(h: &ActorRig, payload: &[u8]) -> bool {
    h.wal_tx_payloads().iter().any(|p| p == payload)
}

fn wal_tx_bytes_since(h: &ActorRig, count: usize) -> Vec<u8> {
    h.wal_tx_payloads()
        .into_iter()
        .skip(count)
        .flatten()
        .collect()
}

fn wal_rx_payloads_since(h: &ActorRig, count: usize) -> Vec<Vec<u8>> {
    h.wal_all_rows()
        .into_iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .skip(count)
        .map(|row| b64(&row))
        .collect()
}

fn expected_timeout_tx(h: &ActorRig, command_tx: &[u8]) -> Vec<u8> {
    let mut expected = command_tx.to_vec();
    for key in h.timeout_recovery_keys() {
        expected.extend_from_slice(key.payload());
    }
    expected
}

/// 等 WAL 出現指定 TX（OpRunner 已送出）。
fn wait_tx(h: &ActorRig, payload: &[u8]) {
    h.wait_for("TX 寫出", |h| wal_tx_has(h, payload));
}

/// 等 reader 收齊累計 `expected_total` 個位元組，並且把它們的文字追加到 RX 視窗（視窗結尾到達
/// `expected_end`）。
///
/// reader 讀到位元組後先累計 `total_bytes`（`record_rx_activity`），接著寫 WAL，最後才把文字追加到視窗；
/// 只等 `wait_for_reader_bytes_for_test` 會在「已計數、尚未追加」的窗口提前返回。兩個條件都是產品狀態，
/// 不是實時延遲。
fn wait_reader_published(
    rx: &sw_core::uart_bridge::RxShared,
    expected_total: u64,
    expected_end: u64,
    what: &str,
) {
    assert!(
        rx.wait_for_reader_snapshot_for_test(expected_total, expected_end, Duration::from_secs(5)),
        "{what}：reader 未完成位元組計數與視窗追加：total={expected_total}（目前 {}）、end={expected_end}（目前 {}）",
        rx.total_bytes(),
        rx.snapshot_len(),
    );
}

/// 讓 peer 對每筆 TX 的自動回覆（`on_tx_reply`／`on_tx_match`），在 writer 回報該筆 TX 之前就已由 reader
/// 追加到 RX 視窗。OpRunner 送出命令後才取 silence chunk 的 RX 基準；沒有這個屏障時，自動回覆落在
/// 基準之前或之後取決於排程，silence 逾時需要一個還是兩個 chunk 也跟著不定，測試只推進一次 FakeClock
/// 就會偶發等不到逾時決策。這裡等待的是 reader 收齊並發布（見 `wait_reader_published`；產品狀態），不是實時延遲。
/// 會佔用 `FakeDevice` 唯一的 `on_os_submit_after_write` 掛鉤，已自行使用該掛鉤的測試不可再呼叫。
fn settle_auto_replies_before_tx_report(h: &ActorRig) {
    h.wait_for("reader 已消化 READY 前後的全部 RX", |rig| {
        rig.dev.rx_bytes_pending() == 0 && rig.rx.total_bytes() == rig.dev.rx_bytes_read() as u64
    });
    // 呼叫端都在 `ready()` 之後、送出任何 TX 之前呼叫：READY 的回覆已在視窗裡（READY 由視窗內容判定），
    // 此時「已計數」與「已追加」一致，可作為基準。這些 fixture 的 RX 全是 ASCII、沒有 secret 遮罩，
    // 之後視窗多出的字元數等於多收的位元組數。
    let base_total = h.rx.total_bytes();
    let base_end = h.rx.snapshot_len();
    let dev = h.dev.clone();
    let rx = Arc::clone(&h.rx);
    h.dev.on_os_submit_after_write(Box::new(move || {
        // 「已讀」與「待讀」是兩個計數；reader 在兩次讀取之間搬動位元組會讓總和少算或多算。
        // FakeDevice 在同一把鎖下搬動並累計已讀數，所以前後兩次已讀數相同時，中間取得的待讀數與它一致。
        let pushed = loop {
            let read_before = dev.rx_bytes_read();
            let pending = dev.rx_bytes_pending();
            if dev.rx_bytes_read() == read_before {
                break (read_before + pending) as u64;
            }
        };
        wait_reader_published(
            &rx,
            pushed,
            base_end + pushed.saturating_sub(base_total),
            "peer 的自動回覆應在 TX 回報前由 reader 追加到視窗",
        );
    }));
}

fn run_i294_shipped_prefix_case(
    prompt_regex: &str,
    prompt: &str,
    co_packed: bool,
) -> (PyDict, Option<String>, Option<String>, String) {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", prompt_regex);
    let h = ActorRig::new_with_hub(&profile).ready_with_prompt(prompt.as_bytes());
    let evidence_before = h.rx.prompt_evidence_literal_for_test();
    let console = h.attach_pty_console("i294-prefix-human");
    let tx_count = h.wal_tx_payloads().len();
    let human_generation = h.rx.human_tx_state().generation;
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");
    h.wait_for("human TX observation 已提交", |h| {
        h.rx.human_tx_state().generation > human_generation
    });

    let (wait_entered_tx, wait_entered_rx) = bounded(1);
    let (resume_wait_tx, resume_wait_rx) = bounded(1);
    h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        wait_entered_tx
            .send(())
            .expect("prefix 命令完成等待已建立");
        resume_wait_rx
            .recv()
            .expect("釋放 prefix 命令完成等待");
    })));
    let id = h.submit_ok("echo PREFIX");
    wait_tx(&h, b"echo PREFIX\n");
    h.wait_running(&id);
    wait_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command evaluator 已建立 TX 後的 RX snapshot wait");
    resume_wait_tx
        .send(())
        .expect("釋放 prefix 命令完成等待");
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "舊 prompt／echo 尚未到達時命令應維持 running"
    );
    bc22_assert_zero_decision_meta(&h, &id, "run_i294_shipped_prefix_case initial running");
    if co_packed {
        let (classified_rx, resume_classification_tx) =
            bc22_daily_wait_for_snapshot_classification(&h, prompt);
        let packet = format!(
            "{prompt}\r\n{prompt}echo PREFIX\r\nPREFIX\r\n{prompt}"
        );
        h.inject_rx_reader_processed(packet.as_bytes());
        let (matched, snapshot) = classified_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("合包的完整 prompt 已由完成 predicate 分類");
        assert!(matched, "完整合包 echo/prompt 應完成：{snapshot:?}");
        bc22_assert_zero_decision_meta(&h, &id, "run_i294_shipped_prefix_case co_packed pre-commit");
        resume_classification_tx
            .send(())
            .expect("釋放合包完成判定");
    } else {
        let (old_prompt_rx, resume_old_prompt_tx) =
            bc22_daily_wait_for_snapshot_classification(&h, prompt);
        h.inject_rx_reader_processed(prompt.as_bytes());
        let (matched, snapshot) = old_prompt_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("命令 echo 前的 human prompt 已分類");
        assert!(!matched, "命令 echo 前的 prompt 不得完成：{snapshot:?}");
        resume_old_prompt_tx
            .send(())
            .expect("釋放命令 echo 前的 prompt 分類");
        assert_eq!(
            h.command_get(&id)["status"],
            PyValue::from("running"),
            "分包的 human 舊 prompt 不得完成命令"
        );
        bc22_assert_zero_decision_meta(&h, &id, "run_i294_shipped_prefix_case split old prompt");

        let response = format!("echo PREFIX\r\nPREFIX\r\n{prompt} extra\r\nmore");
        let (intermediate_rx, resume_intermediate_tx) =
            bc22_daily_wait_for_snapshot_classification(&h, "more");
        h.inject_rx_reader_processed(response.as_bytes());
        let (matched, snapshot) = intermediate_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("尚未結尾的 prompt 樣式輸出已分類");
        assert!(!matched, "prompt 後仍有資料時不得完成：{snapshot:?}");
        resume_intermediate_tx
            .send(())
            .expect("釋放未完成尾行分類");
        assert_eq!(
            h.command_get(&id)["status"],
            PyValue::from("running"),
            "prefix 後仍有資料時，命令必須維持 running"
        );
        bc22_assert_zero_decision_meta(&h, &id, "run_i294_shipped_prefix_case split mid running");
        let (final_prompt_rx, resume_final_prompt_tx) =
            bc22_daily_wait_for_snapshot_suffix(&h, prompt);
        h.inject_rx_reader_processed(format!("\r\n{prompt}").as_bytes());
        let (matched, snapshot) = final_prompt_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("最後的完整 prompt 已分類");
        assert!(matched, "最後的完整 prompt 應完成：{snapshot:?}");
        resume_final_prompt_tx
            .send(())
            .expect("釋放最後 prompt 的完成判定");
    }

    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"));
    let expected_stdout = if co_packed {
        "PREFIX".to_string()
    } else {
        format!("PREFIX\n{prompt} extra\nmore")
    };
    assert_eq!(result["stdout"], PyValue::from(expected_stdout));
    assert_eq!(result["partial"], PyValue::Bool(false));
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["echo PREFIX", "PREFIX", prompt],
        "run_i294_shipped_prefix_case terminal",
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo HUMAN\necho PREFIX\n".to_vec(),
        "prefix 完成判定不增加或重送 TX"
    );
    let evidence_after = h.rx.prompt_evidence_literal_for_test();
    let state = state_of(&h);
    (result, evidence_before, evidence_after, state)
}

fn state_of(h: &ActorRig) -> String {
    pget(&h.get_state(), "state")
        .as_str()
        .unwrap_or("")
        .to_string()
}

/// passthrough 安靜 30 s 升 READY（SC-35）。
fn passthrough_ready(profile: &str) -> ActorRig {
    let h = ActorRig::new(profile).attach();
    h.wait_state("ATTACHED");
    h.advance(Duration::from_secs(30));
    h.wait_state("READY");
    h
}

// ---------------------------------------------------------------------------
// Step 1 程式碼列
// ---------------------------------------------------------------------------

#[test]
fn line_command_stdout_extraction_and_done() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"echo hi\n", b"echo hi\r\nhi\r\nroot@t:/# ");
    let id = h.submit_ok("echo hi");
    let rec = h.wait_done(&id);
    assert_eq!(
        (
            rec["status"].clone(),
            rec["stdout"].clone(),
            rec["partial"].clone()
        ),
        (
            PyValue::from("done"),
            PyValue::from("hi"),
            PyValue::Bool(false)
        )
    );
    assert_eq!(rec["execution_mode"], PyValue::from("line"));
}

#[test]
fn i262_arrow_output_segments_are_preserved() {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "obuspa -c get Device.DNS.Diagnostics.";
    let (waiter_tx, waiter_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            let _ = waiter_tx.send(());
        })));
    let id = h.submit_ok(command);
    wait_tx(&h, format!("{command}\n").as_bytes());
    waiter_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("ActorRig completion deadline 與 waiter 已建立");

    h.inject_rx_processed(
        format!(
            "{command}\r\nDevice.DNS.Diagnostics.NumberOfRepetitions => 0\r\n"
        )
        .as_bytes(),
    );
    h.inject_rx_processed(b"Device.DNS.Diagnostics.DNSServer => ");
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "=> 輸出尾端不得被當成 command prompt"
    );
    let (checks, end) = h.rx.snapshot_wait_progress_for_test();
    h.clock.advance(Duration::from_millis(51));
    assert!(
        h.rx
            .wait_for_snapshot_wait_progress_for_test(checks, end, Duration::from_secs(5)),
        "B =>  後 evaluator 應已跨過 50 ms poll 間隔"
    );
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "跨過 poll 間隔後，B =>  仍不得完成"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i262_arrow_output_segments_are_preserved running");

    h.inject_rx_processed(
        b"\r\nDevice.DNS.Diagnostics.HostName => 1\r\nroot@t:/# ",
    );
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(
        result["stdout"],
        PyValue::from(
            "Device.DNS.Diagnostics.NumberOfRepetitions => 0\n\
Device.DNS.Diagnostics.DNSServer => \n\
Device.DNS.Diagnostics.HostName => 1"
        )
    );
    assert_eq!(result["partial"], PyValue::Bool(false));
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &[command, "root@t:/# "],
        "i262_arrow_output_segments_are_preserved terminal",
    );
}

fn run_i262_unanchored_arrow_output(co_packed: bool) {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^.*[>#][ \t]*",
    );
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
    let command = "obuspa -c get Device.DNS.Diagnostics.DNSServer";
    let output = "Device.DNS.Diagnostics.DNSServer => 8";
    let id = h.submit_ok(command);
    wait_tx(&h, format!("{command}\n").as_bytes());

    if co_packed {
        let (checks, end) = h.rx.snapshot_wait_progress_for_test();
        h.inject_rx_processed(format!("{command}\r\n{output}").as_bytes());
        h.clock.advance(Duration::from_millis(51));
        assert!(
            h.rx
                .wait_for_snapshot_wait_progress_for_test(checks, end, Duration::from_secs(5)),
            "合包抵達的箭頭值已由 command evaluator 檢查"
        );
    } else {
        h.inject_rx_processed(
            format!("{command}\r\nDevice.DNS.Diagnostics.DNSServer => ").as_bytes(),
        );
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        let (checks, end) = h.rx.snapshot_wait_progress_for_test();
        h.inject_rx_reader_processed(b"8");
        h.clock.advance(Duration::from_millis(51));
        assert!(
            h.rx
                .wait_for_snapshot_wait_progress_for_test(checks, end, Duration::from_secs(5)),
            "分段抵達的箭頭值已由 command evaluator 檢查"
        );
    }

    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "=> 後的值仍是 #262 輸出；未收到真正 prompt 前不可完成"
    );
    bc22_assert_zero_decision_meta(&h, &id, "run_i262_unanchored_arrow_output running");
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    h.advance(Duration::from_millis(51));
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(output), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &[command, output, "root@t:/# "],
        "run_i262_unanchored_arrow_output terminal",
    );
}

#[test]
fn i262_unanchored_arrow_output_split_value_waits_for_prompt() {
    run_i262_unanchored_arrow_output(false);
}

#[test]
fn i262_unanchored_arrow_output_co_packed_waits_for_prompt() {
    run_i262_unanchored_arrow_output(true);
}

#[test]
fn bc22_prefix_greedy_arrow_value_split_and_co_packed() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*[>#][ \t]*");
    let command = "obuspa -c get Device.DNS.Diagnostics.HostName";
    let output = "Device.DNS.Diagnostics.HostName => a# b";

    for co_packed in [false, true] {
        let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_ok(command);
        wait_tx(&h, format!("{command}\n").as_bytes());

        if co_packed {
            let (checks, end) = h.rx.snapshot_wait_progress_for_test();
            h.inject_rx_reader_processed(format!("{command}\r\n{output}").as_bytes());
            h.clock.advance(Duration::from_millis(51));
            assert!(
                h.rx.wait_for_snapshot_wait_progress_for_test(
                    checks,
                    end,
                    Duration::from_secs(5),
                ),
                "合包的貪婪箭頭輸出已由 evaluator 檢查"
            );
        } else {
            // 設計 r2f2d4 §3.9 A 表：分包的 `=> a# ` 先到時，尾行以 prompt 符號結尾，
            // 依日常優先規則當筆完成；後到的 b 與真 prompt 不回填。等待的是正式匹配事件。
            let (matched_rx, resume_matched_tx) = pause_on_snapshot_match(&h.rx, |snapshot| {
                snapshot
                    .text
                    .ends_with("Device.DNS.Diagnostics.HostName => a# ")
            });
            h.inject_rx_reader_processed(
                format!("{command}\r\nDevice.DNS.Diagnostics.HostName => a# ").as_bytes(),
            );
            let matched = matched_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("分包的 `=> a# ` 已由 evaluator 正式匹配");
            assert!(
                matched.ends_with("Device.DNS.Diagnostics.HostName => a# "),
                "{matched:?}"
            );
            resume_matched_tx
                .send(())
                .expect("釋放分包 `=> a# ` 的完成判定");

            let terminal = h.wait_done(&id);
            assert_eq!(terminal["status"], PyValue::from("done"), "{terminal:?}");
            assert_eq!(terminal["stdout"], PyValue::from(""), "{terminal:?}");
            assert_eq!(terminal["partial"], PyValue::Bool(false), "{terminal:?}");
            assert_eq!(terminal["error_code"], PyValue::Null, "{terminal:?}");
            assert_eq!(terminal["recovery_action"], PyValue::Null, "{terminal:?}");
            bc22_assert_cmd_decision_meta(
                &h,
                &id,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
                &[command, "HostName => a# "],
                "bc22_prefix_greedy_arrow_value split terminal",
            );
            let meta_before = bc22_decision_meta_records_for_cmd(&h, &id);

            h.inject_rx_reader_processed(b"b");
            assert_eq!(
                h.command_get(&id),
                terminal,
                "已提交的結果不得被後到的 b 回填"
            );
            assert_eq!(
                wal_tx_bytes_since(&h, tx_count),
                format!("{command}\n").as_bytes(),
                "分包提早完成不得送救援鍵或重送命令"
            );
            h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
            assert_eq!(
                h.command_get(&id),
                terminal,
                "已提交的結果不得被後到的真 prompt 回填"
            );
            assert_eq!(
                bc22_decision_meta_records_for_cmd(&h, &id),
                meta_before,
                "後到 RX 不得新增或擴張已提交 META"
            );
            assert_eq!(
                wal_tx_bytes_since(&h, tx_count),
                format!("{command}\n").as_bytes(),
                "後到 RX 不得觸發任何 TX"
            );
            assert_eq!(
                state_of(&h),
                "READY",
                "完成後 session 維持 READY；co_packed={co_packed}"
            );
            continue;
        }

        assert_eq!(
            h.command_get(&id)["status"],
            PyValue::from("running"),
            "箭頭位於 greedy regex 的實際 match 範圍內時，真 prompt 前不得完成；co_packed={co_packed}"
        );
        bc22_assert_zero_decision_meta(&h, &id, "bc22_prefix_greedy_arrow_value co_packed running");

        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            format!("{command}\n").as_bytes(),
            "歧義箭頭輸出期間不得送救援鍵或重送命令"
        );
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        h.advance(Duration::from_millis(51));
        let result = h.wait_done(&id);
        assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
        assert_eq!(result["stdout"], PyValue::from(output), "{result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &[command, output, "root@t:/# "],
            "bc22_prefix_greedy_arrow_value co_packed terminal",
        );
        assert_eq!(
            state_of(&h),
            "READY",
            "完成後 session 維持 READY；co_packed={co_packed}"
        );
    }
}

#[test]
fn bc22_prefix_arrow_candidate_timeout_has_no_rescue() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*[>#][ \t]*");

    for silence_entry in [true, false] {
        for (case_index, output) in [
            "Device.DNS.Diagnostics.DNSServer => 8",
            "Device.DNS.Diagnostics.HostName => a# b",
        ]
        .into_iter()
        .enumerate()
        {
            let label = format!("silence={silence_entry}, output={output}");
            let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
            let command = format!("printf BC22_TIMEOUT_{silence_entry}_{case_index}");
            let tx_count = h.wal_tx_payloads().len();
            let id = h.submit_with(&command, |request| {
                request.timeout_s = 0.2;
                request.expected_duration_s = Some(if silence_entry { 1.0 } else { 0.45 });
            });
            wait_tx(&h, format!("{command}\n").as_bytes());

            let (checks, end) = h.rx.snapshot_wait_progress_for_test();
            h.inject_rx_reader_processed(format!("{command}\r\n{output}").as_bytes());
            h.clock.advance(Duration::from_millis(51));
            assert!(
                h.rx.wait_for_snapshot_wait_progress_for_test(checks, end, Duration::from_secs(5)),
                "歧義候選已進入 evaluator；{label}"
            );
            assert_eq!(
                h.command_get(&id)["status"],
                PyValue::from("running"),
                "歧義箭頭候選在期限前須維持 running；{label}"
            );
            bc22_assert_zero_decision_meta(&h, &id, &format!("arrow candidate running ({label})"));

            if silence_entry {
                h.clock.advance(Duration::from_millis(201));
            } else {
                for _ in 0..2 {
                    h.clock.advance(Duration::from_millis(100));
                    let (checks, end) = h.rx.snapshot_wait_progress_for_test();
                    h.inject_rx_reader_processed(b" ");
                    h.clock.advance(Duration::from_millis(51));
                    assert!(
                        h.rx.wait_for_snapshot_wait_progress_for_test(
                            checks,
                            end,
                            Duration::from_secs(5),
                        ),
                        "期限前續到 RX 後 evaluator 應重判歧義候選；{label}"
                    );
                    assert_eq!(
                        h.command_get(&id)["status"],
                        PyValue::from("running"),
                        "續到 RX 不得把歧義候選改成完成；{label}"
                    );
                }
            }

            advance_until(
                &h,
                Duration::from_millis(50),
                &format!("BC-22 ambiguous timeout: {label}"),
                |rig| is_done(rig, &id),
            );
            let result = h.wait_done(&id);
            bc22_assert_zero_decision_meta(&h, &id, &format!("arrow candidate terminal ({label})"));
            let expected_stdout = if silence_entry {
                output.to_string()
            } else {
                format!("{output}  ")
            };
            assert_eq!(result["status"], PyValue::from("error"), "{label}: {result:?}");
            assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{label}: {result:?}");
            assert_eq!(result["partial"], PyValue::Bool(true), "{label}: {result:?}");
            assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{label}: {result:?}");
            assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{label}: {result:?}");
            assert_eq!(
                wal_tx_bytes_since(&h, tx_count),
                format!("{command}\n").as_bytes(),
                "Uncertain 在 silence 與 absolute deadline 都不得送救援鍵；{label}"
            );
            assert_eq!(state_of(&h), "READY", "歧義逾時不得降級 READY；{label}");
        }
    }
}

#[test]
fn bc22_prefix_identity_fragment_waits_for_prompt_end() {
    bc22_identity_fragment_case(false);
    bc22_identity_fragment_case(true);
}

fn bc22_identity_fragment_case(echo: bool) {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let prompt = b"root@prplOS:/# ";
    let label = if echo { "echo" } else { "no-echo" };
    let h = ActorRig::new(&profile).ready_with_prompt(prompt);
    h.rx.clear();
    assert!(h.rx.prompt_evidence_literal_for_test().is_none());
    let command = "printf BC22_IDENTITY";
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf BC22_IDENTITY\n");

    let first = if echo {
        b"printf BC22_IDENTITY\r\nBC22_IDENTITY\r\nroot@prplOS".as_slice()
    } else {
        b"\r\nBC22_IDENTITY\r\nroot@prplOS".as_slice()
    };
    let (evaluated_rx, resume_evaluation_tx) =
        pause_on_snapshot_evaluated(&h.rx, |snapshot| snapshot.text.ends_with("root@prplOS"));
    h.inject_rx_reader_processed(first);
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("含裸 root@prplOS 的 RX 已由 evaluator 判定");
    assert!(evaluated.ends_with("root@prplOS"), "{label}: {evaluated:?}");
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "裸 root@prplOS 缺少固定尾端特徵，不得提前完成；{label}"
    );
    bc22_assert_zero_decision_meta(&h, &id, &format!("bc22_identity_fragment_case ({label}) running"));
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "regex prefix 候選不得自行建立 prompt evidence；{label}"
    );
    resume_evaluation_tx
        .send(())
        .expect("釋放已判定的裸 identity snapshot");

    let prompt_suffix = prompt[b"root@prplOS".len()..].to_vec();
    let prompt_suffix_text = String::from_utf8(prompt_suffix.clone()).expect("ASCII prompt suffix");
    let (accepted_rx, resume_accepted_tx) = pause_on_snapshot_accepted(&h.rx, move |snapshot| {
        snapshot.text.ends_with(&prompt_suffix_text)
    });
    h.inject_rx_reader_processed(&prompt_suffix);
    h.clock.advance(Duration::from_millis(51));
    let accepted = accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("含完整 prompt suffix 的 RX 已通過 evaluator 接受檢查");
    assert!(accepted.ends_with("root@prplOS:/# "), "{label}: {accepted:?}");
    resume_accepted_tx
        .send(())
        .expect("釋放已接受的完整 prompt snapshot");

    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{label}: {result:?}");
    assert_eq!(result["stdout"], PyValue::from("BC22_IDENTITY"), "{label}: {result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{label}: {result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{label}: {result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{label}: {result:?}");
    let expected_meta = if echo {
        Bc22ExpectedMeta::regex_tail(&["regex_only", "tx_boundary_echo_assumed"], true, false)
    } else {
        Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)
    };
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(expected_meta),
        &[command, "BC22_IDENTITY", "root@prplOS:/# "],
        &format!("bc22_identity_fragment_case ({label}) terminal"),
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf BC22_IDENTITY\n",
        "補齊尾端特徵後只結算一次原命令；{label}"
    );
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "prefix 完成後仍不得建立 prompt evidence；{label}"
    );
    assert_eq!(state_of(&h), "READY", "{label}: prefix 完成不得降級 READY");
}

#[test]
fn bc22_prefix_unknown_tail_without_prompt_end_is_uncertain() {
    let cases = [
        (
            "prpl # extra",
            SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS"),
            "P7 output\r\nroot@prplOS:/# extra",
            "P7 output\nroot@prplOS:/# extra",
        ),
        (
            "router arrow without ending",
            SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^router =>[ \t]*$"),
            "P7 output\r\nrouter =>",
            "P7 output\nrouter =>",
        ),
    ];

    for (index, (label, profile, response, expected_stdout)) in cases.into_iter().enumerate() {
        let prompt = if index == 0 {
            b"root@prplOS:/# ".as_slice()
        } else {
            b"router =>".as_slice()
        };
        let h = ActorRig::new(&profile).ready_with_prompt(prompt);
        h.rx.clear();
        let command = format!("printf BC22_UNKNOWN_{index}");
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with(&command, |request| request.timeout_s = 0.2);
        wait_tx(&h, format!("{command}\n").as_bytes());
        let marker = response.to_string();
        let (evaluated_rx, resume_evaluation_tx) =
            pause_on_snapshot_evaluated(&h.rx, move |snapshot| snapshot.text.ends_with(&marker));
        h.inject_rx_reader_processed(format!("{command}\r\n{response}").as_bytes());
        let evaluated = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("含未閉合尾行的指定 RX 已由 evaluator 判定");
        assert!(evaluated.ends_with(response), "{label}: {evaluated:?}");
        h.clock.advance(Duration::from_millis(51));
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "{label}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("bc22_prefix_unknown_tail ({label}) running"));
        resume_evaluation_tx
            .send(())
            .expect("釋放已判定的未閉合尾行 snapshot");
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            format!("{command}\n").as_bytes(),
            "候選仍不確定時不得送救援；{label}"
        );
        advance_until(&h, Duration::from_millis(50), label, |rig| is_done(rig, &id));
        let result = h.wait_done(&id);
        bc22_assert_zero_decision_meta(&h, &id, &format!("bc22_prefix_unknown_tail ({label}) terminal"));
        assert_eq!(result["status"], PyValue::from("error"), "{label}: {result:?}");
        assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{label}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(true), "{label}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{label}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{label}: {result:?}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes(), "{label}");
        assert_eq!(state_of(&h), "READY", "{label}: timeout 不得降級 READY");
    }
}

#[test]
fn bc22_prefix_cwd_arrow_match_range_matrix() {
    let cwd_prompt = "root@prplOS:/tmp/a=>b# ";
    let identity = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let greedy = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*[>#][ \t]*");
    // 設計 r2f2d4 §3.9 A 表：`greedy without known suffix` 由「等到 PROMPT_TIMEOUT」改為當筆完成
    // （cwd 內含箭頭、尾行以 `# ` 結尾，不屬於文字箭頭結尾）；其餘三格預期不變。
    let cases = [
        ("identity without known suffix", identity.as_str(), false),
        ("identity with known suffix", identity.as_str(), true),
        ("greedy without known suffix", greedy.as_str(), false),
        ("greedy with known suffix", greedy.as_str(), true),
    ];

    for (label, profile, known_suffix) in cases {
        let ready_prompt = if known_suffix { cwd_prompt } else { "root@prplOS:/# " };
        let h = ActorRig::new(profile).ready_with_prompt(ready_prompt.as_bytes());
        let evidence_before = h.rx.prompt_evidence_literal_for_test();
        let command = format!("printf BC22_CWD_ARROW_{label}");
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_ok(&command);
        wait_tx(&h, format!("{command}\n").as_bytes());
        h.inject_rx_reader_processed(format!("{command}\r\n{cwd_prompt}").as_bytes());
        h.advance(Duration::from_millis(51));

        let result = h.wait_done(&id);
        let expected_meta = match label {
            "identity without known suffix" | "greedy without known suffix" => {
                Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)
            }
            "identity with known suffix" => {
                Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)
            }
            "greedy with known suffix" => Bc22ExpectedMeta::exact_literal_proven(),
            other => unreachable!("未知 cwd arrow case: {other}"),
        };
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(expected_meta),
            &[command.as_str(), cwd_prompt],
            &format!("bc22_prefix_cwd_arrow_match_range_matrix ({label})"),
        );
        assert_eq!(result["status"], PyValue::from("done"), "{label}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from(""), "{label}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "{label}: {result:?}");
        if label == "greedy without known suffix" {
            assert_eq!(result["error_code"], PyValue::Null, "{label}: {result:?}");
            assert_eq!(result["recovery_action"], PyValue::Null, "{label}: {result:?}");
            assert_eq!(
                h.rx.prompt_evidence_literal_for_test(),
                evidence_before,
                "heuristic 完成不得更新 prompt evidence；{label}"
            );
        }
        assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes(), "{label}");
        assert_eq!(state_of(&h), "READY", "{label}: cwd arrow 不得降級 READY");
    }
}

#[test]
fn bc22_prefix_known_suffix_precedes_line_start() {
    let prompt = "root@Speedport Smart 4 Typ A:~# ";
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
    );
    let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());
    let command = "printf BC22_SUFFIX_NUL";
    let output = format!("{prompt}diagnostic\0");
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_ok(command);
    wait_tx(&h, b"printf BC22_SUFFIX_NUL\n");
    h.inject_rx_reader_processed(format!("{command}\r\n{output}{prompt}").as_bytes());
    h.advance(Duration::from_millis(51));
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(output), "完整字面 suffix 必須優先，保留 NUL：{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &[command, prompt, "diagnostic"],
        "bc22_prefix_known_suffix_precedes_line_start terminal",
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf BC22_SUFFIX_NUL\n");
    assert_eq!(state_of(&h), "READY");
}

#[test]
fn bc22_prefix_stale_snapshot_rechecks_suffix_boundary() {
    let prompt = "root@Speedport Smart 4 Typ A:~# ";
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
    );
    let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());
    let command = "printf BC22_STALE_SUFFIX";
    let prompt_at_start = prompt.to_string();
    let id = h.submit_ok(command);
    wait_tx(&h, b"printf BC22_STALE_SUFFIX\n");
    let (evaluated_rx, resume_tx) = pause_on_snapshot_evaluated(&h.rx, move |snapshot| {
        snapshot.text.contains(command) && snapshot.text.ends_with(&prompt_at_start)
    });
    h.inject_rx_reader_processed(format!("{command}\r\n{prompt}").as_bytes());
    let first_snapshot = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第一個 suffix snapshot 已由命令路徑判定");
    assert!(first_snapshot.ends_with(prompt), "{first_snapshot:?}");
    bc22_assert_zero_decision_meta(&h, &id, "bc22_prefix_stale_snapshot pre-commit");
    h.inject_rx_reader_processed(format!("diagnostic\0{prompt}").as_bytes());
    resume_tx.send(()).expect("釋放第一個 snapshot，觸發 stale 重查");
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(
        result["stdout"],
        PyValue::from(format!("{prompt}diagnostic\0")),
        "新 RX 先於完成提交抵達時，必須以同一有效 snapshot 的最後 suffix 裁切"
    );
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &[command, prompt, "diagnostic"],
        "bc22_prefix_stale_snapshot terminal",
    );
    assert_eq!(state_of(&h), "READY");
}

fn bc22_run_completion_matrix_case(
    label: &str,
    profile: &str,
    prompt: &str,
    echo: bool,
    background: bool,
) {
    let h = ActorRig::new(profile).ready_with_prompt(prompt.as_bytes());
    let command = format!("printf BC22_MATRIX_{label}");
    let output = format!("OUTPUT_{label}");
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(&command, |request| {
        request.timeout_s = 0.2;
        if background {
            request.mode = "background".into();
        }
    });
    wait_tx(&h, format!("{command}\n").as_bytes());
    let response = if echo {
        format!("{command}\r\n{output}\r\n{prompt}")
    } else {
        format!("\r\n{output}\r\n{prompt}")
    };
    h.inject_rx_reader_processed(response.as_bytes());
    h.advance(Duration::from_millis(51));
    let result = h.wait_done(&id);
    let expected_meta = if label.starts_with("speedport/") {
        Bc22ExpectedMeta::exact_literal_proven()
    } else {
        Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)
    };
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(expected_meta),
        &[output.as_str(), prompt],
        &format!("bc22_run_completion_matrix_case ({label})"),
    );
    assert_eq!(result["status"], PyValue::from("done"), "{label}: {result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{label}: {result:?}");
    assert_eq!(result["execution_mode"], PyValue::from(if background { "background" } else { "line" }));
    let actual_stdout = if background {
        let tail = h.request(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 0,
            limit: 200,
        });
        assert_eq!(tail["status"], PyValue::from("active"), "{label}: {tail:?}");
        i309_tail_text(&tail)
    } else {
        result["stdout"].as_str().unwrap_or_default().to_string()
    };
    let expected_stdout = if !background {
        output.clone()
    } else if echo {
        format!("{command}\n{output}\n{prompt}")
    } else {
        format!("\n{output}\n{prompt}")
    };
    assert_eq!(actual_stdout, expected_stdout, "{label}: output capture must be exact");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes(), "{label}");
    assert_eq!(state_of(&h), "READY", "{label}");
}

#[test]
fn bc22_prefix_echo_and_no_echo_completion_matrix() {
    let cases = [
        ("prpl", "root@prplOS", "root@prplOS:/# "),
        (
            "speedport",
            r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
            "root@Speedport Smart 4 Typ A:~# ",
        ),
    ];
    for (profile_name, regex, prompt) in cases {
        let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", regex);
        for echo in [false, true] {
            for background in [false, true] {
                let label = format!(
                    "{profile_name}/echo={echo}/background={background}"
                );
                bc22_run_completion_matrix_case(&label, &profile, prompt, echo, background);
            }
        }
    }
}

#[test]
fn bc22_prefix_full_match_without_evidence_uses_ending_heuristic() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^root@t:/#[ \t]*");
    let prompt = "root@t:/# ";

    for echo in [true, false] {
        let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());
        h.rx.clear();
        assert!(
            h.rx.prompt_evidence_literal_for_test().is_none(),
            "測試開始前已清除 READY prompt evidence"
        );
        let command = format!("printf BC22_FULL_MATCH_{echo}");
        let output = format!("OUTPUT_{echo}");
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_ok(&command);
        wait_tx(&h, format!("{command}\n").as_bytes());

        let response = if echo {
            format!("{command}\r\n{output}\r\n{prompt}")
        } else {
            format!("\r\n{output}\r\n{prompt}")
        };
        h.inject_rx_reader_processed(response.as_bytes());
        h.advance(Duration::from_millis(51));

        let result = h.wait_done(&id);
        let expected_meta = if echo {
            Bc22ExpectedMeta::regex_tail(&["regex_only", "tx_boundary_echo_assumed"], true, false)
        } else {
            Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)
        };
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(expected_meta),
            &[output.as_str(), prompt],
            &format!("bc22_prefix_full_match_without_evidence (echo={echo})"),
        );
        assert_eq!(
            result["status"],
            PyValue::from("done"),
            "echo={echo}: {result:?}"
        );
        assert_eq!(
            result["stdout"],
            PyValue::from(output),
            "echo={echo}: {result:?}"
        );
        assert_eq!(
            result["partial"],
            PyValue::Bool(false),
            "echo={echo}: {result:?}"
        );
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test(),
            None,
            "未知 prefix 完成不可自行建立 prompt evidence；echo={echo}"
        );
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            format!("{command}\n").as_bytes(),
            "完整 match 的方案 B 判定不得增加 TX；echo={echo}"
        );
        assert_eq!(
            state_of(&h),
            "READY",
            "echo={echo}: prefix 完成不得降級 READY"
        );
    }
}

#[test]
fn bc22_prefix_human_context_never_clears_pending() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@prplOS:/# ");
    h.rx.clear();
    let tx_count = h.wal_tx_payloads().len();
    let command = "printf BC22_HUMAN_PENDING";
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            entered_tx.send(()).expect("等待首次 completion snapshot");
            resume_rx.recv().expect("釋放首次 completion snapshot");
        })));
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf BC22_HUMAN_PENDING\n");
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command 已進入首次 snapshot wait");
    h.rx
        .record_human_tx_for_test(b"echo HUMAN_PENDING\n", &*h.clock);
    let (checks, end) = h.rx.snapshot_wait_progress_for_test();
    h.inject_rx_reader_processed(
        b"printf BC22_HUMAN_PENDING\r\nBC22_HUMAN_PENDING\r\nroot@prplOS:/# ",
    );
    h.clock.advance(Duration::from_millis(51));
    resume_tx.send(()).expect("釋放首次 snapshot wait");
    assert!(
        h.rx.wait_for_snapshot_wait_progress_for_test(checks, end, Duration::from_secs(5)),
        "pending human 的 echo prefix snapshot 已由 evaluator 檢查"
    );
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "bc22_prefix_human_context running");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf BC22_HUMAN_PENDING\n");
    advance_until(&h, Duration::from_millis(50), "BC22 human pending timeout", |rig| is_done(rig, &id));
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "bc22_prefix_human_context terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf BC22_HUMAN_PENDING\n");
    assert_eq!(state_of(&h), "READY", "prefix 不得清除 human pending 或降級 READY");
}

fn bc22_assert_stale_prefix_is_rejected(kind: &str) -> PyDict {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@prplOS:/# ");
    h.rx.clear();
    h.dev
        .on_tx_reply(b"\x03", b"^C\r\nroot@prplOS:/# ");
    let command = format!("printf BC22_STALE_{kind}");
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(&command, |request| request.timeout_s = 0.2);
    wait_tx(&h, format!("{command}\n").as_bytes());
    let matched_command = command.clone();
    let (evaluated_rx, resume_tx) = pause_on_snapshot_evaluated(&h.rx, move |snapshot| {
        snapshot.text.contains(&matched_command) && snapshot.text.ends_with("root@prplOS:/# ")
    });
    h.inject_rx_reader_processed(
        format!("{command}\r\nBC22_STALE_OUTPUT\r\nroot@prplOS:/# ").as_bytes(),
    );
    let stale = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("{kind}: prefix completion snapshot 未被 evaluator 檢查"));
    assert!(stale.ends_with("root@prplOS:/# "), "{kind}: {stale:?}");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "{kind}: prefix 候選在 stale barrier 前不得自行寫回 evidence"
    );
    bc22_assert_zero_decision_meta(&h, &id, &format!("bc22_assert_stale_prefix ({kind}) pre-barrier"));
    match kind {
        "clear" => h.rx.clear(),
        "profile" => h
            .rx
            .set_human_prompt_regex_for_test("different@host:.*# "),
        "epoch" => h.rx.activate_epoch_for_test(9),
        other => panic!("未知 BC-22 stale barrier: {other}"),
    }
    resume_tx.send(()).expect("釋放已判定的候選，讓 stale 檢查重跑");
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "{kind}: clear/profile/epoch 變更後不得提交舊 prefix 判定"
    );
    bc22_assert_zero_decision_meta(&h, &id, &format!("bc22_assert_stale_prefix ({kind}) running"));
    advance_until(&h, Duration::from_millis(50), kind, |rig| is_done(rig, &id));
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, &format!("bc22_assert_stale_prefix ({kind}) terminal"));
    assert_eq!(result["partial"], PyValue::Bool(true), "{kind}: {result:?}");
    assert_ne!(result["stdout"], PyValue::from("BC22_STALE_OUTPUT"), "{kind}: stale completion 裁切了 stdout");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "{kind}: clear/profile/epoch 失效後不得寫回 prefix evidence"
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n\x03").as_bytes(), "{kind}");
    assert_eq!(state_of(&h), "READY", "{kind}");
    result
}

#[test]
fn bc22_prefix_profile_epoch_and_clear_invalidate_decision() {
    for kind in ["clear", "profile", "epoch"] {
        bc22_assert_stale_prefix_is_rejected(kind);
    }
}

fn bc22_daily_row_034_stale_barrier_case(kind: &str) -> PyDict {
    let h = ActorRig::new(SHELL_PROFILE).ready_with_prompt(b"root@t:/new# ");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/new# "),
        "row 34 起點是 READY 流程自然取得的 Q evidence"
    );
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/new# ");
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (wait_entered_tx, wait_entered_rx) = bounded(1);
    let (wait_resume_tx, wait_resume_rx) = bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            wait_entered_tx.send(()).expect("命令完成等待已建立");
            wait_resume_rx.recv().expect("釋放已建立的命令完成等待");
        })));

    let command = "printf X";
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf X\n");
    wait_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("FakeClock 推進前確認命令完成等待已建立");
    wait_resume_tx.send(()).expect("釋放已建立的命令完成等待");

    let (first_event_tx, first_event_rx) = bounded(1);
    let (first_resume_tx, first_resume_rx) = bounded(1);
    let first_watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: first_event_tx,
        resume: first_resume_rx,
        matches: Arc::new(|snapshot| snapshot.ends_with("root@t:/new# ")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(first_watch.hook()));
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/new# ");
    let (first_matched, first_snapshot) = first_event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("e+x+Q 已完成分類且在提交前暫停");
    assert!(first_matched, "舊候選必須先被攔截再製造 stale barrier：{first_snapshot:?}");
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/new# "));

    match kind {
        "clear" => h.rx.clear(),
        "profile" => h.rx.set_human_prompt_regex_for_test("different@host:.*# "),
        "epoch" => h.rx.activate_epoch_for_test(9),
        other => panic!("未知 BC-22 stale barrier: {other}"),
    }
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "{kind}: barrier 清除舊 evidence");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "{kind}: 尚未提交 stale 決定");
    bc22_assert_zero_decision_meta(&h, &id, &format!("row 034 ({kind}) running"));

    let (stale_event_tx, stale_event_rx) = bounded(1);
    let (stale_resume_tx, stale_resume_rx) = bounded(1);
    let stale_watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: stale_event_tx,
        resume: stale_resume_rx,
        matches: Arc::new(|_| true),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(stale_watch.hook()));
    first_resume_tx.send(()).expect("釋放提交前的候選，讓 barrier 重評");
    let (stale_matched, stale_snapshot) = stale_event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("barrier 後的 snapshot 已重新分類");
    assert!(!stale_matched, "{kind}: barrier 後舊候選不可重用：{stale_snapshot:?}");

    h.clock.advance(Duration::from_millis(201));
    h.send_control(ControlEvent::Tick);
    stale_resume_tx.send(()).expect("釋放 barrier 後的重新分類");
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, &format!("row 034 ({kind}) terminal"));
    assert_eq!(result["partial"], PyValue::Bool(true), "{kind}: {result:?}");
    let (expected_status, expected_stdout, expected_error, expected_recovery, rescue, recovered) =
        match kind {
            "clear" => (
                "done",
                "^C",
                None,
                Some("CTRL_C"),
                b"\x03".as_slice(),
                true,
            ),
            "profile" => (
                "done",
                "X\nroot@t:/new# ^C",
                None,
                Some("CTRL_C"),
                b"\x03".as_slice(),
                true,
            ),
            // 編排者第二批裁決 NR-12：epoch 不換 profile，期限 snapshot 上舊 prompt 仍是候選而不能提交
            // → U、零救援；與列 49 的 takeover 第一筆同形狀，值取自 `f611abed` 的實跑結果。stdout 是
            // Uncertain 的 stdout（echo 之後到結尾、保留尾行），不是成功裁切後的值。
            "epoch" => (
                "error",
                "X\nroot@t:/new# ",
                Some("PROMPT_TIMEOUT"),
                Some("NONE"),
                b"".as_slice(),
                false,
            ),
            other => panic!("未知 BC-22 stale barrier: {other}"),
        };
    assert_eq!(result["status"], PyValue::from(expected_status), "{kind}: {result:?}");
    assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{kind}: {result:?}");
    assert_eq!(
        result["error_code"],
        expected_error.map_or(PyValue::Null, PyValue::from),
        "{kind}: {result:?}"
    );
    assert_eq!(
        result["recovery_action"],
        expected_recovery.map_or(PyValue::Null, PyValue::from),
        "{kind}: {result:?}"
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        [b"printf X\n".as_slice(), rescue].concat(),
        "{kind}: stale 候選不得提交；命令之後的 TX 逐 byte 等於預期（epoch：零救援）"
    );
    let mut expected_rx = b"printf X\r\nX\r\nroot@t:/new# ".to_vec();
    if recovered {
        expected_rx.extend_from_slice(b"^C\r\nroot@t:/new# ");
    }
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(actual_rx, expected_rx, "{kind}: RX WAL 原 byte 與順序不變");
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "{kind}: 不學 stale Q");
    if recovered {
        let tail = h.request(SessionRequest::ResultTail {
            cmd_id: id,
            from_chunk: 0,
            limit: 10,
        });
        assert_eq!(
            tail["error_code"],
            PyValue::from("PROMPT_TIMEOUT_RECOVERED"),
            "{kind}: {tail:?}"
        );
    }
    assert_eq!(state_of(&h), "READY", "{kind}");
    result
}

fn bc22_daily_row_034_stale_barriers_exact_result() {
    for kind in ["clear", "profile", "epoch"] {
        bc22_daily_row_034_stale_barrier_case(kind);
    }
}

#[test]
fn bc22_prefix_no_candidate_preserves_recovery() {
    let profile = shell_profile_with_two_recovery_keys();
    for silence_entry in [false, true] {
        let h = ActorRig::new(&profile).ready();
        h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
        // peer 對 Ctrl-C 的回覆必須在 recovery prompt 等待的 FakeClock 期限內被讀到。FakeClock 只推進到
        // recovery waiter 進入為止；確認回覆已由 reader 追加後才放行 waiter，不靠實時節奏。
        let (recovery_wait_tx, recovery_wait_rx) = crossbeam_channel::bounded(1);
        let (resume_recovery_tx, resume_recovery_rx) = crossbeam_channel::bounded::<()>(1);
        h.rx
            .set_regex_wait_enter_hook_for_test(Some(Arc::new(move || {
                recovery_wait_tx
                    .send(())
                    .expect("no-candidate recovery prompt waiter 已建立");
                let _ = resume_recovery_rx.recv();
            })));
        let command = format!("printf BC22_NO_CANDIDATE_{silence_entry}");
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with(&command, |request| {
            request.timeout_s = 0.2;
            request.expected_duration_s = Some(if silence_entry { 1.0 } else { 0.45 });
        });
        wait_tx(&h, format!("{command}\n").as_bytes());
        let response = format!("{command}\r\nordinary output\r\n");
        h.inject_rx_reader_processed(response.as_bytes());
        advance_until(
            &h,
            Duration::from_millis(50),
            "BC22 no-candidate recovery waiter",
            |_| recovery_wait_rx.try_recv().is_ok(),
        );
        h.wait_for("no-candidate Ctrl-C 的回覆已由 reader 追加", |rig| {
            rig.rx.snapshot_from(0).text.ends_with("^C\r\nroot@t:/# ")
        });
        resume_recovery_tx
            .send(())
            .expect("釋放 no-candidate recovery prompt waiter");
        let result = h.wait_done(&id);
        bc22_assert_zero_decision_meta(
            &h,
            &id,
            &format!("bc22_prefix_no_candidate_preserves_recovery silence={silence_entry}"),
        );
        assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
        assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
        assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            format!("{command}\n\x03").as_bytes(),
            "無候選仍走原有救援矩陣；silence_entry={silence_entry}"
        );
        let recovered = h.request(SessionRequest::ResultTail {
            cmd_id: id,
            from_chunk: 0,
            limit: 10,
        });
        assert_eq!(recovered["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"), "{recovered:?}");
        assert_eq!(state_of(&h), "READY");
    }
}

#[test]
fn bc22_prefix_empty_match_does_not_create_candidate_or_evidence() {
    let profile = SHELL_PROFILE
        .replace("(?m)^root@t:.*# ", r"(?m)^")
        .replace(
            "timeout_s: 2.0",
            "timeout_s: 2.0\n    timeout_recovery_keys: []",
        );
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
    h.rx.clear();
    assert!(h.rx.prompt_evidence_literal_for_test().is_none());

    let command = "printf BC22_EMPTY_MATCH";
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf BC22_EMPTY_MATCH\n");
    let (checks, end) = h.rx.snapshot_wait_progress_for_test();
    h.inject_rx_reader_processed(b"printf BC22_EMPTY_MATCH\r\nordinary output");
    assert!(
        h.rx.snapshot_from(0).text.contains("ordinary output"),
        "ActorRig 的 RX window 保留了命令輸出"
    );
    h.clock.advance(Duration::from_millis(51));
    assert!(
        h.rx.wait_for_snapshot_wait_progress_for_test(checks, end, Duration::from_secs(5)),
        "空 regex match 的 tail snapshot 已由正式命令路徑檢查"
    );
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "空 regex match 不得成為 prompt candidate"
    );
    bc22_assert_zero_decision_meta(&h, &id, "bc22_prefix_empty_match running");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "空 regex match 不得建立 prompt evidence"
    );

    // 編排者裁決 NR-3：命令結束後 session 會轉 ATTACHED 並送出登入探測的 `\n`，與「命令之後沒有其他
    // TX」的斷言之間沒有同步。改在逾時決策點（無 human、準備進入救援分流）暫停 OpRunner 取 TX 快照，
    // 逐位元組比對維持不變；救援鍵清單為空，之後不會再有救援 TX（下方另以 TX 來源確認）。
    let (decision_tx, decision_rx) = bounded(1);
    let (resume_decision_tx, resume_decision_rx) = bounded::<()>(1);
    h.rx
        .set_timeout_rescue_decision_hook_for_test(Some(Arc::new(move || {
            decision_tx
                .send(())
                .expect("empty match 的逾時救援決策點");
            let _ = resume_decision_rx.recv();
        })));
    advance_until(
        &h,
        Duration::from_millis(50),
        "BC-22 empty match timeout decision",
        |_| decision_rx.try_recv().is_ok(),
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf BC22_EMPTY_MATCH\n",
        "未設定救援鍵時，空 match 不得改變原 timeout TX"
    );
    resume_decision_tx
        .send(())
        .expect("釋放 empty match 的逾時救援決策點");
    let result = h.wait_done(&id);
    h.rx.set_timeout_rescue_decision_hook_for_test(None);
    bc22_assert_zero_decision_meta(&h, &id, "bc22_prefix_empty_match terminal");
    assert_eq!(
        result["status"],
        PyValue::from("error"),
        "{result:?}"
    );
    assert_eq!(
        result["error_code"],
        PyValue::from("PROMPT_TIMEOUT"),
        "{result:?}"
    );
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(
        result["recovery_action"],
        PyValue::from("NONE"),
        "{result:?}"
    );
    assert!(
        tx_rows(&h)
            .iter()
            .skip(tx_count)
            .all(|row| row.get("source").and_then(PyValue::as_str) != Some("system:recover")),
        "未設定救援鍵時，命令結束後也不得有救援鍵 TX"
    );
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
}

struct Bc22DailyDecisionWatch {
    rx: Arc<sw_core::uart_bridge::RxShared>,
    events: crossbeam_channel::Sender<(bool, String)>,
    resume: crossbeam_channel::Receiver<()>,
    matches: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Bc22DailyDecisionWatch {
    fn hook(self: &Arc<Self>) -> Arc<
        dyn Fn(bool, &sw_core::uart_bridge::RxSnapshot) + Send + Sync,
    > {
        let watch = Arc::clone(self);
        Arc::new(move |matched, snapshot| {
            if (watch.matches)(&snapshot.text) {
                watch
                    .events
                    .send((matched, snapshot.text.clone()))
                    .expect("測試等待指定 command snapshot 的分類");
                watch.resume.recv().expect("測試釋放指定 command snapshot");
            } else {
                watch
                    .rx
                    .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
            }
        })
    }
}

fn bc22_daily_pause_on_decision(
    rx: &Arc<sw_core::uart_bridge::RxShared>,
    matches: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> (
    crossbeam_channel::Receiver<(bool, String)>,
    crossbeam_channel::Sender<()>,
) {
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(matches),
    });
    rx.set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    (event_rx, resume_tx)
}

/// BC-22 h2c：單一命令的 `command_prompt_decision` WAL META 精確預期。
#[derive(Clone, Copy, Debug)]
struct Bc22ExpectedMeta<'a> {
    method: &'a str,
    heuristic: bool,
    boundary_proven: bool,
    reasons: &'a [&'a str],
    cut_is_some: bool,
    partial: bool,
}

impl<'a> Bc22ExpectedMeta<'a> {
    const fn exact_literal_proven() -> Self {
        Self {
            method: "exact_literal",
            heuristic: false,
            boundary_proven: true,
            reasons: &[],
            cut_is_some: true,
            partial: false,
        }
    }

    const fn exact_literal(reasons: &'a [&'a str], partial: bool) -> Self {
        Self {
            method: "exact_literal",
            heuristic: false,
            boundary_proven: false,
            reasons,
            cut_is_some: true,
            partial,
        }
    }

    const fn mutual_echo_proven() -> Self {
        Self {
            method: "mutual_echo",
            heuristic: false,
            boundary_proven: true,
            reasons: &[],
            cut_is_some: true,
            partial: false,
        }
    }

    const fn regex_tail(reasons: &'a [&'a str], cut_is_some: bool, partial: bool) -> Self {
        Self {
            method: "regex_tail",
            heuristic: true,
            boundary_proven: false,
            reasons,
            cut_is_some,
            partial,
        }
    }
}

fn bc22_decision_meta_records_in_rows(rows: &[PyDict], cmd_id: &str) -> Vec<PyDict> {
    rows.iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("cmd_id").and_then(PyValue::as_str) == Some(cmd_id)
                && row
                    .get("meta")
                    .and_then(|v| v.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("command_prompt_decision")
        })
        .cloned()
        .collect()
}

fn bc22_assert_zero_decision_meta_in_rows(rows: &[PyDict], cmd_id: &str, context: &str) {
    let metas = bc22_decision_meta_records_in_rows(rows, cmd_id);
    assert!(
        metas.is_empty(),
        "{context}：cmd_id={cmd_id} 不得寫 command_prompt_decision META，實際 {} 筆：{metas:?}",
        metas.len()
    );
}

fn bc22_assert_zero_decision_meta(h: &ActorRig, cmd_id: &str, context: &str) {
    bc22_assert_zero_decision_meta_in_rows(&h.wal_all_rows(), cmd_id, context);
}

fn bc22_assert_cmd_decision_meta_in_rows(
    rows: &[PyDict],
    cmd_id: &str,
    expected: Option<Bc22ExpectedMeta<'_>>,
    forbidden: &[&str],
    context: &str,
) -> Option<Bc22DecisionMetaFields> {
    let metas = bc22_decision_meta_records_in_rows(rows, cmd_id);
    match expected {
        None => {
            assert!(
                metas.is_empty(),
                "{context}：cmd_id={cmd_id} 不得寫 command_prompt_decision META，實際 {} 筆：{metas:?}",
                metas.len()
            );
            None
        }
        Some(exp) => {
            assert_eq!(
                metas.len(),
                1,
                "{context}：cmd_id={cmd_id} 必須恰寫 1 筆 command_prompt_decision META：{metas:?}"
            );
            Some(bc22_assert_decision_meta(
                &metas[0],
                cmd_id,
                exp.method,
                exp.heuristic,
                exp.boundary_proven,
                exp.reasons,
                exp.cut_is_some,
                exp.partial,
                forbidden,
            ))
        }
    }
}

fn bc22_assert_cmd_decision_meta(
    h: &ActorRig,
    cmd_id: &str,
    expected: Option<Bc22ExpectedMeta<'_>>,
    forbidden: &[&str],
    context: &str,
) -> Option<Bc22DecisionMetaFields> {
    bc22_assert_cmd_decision_meta_in_rows(&h.wal_all_rows(), cmd_id, expected, forbidden, context)
}

struct Bc22DailyExpected<'a> {
    status: &'a str,
    stdout: &'a str,
    partial: bool,
    error_code: Option<&'a str>,
    recovery_action: Option<&'a str>,
    result_tail_error: Option<&'a str>,
    evidence: Option<&'a str>,
    matched: bool,
    rescue: &'a [u8],
    meta: Option<Bc22ExpectedMeta<'a>>,
}

fn bc22_daily_assert_actor_vector(
    profile: &str,
    ready_prompt: &[u8],
    clear_evidence: bool,
    clear_rx: bool,
    line_prefix: Option<&[u8]>,
    command: &str,
    response: &[u8],
    response_marker: &str,
    expected: Bc22DailyExpected<'_>,
) {
    bc22_daily_assert_actor_vector_in_mode(
        profile,
        ready_prompt,
        clear_evidence,
        clear_rx,
        line_prefix,
        command,
        response,
        response_marker,
        expected,
        false,
    );
}

/// `background=true` 時以 background 模式送出同一向量，並額外斷言 execution_mode、capture 原文
/// （capture 在送出前建立，收錄之後全部的 RX；只做 CRLF→LF 清理）與 capture 仍為 active。
#[allow(clippy::too_many_arguments)]
fn bc22_daily_assert_actor_vector_in_mode(
    profile: &str,
    ready_prompt: &[u8],
    clear_evidence: bool,
    clear_rx: bool,
    line_prefix: Option<&[u8]>,
    command: &str,
    response: &[u8],
    response_marker: &str,
    expected: Bc22DailyExpected<'_>,
    background: bool,
) {
    let h = if background {
        ActorRig::new_with_hub(profile).ready_with_prompt(ready_prompt)
    } else {
        ActorRig::new(profile).ready_with_prompt(ready_prompt)
    };
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let mut recovery_reply = b"^C\r\n".to_vec();
    recovery_reply.extend_from_slice(ready_prompt);
    h.dev.on_tx_reply(b"\x03", &recovery_reply);
    if clear_rx {
        h.rx.clear();
    } else if clear_evidence {
        h.rx.clear_prompt_evidence_for_test();
    }
    if let Some(prefix) = line_prefix {
        h.inject_rx_reader_processed(prefix);
    }

    let tx_count = h.wal_tx_payloads().len();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let marker = response_marker.to_string();
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(move |snapshot| snapshot.contains(&marker)),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));

    let id = h.submit_with(command, |request| {
        request.timeout_s = 0.2;
        if background {
            request.mode = "background".into();
        }
    });
    wait_tx(&h, format!("{command}\n").as_bytes());
    h.inject_rx_reader_processed(response);
    let rx_watermark = h.rx.watermark();
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("指定 RX 已由 completion predicate 分類");
    assert!(snapshot.contains(response_marker), "{snapshot:?}");
    bc22_assert_zero_decision_meta(&h, &id, "bc22_daily_assert_actor_vector running/pre-commit");

    if expected.status != "done" || !matched {
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
    }
    resume_tx.send(()).expect("釋放分類完成的 snapshot");

    let result = h.wait_done(&id);
    if background {
        assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
        bc22_daily_assert_background_capture(
            &h,
            &id,
            rx_watermark,
            &sw_proto::pycompat::clean_text(&String::from_utf8_lossy(response)),
            command,
        );
    }
    let ready_prompt_str = String::from_utf8_lossy(ready_prompt);
    let mut forbidden_tokens = Vec::new();
    // 排除與 schema 固定鍵名／列舉字串重名的短 token（例如 U-Boot 命令 "version" 撞 JSON 鍵 "version"）
    if command.len() >= 5 && command != "version" {
        forbidden_tokens.push(command);
    }
    if ready_prompt_str.len() >= 4 {
        forbidden_tokens.push(ready_prompt_str.as_ref());
    }
    if expected.stdout.len() >= 4 && !matches!(expected.stdout, "version" | "true" | "false") {
        forbidden_tokens.push(expected.stdout);
    }
    if let Some(fields) = bc22_assert_cmd_decision_meta(
        &h,
        &id,
        expected.meta,
        &forbidden_tokens,
        "bc22_daily_assert_actor_vector terminal",
    ) {
        assert_eq!(
            bc22_reconstruct_rx_from_rows(
                &h.wal_all_rows(),
                "COM0",
                fields.wal_after_seq,
                fields.wal_through_seq
            ),
            response,
            "META 查證範圍 (wal_after_seq, wal_through_seq] 必須逐 byte 還原命令 RX"
        );
    }
    assert_eq!(matched, expected.matched, "predicate 分類：{result:?}");
    assert_eq!(result["status"], PyValue::from(expected.status), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(expected.stdout), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(expected.partial), "{result:?}");
    assert_eq!(
        result["error_code"],
        expected.error_code.map_or(PyValue::Null, PyValue::from),
        "{result:?}"
    );
    assert_eq!(
        result["recovery_action"],
        expected
            .recovery_action
            .map_or(PyValue::Null, PyValue::from),
        "{result:?}"
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        [format!("{command}\n").as_bytes(), expected.rescue].concat(),
        "命令與救援 TX 必須逐位元組相等"
    );
    let mut expected_rx = Vec::new();
    if let Some(prefix) = line_prefix {
        expected_rx.push(prefix.to_vec());
    }
    expected_rx.push(response.to_vec());
    if !expected.rescue.is_empty() {
        // 走救援的向量：peer 對救援鍵的回覆也在 RX WAL 內。
        expected_rx.push(recovery_reply.clone());
    }
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    let expected_rx: Vec<u8> = expected_rx.into_iter().flatten().collect();
    assert_eq!(
        actual_rx,
        expected_rx,
        "RX WAL 必須逐 byte 保留輸入內容與原始順序；storage chunking 不得改變串接值"
    );
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        expected.evidence,
        "prompt evidence 前後的日常向量"
    );
    if let Some(error_code) = expected.result_tail_error {
        let tail = h.request(SessionRequest::ResultTail {
            cmd_id: id,
            from_chunk: 0,
            limit: 10,
        });
        assert_eq!(tail["error_code"], PyValue::from(error_code), "{tail:?}");
    }
    assert_eq!(state_of(&h), "READY");
}

#[allow(clippy::too_many_arguments)]
fn bc22_daily_expected(
    status: &'static str,
    stdout: &'static str,
    partial: bool,
    error_code: Option<&'static str>,
    recovery_action: Option<&'static str>,
    result_tail_error: Option<&'static str>,
    evidence: Option<&'static str>,
    matched: bool,
    meta: Option<Bc22ExpectedMeta<'static>>,
) -> Bc22DailyExpected<'static> {
    Bc22DailyExpected {
        status,
        stdout,
        partial,
        error_code,
        recovery_action,
        result_tail_error,
        evidence,
        matched,
        rescue: b"",
        meta,
    }
}

/// 設計 §3.4 的 RI／RB regex 與 P＝`root@t:/# `，供列 25、26 的四格矩陣使用。
const BC22_DAILY_RI: &str = r"(?m)^root@t:.*# ";
const BC22_DAILY_RB: &str = r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$";

/// 列 25：RI／RB × `e+"abc"+P`，E=P → `D("abc")`、E 仍為 P。
/// 另保留出貨 prpl profile 的同形狀向量（025.03）。
fn bc22_daily_row_025_inline_stdout() {
    let prompt = "root@t:/# ";
    for (label, regex) in [("RI", BC22_DAILY_RI), ("RB", BC22_DAILY_RB)] {
        let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", regex);
        assert!(profile.contains(regex), "列 25 {label} profile 必須使用指定 regex");
        bc22_daily_assert_actor_vector(
            &profile,
            prompt.as_bytes(),
            false,
            false,
            None,
            "printf X",
            b"printf X\r\nabcroot@t:/# ",
            "abcroot@t:/# ",
            bc22_daily_expected(
                "done",
                "abc",
                false,
                None,
                None,
                None,
                Some(prompt),
                true,
                Some(Bc22ExpectedMeta::exact_literal_proven()),
            ),
        );
    }

    let prpl_prompt = "root@prplOS:~# ";
    let prpl_profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^root@prplOS:.*# ");
    bc22_daily_assert_actor_vector(
        &prpl_profile,
        prpl_prompt.as_bytes(),
        false,
        false,
        None,
        "printf X",
        b"printf X\r\nabcroot@prplOS:~# ",
        prpl_prompt,
        bc22_daily_expected(
            "done",
            "abc",
            false,
            None,
            None,
            None,
            Some(prpl_prompt),
            true,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
        ),
    );
}

/// 列 26：RI／RB × `e+"model\0"+P`，E=P → `D("model\0")`（NUL 原樣保留）、E 仍為 P。
/// 另保留出貨 Speedport profile 的同形狀向量（026.03），並重播保護測試 `i271_r1_shipped_prefix_profiles_preserve_inline_stdout_and_nul` 之 prplOS／Speedport 精確 META。
fn bc22_daily_row_026_nul_inline_stdout() {
    let prompt = "root@t:/# ";
    for (label, regex) in [("RI", BC22_DAILY_RI), ("RB", BC22_DAILY_RB)] {
        let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", regex);
        assert!(profile.contains(regex), "列 26 {label} profile 必須使用指定 regex");
        bc22_daily_assert_actor_vector(
            &profile,
            prompt.as_bytes(),
            false,
            false,
            None,
            "printf X",
            b"printf X\r\nmodel\0root@t:/# ",
            "model\0root@t:/# ",
            bc22_daily_expected(
                "done",
                "model\0",
                false,
                None,
                None,
                None,
                Some(prompt),
                true,
                Some(Bc22ExpectedMeta::exact_literal_proven()),
            ),
        );
    }

    let speedport_prompt = "root@Speedport Smart 4 Typ A:~# ";
    let speedport_profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
    );
    bc22_daily_assert_actor_vector(
        &speedport_profile,
        speedport_prompt.as_bytes(),
        false,
        false,
        None,
        "printf X",
        b"printf X\r\nmodel\0root@Speedport Smart 4 Typ A:~# ",
        speedport_prompt,
        bc22_daily_expected(
            "done",
            "model\0",
            false,
            None,
            None,
            None,
            Some(speedport_prompt),
            true,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
        ),
    );
    // 026.03 保護測試之 prplOS NUL 伴隨 META 驗證（不動保護測試本體）
    let prpl_prompt = "root@prplOS:~# ";
    let prpl_profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^root@prplOS:.*# ");
    bc22_daily_assert_actor_vector(
        &prpl_profile,
        prpl_prompt.as_bytes(),
        false,
        false,
        None,
        "printf X",
        b"printf X\r\nmodel\0root@prplOS:~# ",
        prpl_prompt,
        bc22_daily_expected(
            "done",
            "model\0",
            false,
            None,
            None,
            None,
            Some(prpl_prompt),
            true,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
        ),
    );
}

fn bc22_daily_row_031_exact_trimmed_output() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@prplOS:/# ");
    h.rx.clear();
    assert!(h.rx.prompt_evidence_literal_for_test().is_none());
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let command = "printf TRIMMED_TAIL";
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf TRIMMED_TAIL\n");
    let response = format!("{}TAIL\r\nroot@prplOS:/# ", "\r".repeat(131_200));
    let (accepted_rx, resume_accepted_tx) = pause_on_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.ends_with("root@prplOS:/# ") && snapshot.text.contains("TAIL")
    });
    h.inject_rx_reader_processed(response.as_bytes());
    let accepted = accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("保留 TAIL 與完整 prompt 的修剪後 RX 已接受分類");
    assert!(accepted.ends_with("TAIL\r\nroot@prplOS:/# "), "{accepted:?}");
    assert!(h.rx.snapshot_from(0).trimmed_before_from, "TX 後 RX 已跨越 from 修剪");
    h.clock.advance(Duration::from_millis(51));
    resume_accepted_tx
        .send(())
        .expect("釋放修剪後的完成候選");

    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("TAIL"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["regex_only", "rx_trimmed"], true, true)),
        &[command, "TAIL", "root@prplOS:/# "],
        "row 031 terminal",
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf TRIMMED_TAIL\n");
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(actual_rx, response.as_bytes());
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_row_044_trim_boundary_cases() {
    use sw_core::tx_writer::TxClass;

    let window_max = sw_core::resources::RX_WINDOW_MAX_CHARS;
    for post_tx_trim in [false, true] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.rx.clear();
        assert!(h.rx.prompt_evidence_literal_for_test().is_none());
        let window_start_after_clear = h.rx.snapshot_from(0).base;
        if !post_tx_trim {
            // 列 44：TX 之前的長前綴恰好填滿視窗；TX 之後的 RX 只擠掉這一行的行首。
            let pre_tx_prefix = format!("\r\nroot@t:/{}# ", "x".repeat(131_060));
            assert_eq!(pre_tx_prefix.chars().count(), window_max);
            h.inject_rx_reader_processed(pre_tx_prefix.as_bytes());
        }

        let (op_id_tx, op_id_rx) = bounded(1);
        h.tx_handle()
            .set_enqueue_hook_for_test(Some(Arc::new(move |class, op_id| {
                if class == TxClass::Command {
                    op_id_tx.send(op_id.0).expect("捕獲 row 44 command TX op id");
                }
            })));
        let command = "printf R3_TRIM";
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with(command, |request| request.timeout_s = 0.2);
        let op_id = op_id_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("command TX enqueue hook 已交付 op id");
        wait_tx(&h, b"printf R3_TRIM\n");
        let boundary = h
            .rx
            .command_tx_boundary(op_id)
            .expect("取得本命令原始 TX boundary");

        let (accepted_rx, resume_accepted_tx) =
            pause_on_snapshot_accepted(&h.rx, |snapshot| snapshot.text.ends_with("root@t:/different# "));
        let lost = "LOST\r\n";
        let response = if post_tx_trim {
            // 對照子例：TX 之後先到的 `LOST\r\n` 被修剪掉（from < window_start），修剪後的視窗
            // 恰好從命令樣式的一行開始。此時甲（TX 邊界 echo 假設）不成立，命令樣式內容必須保留。
            let head = format!("{command}\r\n");
            let tail = "OUT\r\nroot@t:/different# ";
            let filler = window_max - head.chars().count() - tail.chars().count();
            let retained = format!("{head}{}{tail}", "\r".repeat(filler));
            assert_eq!(retained.chars().count(), window_max);
            format!("{lost}{retained}")
        } else {
            format!("{command}\r\nOUT\r\nroot@t:/different# ")
        };
        h.inject_rx_reader_processed(response.as_bytes());
        let accepted = accepted_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("row 44 指定 RX 已通過 evaluator 接受檢查");
        assert!(accepted.ends_with("root@t:/different# "), "{accepted:?}");
        let snapshot = h.rx.snapshot_from(0);
        let window_start = snapshot.base;
        let from = boundary.rx_offset;
        if post_tx_trim {
            assert_eq!(
                window_start,
                from + lost.chars().count() as u64,
                "TX 後修剪：from={from} < window_start={window_start}"
            );
            assert!(
                snapshot.text.starts_with("printf R3_TRIM\r\n"),
                "修剪後的視窗必須仍以命令樣式的一行開頭，才能驗證不誤剝"
            );
        } else {
            assert_eq!(
                window_start,
                window_start_after_clear + response.chars().count() as u64,
                "TX 後的 RX 恰好把等長的 TX 前前綴擠出視窗"
            );
            assert!(
                window_start <= from,
                "只修剪 TX 前前綴：window_start={window_start} <= from={from}"
            );
            assert!(
                !snapshot.text.starts_with("\r\nroot@t:/"),
                "TX 前前綴所在行的行首必須確實被修剪掉"
            );
        }
        h.clock.advance(Duration::from_millis(51));
        resume_accepted_tx
            .send(())
            .expect("釋放 row 44 完成候選");

        let result = h.wait_done(&id);
        assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
        assert_eq!(
            result["stdout"],
            PyValue::from(if post_tx_trim { "printf R3_TRIM\nOUT" } else { "OUT" }),
            "post_tx_trim={post_tx_trim}: {result:?}"
        );
        assert_eq!(
            result["partial"],
            PyValue::Bool(post_tx_trim),
            "post_tx_trim={post_tx_trim}: {result:?}"
        );
        assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
        let expected_meta = if post_tx_trim {
            Bc22ExpectedMeta::regex_tail(&["regex_only", "unknown_origin", "rx_trimmed"], true, true)
        } else {
            Bc22ExpectedMeta::regex_tail(&["regex_only", "tx_boundary_echo_assumed"], true, false)
        };
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(expected_meta),
            &[command, "OUT", "root@t:/different# "],
            &format!("row 044 post_tx_trim={post_tx_trim} terminal"),
        );
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf R3_TRIM\n");
        assert_eq!(state_of(&h), "READY");
    }
}

#[test]
fn bc22_tx_boundary_echo_after_clear_does_not_learn() {
    bc22_daily_assert_actor_vector(
        SHELL_PROFILE,
        b"root@t:/# ",
        true,
        true,
        None,
        "printf X",
        b"printf X\r\nX\r\nroot@t:/# ",
        "root@t:/# ",
        bc22_daily_expected(
            "done",
            "X",
            false,
            None,
            None,
            None,
            None,
            true,
            Some(Bc22ExpectedMeta::regex_tail(
                &["regex_only", "tx_boundary_echo_assumed"],
                true,
                false,
            )),
        ),
    );
}

#[test]
fn bc22_noecho_command_equal_output_uses_echo_assumption() {
    // 【已知限制，不是已擋住】（r2f2d7 orch-decisions 第 2 點；審查 V051-f611abe-3 的 stdout 那一半）
    // peer 不回顯，而它的輸出第一行恰好等於命令文字、且從本命令的 TX 邊界開始。線路上這與真正的
    // 命令 echo 無法區分，甲（TX 邊界 echo 假設）會把這一行當成 echo 剝除，所以真正的輸出
    // `printf EQUAL` 會從 stdout 消失，結果仍是 done／partial=false。本測試斷言的是「採用假設後的
    // 精確輸出」，用來固定這個取捨；它不代表資料遺失已被擋下。此路徑不得學習 evidence（E=∅）。
    bc22_daily_assert_actor_vector(
        SHELL_PROFILE,
        b"root@t:/# ",
        true,
        true,
        None,
        "printf EQUAL",
        b"printf EQUAL\r\nroot@t:/# ",
        "root@t:/# ",
        bc22_daily_expected(
            "done",
            "",
            false,
            None,
            None,
            None,
            None,
            true,
            Some(Bc22ExpectedMeta::regex_tail(
                &["regex_only", "tx_boundary_echo_assumed"],
                true,
                false,
            )),
        ),
    );
}

/// r2f2d7 §1.2 的 evidence 污染形狀：真實的一行是 `noise`＋`root@fake:/# printf CROPPED`，但 `noise` 在 TX
/// 之前、沒有換行，clear 之後視窗從 TX 邊界開始。TX 之後收到的
/// `root@fake:/# printf CROPPED\r\n…root@fake:/# ` 看起來像「完整 prompt 前綴＋echo」而且尾端相等。
/// 斷言與 evidence、stdout 內容有關的部分，回傳 `command.get` 終態供呼叫端檢查 partial。
fn bc22_fake_prompt_prefix_after_clear_case() -> PyDict {
    use sw_core::tx_writer::TxClass;

    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^root@[^:]+:.*# ");
    let h = ActorRig::new(&profile).ready();
    h.inject_rx_reader_processed(b"\r\nnoise");
    h.rx.clear();
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    let (op_id_tx, op_id_rx) = bounded(1);
    h.tx_handle()
        .set_enqueue_hook_for_test(Some(Arc::new(move |class, op_id| {
            if class == TxClass::Command {
                op_id_tx.send(op_id.0).expect("fake prompt command op id");
            }
        })));
    let command = "printf CROPPED";
    let tx_count = h.wal_tx_payloads().len();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(|snapshot| snapshot.ends_with("OUT\r\nroot@fake:/# ")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    let op_id = op_id_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command TX enqueue hook 已交付 op id");
    wait_tx(&h, b"printf CROPPED\n");
    let boundary = h
        .rx
        .command_tx_boundary(op_id)
        .expect("取得 command TX boundary");
    assert_eq!(
        h.rx.snapshot_from(0).base,
        boundary.rx_offset,
        "clear 之後視窗起點等於 TX 邊界"
    );
    h.inject_rx_reader_processed(b"root@fake:/# printf CROPPED\r\nOUT\r\nroot@fake:/# ");
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("假 prompt 前綴與相等尾端已由 completion predicate 分類");
    bc22_assert_zero_decision_meta(&h, &id, "bc22_fake_prompt_prefix_after_clear_case pre-commit");
    if !matched {
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
    }
    resume_tx.send(()).expect("釋放假 prompt 前綴的分類結果");
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["regex_only", "unknown_origin"], true, true)),
        &[command, "OUT", "root@fake:/# "],
        "bc22_fake_prompt_prefix_after_clear_case terminal",
    );
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "視窗起點不是真實行首：`root@fake:/# ` 不得學成 evidence：{snapshot:?}"
    );
    assert_eq!(
        boundary.line_prefix_before_from,
        None,
        "clear 造成的窗頭不得冒充真實行首"
    );
    assert!(matched, "尾行從行首完整匹配 regex，依 heuristic 完成：{result:?}");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(
        result["stdout"],
        PyValue::from("root@fake:/# printf CROPPED\nOUT"),
        "命令不在 TX 邊界起點，甲不成立；命令樣式內容必須保留：{result:?}"
    );
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf CROPPED\n");
    assert_eq!(state_of(&h), "READY");
    result
}

/// 行首未知、命令樣式內容無法與 stdout 分離（甲不成立）時，成功結果必須 partial=true
/// （r2f2d7 不變式 21）。刺激與 `bc22_cropped_prompt_prefix_never_learns` 的子例一相同；evidence 與
/// stdout 內容由該測試斷言，這裡只負責 partial。
#[test]
fn bc22_unproven_command_like_content_after_clear_is_partial() {
    let result = bc22_fake_prompt_prefix_after_clear_case();
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
}

#[test]
fn bc22_cropped_prompt_prefix_never_learns() {
    use sw_core::tx_writer::TxClass;

    // 子例一：clear 造成的窗頭上有看似 prompt 的前綴，且尾端相等；不得學成 evidence。
    let _ = bc22_fake_prompt_prefix_after_clear_case();

    // 子例二：修剪造成的窗頭（TX 之前的長行把真實行首擠出視窗）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.rx.clear();
    let cropped_prompt = format!(
        "\r\nroot@fake:/# {}",
        "x".repeat(sw_core::resources::RX_WINDOW_MAX_CHARS + 128)
    );
    h.inject_rx_reader_processed(cropped_prompt.as_bytes());
    assert!(h.rx.snapshot_from(0).trimmed_before_from);
    let (op_id_tx, op_id_rx) = bounded(1);
    h.tx_handle()
        .set_enqueue_hook_for_test(Some(Arc::new(move |class, op_id| {
            if class == TxClass::Command {
                op_id_tx.send(op_id.0).expect("cropped prompt command op id");
            }
        })));
    let command = "printf CROPPED";
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    let op_id = op_id_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command TX enqueue hook 已交付 op id");
    wait_tx(&h, b"printf CROPPED\n");
    let boundary = h
        .rx
        .command_tx_boundary(op_id)
        .expect("取得 command TX boundary");
    assert_eq!(
        boundary.line_prefix_before_from,
        None,
        "修剪造成的假窗頭不得冒充完整 prompt 前綴"
    );
    let (accepted_rx, resume_accepted_tx) =
        pause_on_snapshot_accepted(&h.rx, |snapshot| snapshot.text.ends_with("root@t:/# "));
    h.inject_rx_reader_processed(b"printf CROPPED\r\nOUT\r\nroot@t:/# ");
    let accepted = accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("cropped prefix 後的新完整 prompt 已接受分類");
    assert!(accepted.ends_with("root@t:/# "), "{accepted:?}");
    resume_accepted_tx.send(()).expect("釋放 cropped prefix 候選");
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("OUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(
            &["regex_only", "tx_boundary_echo_assumed"],
            true,
            false,
        )),
        &[command, "OUT", "root@t:/# "],
        "bc22_cropped_prompt_prefix_never_learns subcase2 terminal",
    );
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf CROPPED\n");
}

#[test]
fn bc22_human_half_line_survives_rx_clear() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("bc22-human-half-line-clear");
    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"e");
    wait_tx(&h, b"e");
    assert!(h.rx.snapshot_from(0).human_tx_state.raw_line_open);
    h.rx.clear();
    assert!(h.rx.snapshot_from(0).human_tx_state.raw_line_open);

    let command = "cho AGENT";
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"cho AGENT\n");
    let (evaluated_rx, resume_evaluation_tx) = pause_on_snapshot_evaluated(&h.rx, |snapshot| {
        snapshot.text.contains("echo AGENT") && snapshot.text.ends_with("root@t:/# ")
    });
    h.inject_rx_reader_processed(b"root@t:/# echo AGENT\r\nAGENT\r\nroot@t:/# ");
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("raw 半行後的 human prompt 與候選 RX 已分類");
    assert!(evaluated.contains("echo AGENT") && evaluated.ends_with("root@t:/# "));
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "bc22_human_half_line_survives_rx_clear running");
    h.clock.advance(Duration::from_millis(201));
    resume_evaluation_tx
        .send(())
        .expect("釋放 raw 半行候選的 timeout snapshot");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "bc22_human_half_line_survives_rx_clear terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(
        result["stdout"],
        PyValue::from("root@t:/# echo AGENT\nAGENT\nroot@t:/# "),
        "{result:?}"
    );
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo AGENT\n");
    assert_eq!(state_of(&h), "READY");
}

#[test]
fn bc22_tx_boundary_echo_rejects_human_contexts() {
    use sw_core::uart_bridge::HumanInFlightGuard;

    for context in ["pending", "submit-in-flight", "in-flight", "raw-half-line", "window"] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.rx.clear();
        let mut held_in_flight: Option<HumanInFlightGuard> = match context {
            "pending" => {
                h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock);
                None
            }
            "submit-in-flight" => {
                h.rx.set_tx_submit_pending_for_test(true);
                None
            }
            "in-flight" => Some(h.rx.begin_human_tx_effect()),
            "raw-half-line" => {
                h.rx.record_human_tx_for_test(b"e", &*h.clock);
                None
            }
            "window" => None,
            other => panic!("未知 human context：{other}"),
        };
        let command = "printf X";
        let tx_count = h.wal_tx_payloads().len();
        let wait_entered_rx = if context == "submit-in-flight" {
            let (wait_entered_tx, wait_entered_rx) = bounded(1);
            h.rx
                .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
                    wait_entered_tx.send(()).expect("submit-in-flight completion wait 已建立");
                })));
            Some(wait_entered_rx)
        } else {
            None
        };
        let id = h.submit_with(command, |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf X\n");
        if context == "window" {
            h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock);
        }
        if context == "submit-in-flight" {
            wait_entered_rx
                .expect("submit-in-flight wait receiver")
                .recv_timeout(Duration::from_secs(5))
                .expect("completion waiter 已進入 submit-pending 狀態");
        }
        let (evaluated_rx, resume_evaluation_tx) =
            pause_on_snapshot_evaluated(&h.rx, |snapshot| snapshot.text.ends_with("root@t:/# "));
        h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/# ");
        if context == "submit-in-flight" {
            h.rx
                .record_human_tx_for_test(b"echo HUMAN_SUBMIT\n", &*h.clock);
            h.rx.set_tx_submit_pending_for_test(false);
        }
        let evaluated = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("{context}: command RX 已由 evaluator 判定"));
        assert!(evaluated.ends_with("root@t:/# "), "{context}: {evaluated:?}");
        assert_eq!(
            h.command_get(&id)["status"],
            PyValue::from("running"),
            "{context}: human 訊號否決甲的剝除假設"
        );
        bc22_assert_zero_decision_meta(
            &h,
            &id,
            &format!("bc22_tx_boundary_echo_rejects_human_contexts ({context}) running"),
        );
        resume_evaluation_tx
            .send(())
            .expect("釋放 human context 候選");
        h.advance(Duration::from_millis(201));
        let result = h.wait_done(&id);
        bc22_assert_zero_decision_meta(
            &h,
            &id,
            &format!("bc22_tx_boundary_echo_rejects_human_contexts ({context}) terminal"),
        );
        assert_eq!(result["status"], PyValue::from("error"), "{context}: {result:?}");
        assert_eq!(
            result["stdout"],
            PyValue::from("printf X\nX\nroot@t:/# "),
            "{context}: {result:?}"
        );
        assert_eq!(result["partial"], PyValue::Bool(true), "{context}: {result:?}");
        assert_eq!(
            result["error_code"],
            PyValue::from("PROMPT_TIMEOUT"),
            "{context}: {result:?}"
        );
        assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{context}: {result:?}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n", "{context}");
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "{context}");
        drop(held_in_flight.take());
    }
}

#[test]
fn bc22_echo_trim_before_at_after_tx_boundary() {
    use sw_core::tx_writer::TxClass;

    let window_max = sw_core::resources::RX_WINDOW_MAX_CHARS;
    for boundary_case in ["before", "at", "after"] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.rx.clear();
        if boundary_case == "before" {
            h.inject_rx_reader_processed("x".repeat(window_max + 128).as_bytes());
        } else if boundary_case == "after" {
            h.inject_rx_reader_processed("x".repeat(window_max).as_bytes());
        }
        let (op_id_tx, op_id_rx) = bounded(1);
        h.tx_handle()
            .set_enqueue_hook_for_test(Some(Arc::new(move |class, op_id| {
                if class == TxClass::Command {
                    op_id_tx.send(op_id.0).expect("trim matrix command op id");
                }
            })));
        let command = "printf X";
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with(command, |request| request.timeout_s = 0.2);
        let op_id = op_id_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("trim matrix command enqueue 已送出 op id");
        wait_tx(&h, b"printf X\n");
        let boundary = h
            .rx
            .command_tx_boundary(op_id)
            .expect("trim matrix command TX boundary");
        let response = if boundary_case == "after" {
            format!(
                "{command}\r\n{}\r\nX\r\nroot@t:/# ",
                "\r".repeat(window_max + 64)
            )
        } else {
            format!("{command}\r\nX\r\nroot@t:/# ")
        };
        let (accepted_rx, resume_accepted_tx) =
            pause_on_snapshot_accepted(&h.rx, |snapshot| snapshot.text.ends_with("root@t:/# "));
        h.inject_rx_reader_processed(response.as_bytes());
        let accepted = accepted_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("trim matrix command response 已接受分類");
        assert!(accepted.ends_with("root@t:/# "), "{boundary_case}: {accepted:?}");
        let snapshot = h.rx.snapshot_from(0);
        let expected_stdout = if boundary_case == "after" { "X" } else { "X" };
        match boundary_case {
            "before" => assert!(snapshot.base < boundary.rx_offset),
            "at" => assert_eq!(snapshot.base, boundary.rx_offset),
            "after" => assert!(snapshot.base > boundary.rx_offset),
            _ => unreachable!(),
        }
        h.clock.advance(Duration::from_millis(51));
        resume_accepted_tx
            .send(())
            .expect("釋放 trim matrix 完成候選");
        let result = h.wait_done(&id);
        assert_eq!(result["status"], PyValue::from("done"), "{boundary_case}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{boundary_case}: {result:?}");
        assert_eq!(
            result["partial"],
            PyValue::Bool(boundary_case == "after"),
            "{boundary_case}: {result:?}"
        );
        assert_eq!(result["error_code"], PyValue::Null, "{boundary_case}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{boundary_case}: {result:?}");
        let expected_meta = if boundary_case == "after" {
            Bc22ExpectedMeta::regex_tail(&["regex_only", "rx_trimmed"], true, true)
        } else {
            Bc22ExpectedMeta::regex_tail(&["regex_only", "tx_boundary_echo_assumed"], true, false)
        };
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(expected_meta),
            &[command, "root@t:/# "],
            &format!("bc22_echo_trim_before_at_after_tx_boundary ({boundary_case}) terminal"),
        );
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "{boundary_case}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n", "{boundary_case}");
    }
}

#[test]
fn bc22_cleaning_does_not_create_tx_boundary_echo() {
    bc22_daily_assert_actor_vector(
        SHELL_PROFILE,
        b"root@t:/# ",
        true,
        true,
        None,
        "printf CLEAN",
        b"\x1b[31mprintf CLEAN\r\nX\r\nroot@t:/# ",
        "root@t:/# ",
        bc22_daily_expected(
            "done",
            "printf CLEAN\nX",
            true,
            None,
            None,
            None,
            None,
            true,
            Some(Bc22ExpectedMeta::regex_tail(
                &["regex_only", "unknown_origin"],
                true,
                true,
            )),
        ),
    );
}

#[test]
fn bc22_interrupted_echo_is_not_reassembled() {
    bc22_daily_assert_actor_vector(
        SHELL_PROFILE,
        b"root@t:/# ",
        false,
        false,
        None,
        "printf INTERRUPTED",
        b"printf INTER\r\nASYNC\r\nRUPTED\r\nX\r\nroot@t:/# ",
        "root@t:/# ",
        // 編排者裁決 NR-8：echo 被打斷、片段全數保留時，echo 與 stdout 無法分離，partial=true。
        bc22_daily_expected(
            "done",
            "printf INTER\nASYNC\nRUPTED\nX",
            true,
            None,
            None,
            None,
            Some("root@t:/# "),
            true,
            Some(Bc22ExpectedMeta::exact_literal(&["unknown_origin"], true)),
        ),
    );
}

fn bc22_daily_assert_background_capture(
    h: &ActorRig,
    cmd_id: &str,
    rx_watermark: (u64, u64),
    expected_capture: &str,
    label: &str,
) {
    h.wait_for(
        &format!("{label}: actor 已分派指定 RX watermark 到 background capture"),
        |rig| {
            rig.actor_probe()
                .last_rx_dispatched()
                .is_some_and(|dispatched| dispatched >= rx_watermark)
        },
    );
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: cmd_id.to_string(),
        from_chunk: 0,
        limit: 20,
    });
    assert_eq!(
        tail["status"],
        PyValue::from("active"),
        "{label}: background capture 仍為 active：{tail:?}"
    );
    let capture = i309_tail_text(&tail);
    assert_eq!(
        capture, expected_capture,
        "{label}: background capture 必須保留送出後收到的整段清理 RX"
    );
}

fn bc22_daily_run_command_step_in_mode(
    h: &ActorRig,
    command: &str,
    response: &[u8],
    background: bool,
    expected_meta: Option<Bc22ExpectedMeta<'_>>,
) -> (bool, PyDict, String, (u64, u64)) {
    let marker = String::from_utf8_lossy(response).into_owned();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(move |snapshot| snapshot.ends_with(&marker)),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    let id = h.submit_with(command, |request| {
        request.timeout_s = 0.2;
        if background {
            request.mode = "background".into();
        }
    });
    wait_tx(h, format!("{command}\n").as_bytes());
    h.inject_rx_reader_processed(response);
    let rx_watermark = h.rx.watermark();
    let (matched, _snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("指定 RX 已由 completion predicate 分類");
    bc22_assert_zero_decision_meta(h, &id, "bc22_daily_run_command_step running/pre-commit");
    if !matched {
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
    }
    resume_tx.send(()).expect("釋放已分類的 snapshot");
    let result = h.wait_done(&id);
    let mut forbidden = Vec::new();
    if command.len() >= 5 {
        forbidden.push(command);
    }
    if let Some(fields) = bc22_assert_cmd_decision_meta(
        h,
        &id,
        expected_meta,
        &forbidden,
        &format!("bc22_daily_run_command_step command={command}"),
    ) {
        assert_eq!(
            bc22_reconstruct_rx_from_rows(
                &h.wal_all_rows(),
                "COM0",
                fields.wal_after_seq,
                fields.wal_through_seq
            ),
            response,
            "bc22_daily_run_command_step command={command}: (wal_after_seq, wal_through_seq] 必須逐 byte 還原 RX"
        );
    }
    (matched, result, id, rx_watermark)
}

/// 送出一筆 0.2 s 期限的命令並注入指定 RX；等 completion predicate 分類「以該 RX 結尾」的 snapshot。
/// 被否決時推進 FakeClock 到期限讓命令走到終態。回傳 `(是否分類為完成, command.get 終態)`。
fn bc22_daily_run_command_step(
    h: &ActorRig,
    command: &str,
    response: &[u8],
    expected_meta: Option<Bc22ExpectedMeta<'_>>,
) -> (bool, PyDict) {
    let (matched, result, _, _) =
        bc22_daily_run_command_step_in_mode(h, command, response, false, expected_meta);
    (matched, result)
}

fn bc22_daily_assert_done_tuple(label: &str, matched: bool, result: &PyDict, stdout: &str) {
    assert!(matched, "{label}: 應分類為完成：{result:?}");
    assert_eq!(result["status"], PyValue::from("done"), "{label}: {result:?}");
    assert_eq!(result["stdout"], PyValue::from(stdout), "{label}: {result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{label}: {result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{label}: {result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{label}: {result:?}");
}

/// 列 35：命令的輸出本身就是 `P`（沒有換行），真正的 prompt 尚未到。RX=`e+P` 先被提交為 `D("")`；
/// 之後才到的真 prompt 不回填已提交的結果，E 仍為 P。
fn bc22_daily_row_035_prompt_shaped_output_commits_first() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (matched, terminal) = bc22_daily_run_command_step(
        &h,
        "printf X",
        b"printf X\r\nroot@t:/# ",
        Some(Bc22ExpectedMeta::exact_literal_proven()),
    );
    bc22_daily_assert_done_tuple("row 35", matched, &terminal, "");
    let id = terminal["cmd_id"].as_str().expect("cmd_id").to_string();
    let meta_before = bc22_decision_meta_records_for_cmd(&h, &id);
    assert_eq!(meta_before.len(), 1);

    h.inject_rx_reader_processed(b"root@t:/# ");
    assert_eq!(
        bc22_decision_meta_records_for_cmd(&h, &id),
        meta_before,
        "後到真 prompt 不得新增或擴張已提交 META"
    );
    assert_eq!(
        h.command_get(&id),
        terminal,
        "已提交的結果不得被後到的真 prompt 回填"
    );
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n");
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(actual_rx, b"printf X\r\nroot@t:/# root@t:/# ");
    assert_eq!(state_of(&h), "READY");
}

/// 列 114：RB、前=`BCM>`。`sh` 之後 prompt 變成 `root@t:/# `：當筆 `D("")`，E 不因 heuristic 更新；
/// 下一筆命令的真實前綴與尾 prompt 互證後才更新 E。line 與 background 兩種模式均驗。
fn bc22_daily_row_114_mode_change_then_next_echo_relearns() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", BC22_DAILY_RB);
    for background in [false, true] {
        let mode_label = if background { "background" } else { "line" };
        let h = if background {
            ActorRig::new_with_hub(&profile).ready_with_prompt(b"BCM>")
        } else {
            ActorRig::new(&profile).ready_with_prompt(b"BCM>")
        };
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("BCM>"),
            "row 114 ({mode_label})"
        );
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();

        let (matched, result, id, rx_watermark) = bc22_daily_run_command_step_in_mode(
            &h,
            "sh",
            b"sh\r\nroot@t:/# ",
            background,
            Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
        );
        bc22_daily_assert_done_tuple(&format!("row 114 sh ({mode_label})"), matched, &result, "");
        if background {
            assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
            bc22_daily_assert_background_capture(
                &h,
                &id,
                rx_watermark,
                "sh\nroot@t:/# ",
                "row 114 sh background",
            );
        }
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("BCM>"),
            "模式切換當筆由 heuristic 完成，不得更新 evidence（{mode_label}）"
        );

        let (matched, result, id, rx_watermark) = bc22_daily_run_command_step_in_mode(
            &h,
            "true",
            b"true\r\nroot@t:/# ",
            background,
            Some(Bc22ExpectedMeta::mutual_echo_proven()),
        );
        bc22_daily_assert_done_tuple(&format!("row 114 下一筆 ({mode_label})"), matched, &result, "");
        if background {
            assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
            bc22_daily_assert_background_capture(
                &h,
                &id,
                rx_watermark,
                "true\nroot@t:/# ",
                "row 114 true background",
            );
        }
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "下一筆的完整前綴與尾 prompt 互證後才更新 evidence（{mode_label}）"
        );
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"sh\ntrue\n");
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(actual_rx, b"sh\r\nroot@t:/# true\r\nroot@t:/# ");
        assert_eq!(state_of(&h), "READY");
    }
}

/// 列 51：命令 echo 之後的命令樣式輸出行（設計三個子例，全部經由 ActorRig 的正式命令路徑）。
/// 送出前線上為 P、E=P，命令 echo 的行首有真實來源；第二份相同的行只依既有的狹義相容規則處理：
/// 後面還有輸出才視為重複 echo，否則是合法 stdout。
fn bc22_daily_row_051_command_like_output_after_echo() {
    for (label, response, stdout) in [
        (
            "051.01 唯一一行輸出恰等於命令",
            "printf X\r\nprintf X\r\nroot@t:/# ",
            "printf X",
        ),
        (
            "051.02 輸出行內含命令文字",
            "printf X\r\ndiagnostic: printf X\r\nnext\r\nroot@t:/# ",
            "diagnostic: printf X\nnext",
        ),
        (
            "051.03 重複 echo 後還有輸出",
            "printf X\r\nprintf X\r\nnext\r\nroot@t:/# ",
            "next",
        ),
    ] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "{label}"
        );
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let (matched, result) = bc22_daily_run_command_step(
            &h,
            "printf X",
            response.as_bytes(),
            Some(Bc22ExpectedMeta::exact_literal_proven()),
        );
        bc22_daily_assert_done_tuple(label, matched, &result, stdout);
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "{label}"
        );
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n", "{label}");
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(actual_rx, response.as_bytes(), "{label}");
        assert_eq!(state_of(&h), "READY", "{label}");
    }
}

fn bc22_daily_expected_recovered(
    stdout: &'static str,
    evidence: Option<&'static str>,
) -> Bc22DailyExpected<'static> {
    Bc22DailyExpected {
        rescue: b"\x03",
        ..bc22_daily_expected(
            "done",
            stdout,
            true,
            None,
            Some("CTRL_C"),
            Some("PROMPT_TIMEOUT_RECOVERED"),
            evidence,
            false,
            None,
        )
    }
}

/// 列 06：RP、無 human。TX 之後先到的是舊 prompt `A` 與換行，然後才是自身 echo 與輸出，沒有尾 prompt；
/// 前面的 `A` 不得完成命令，逾時後以 Ctrl-C 救回。
fn bc22_daily_row_006_prompt_before_echo_without_tail_prompt() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    bc22_daily_assert_actor_vector(
        &profile,
        b"root@prplOS:/# ",
        false,
        false,
        None,
        "printf X",
        b"root@prplOS:/# \r\nprintf X\r\nX\r\n",
        "\r\nX\r\n",
        bc22_daily_expected_recovered("root@prplOS:/# \nprintf X\nX\n^C", None),
    );
}

/// 列 11 的基本向量（不含 NUL）：Speedport、E=S；`e+S+"diagnostic"+S` → `D(S+"diagnostic")`。
fn bc22_daily_row_011_known_suffix_basic_vector() {
    let prompt = "root@Speedport Smart 4 Typ A:~# ";
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
    );
    bc22_daily_assert_actor_vector(
        &profile,
        prompt.as_bytes(),
        false,
        false,
        None,
        "printf X",
        b"printf X\r\nroot@Speedport Smart 4 Typ A:~# diagnosticroot@Speedport Smart 4 Typ A:~# ",
        "diagnosticroot@Speedport Smart 4 Typ A:~# ",
        bc22_daily_expected(
            "done",
            "root@Speedport Smart 4 Typ A:~# diagnostic",
            false,
            None,
            None,
            None,
            Some(prompt),
            true,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
        ),
    );
}

/// 列 15、17：RG、E=P；文字箭頭尾行（一次到齊）不得完成，候選持續到期限 → U、零救援。
fn bc22_daily_row_015_017_arrow_tail_times_out(row: u16) {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*[>#][ \t]*");
    let (response, stdout): (&[u8], &'static str) = match row {
        15 => (b"printf X\r\nDevice.DNS.X => ", "Device.DNS.X => "),
        17 => (b"printf X\r\nDevice.DNS.X => 8", "Device.DNS.X => 8"),
        _ => panic!("未支援的箭頭逾時列：{row}"),
    };
    bc22_daily_assert_actor_vector(
        &profile,
        b"root@t:/# ",
        false,
        false,
        None,
        "printf X",
        response,
        stdout,
        bc22_daily_expected(
            "error",
            stdout,
            true,
            Some("PROMPT_TIMEOUT"),
            Some("NONE"),
            None,
            Some("root@t:/# "),
            false,
            None,
        ),
    );
}

/// 列 16：同列 15，之後才補 `8`，仍不補 prompt → `U("Device.DNS.X => 8")`、零救援。
fn bc22_daily_row_016_split_arrow_value_times_out() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*[>#][ \t]*");
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let id = h.submit_with("printf X", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf X\n");

    let (first_rx, first_resume) = bc22_daily_wait_for_snapshot_suffix(&h, "Device.DNS.X => ");
    h.inject_rx_reader_processed(b"printf X\r\nDevice.DNS.X => ");
    let (first_matched, first_snapshot) = first_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("箭頭尾行已由 completion predicate 分類");
    first_resume.send(()).expect("釋放箭頭尾行的分類");
    assert!(!first_matched, "文字箭頭尾行不得完成：{first_snapshot:?}");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "row 016 running");

    let (second_rx, second_resume) = bc22_daily_wait_for_snapshot_suffix(&h, "Device.DNS.X => 8");
    h.inject_rx_reader_processed(b"8");
    let (second_matched, second_snapshot) = second_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("補入箭頭值後已重新分類");
    h.clock.advance(Duration::from_millis(201));
    h.send_control(ControlEvent::Tick);
    second_resume.send(()).expect("釋放補入箭頭值後的分類");

    let result = h.wait_done(&id);
    assert!(!second_matched, "補入箭頭值後仍不得完成：{second_snapshot:?}");
    bc22_assert_zero_decision_meta(&h, &id, "row 016 terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("Device.DNS.X => 8"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n");
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(actual_rx, b"printf X\r\nDevice.DNS.X => 8");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    assert_eq!(state_of(&h), "READY");
}

/// 列 23：完整 router regex，E=該 prompt；`e+x+prompt` 與無 echo 的 `n+x+prompt` 都是 `D("X")`、E 不變。
fn bc22_daily_row_023_router_arrow_exact_vectors() {
    for (regex, prompt) in [
        (r"(?m)^router =>[ \t]*$", "router => "),
        (r"(?m)^router=>[ \t]*$", "router=> "),
    ] {
        let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", regex);
        for echo in [true, false] {
            let response = if echo {
                format!("printf X\r\nX\r\n{prompt}")
            } else {
                format!("\r\nX\r\n{prompt}")
            };
            let marker = format!("X\r\n{prompt}");
            let h_expected = Bc22DailyExpected {
                status: "done",
                stdout: "X",
                partial: false,
                error_code: None,
                recovery_action: None,
                result_tail_error: None,
                evidence: Some(prompt),
                matched: true,
                rescue: b"",
                meta: Some(Bc22ExpectedMeta::exact_literal_proven()),
            };
            bc22_daily_assert_actor_vector(
                &profile,
                prompt.as_bytes(),
                false,
                false,
                None,
                "printf X",
                response.as_bytes(),
                &marker,
                h_expected,
            );
        }
    }
}

/// 列 32 的精確向量：RI、明設 `[CTRL_C]`；`e+"no candidate\r\n"`，Ctrl-C 回 `^C\r\nP` → `R("no candidate\n^C")`。
fn bc22_daily_row_032_no_candidate_exact_vector() {
    let profile = SHELL_PROFILE.replace(
        "timeout_s: 2.0",
        "timeout_s: 2.0\n    timeout_recovery_keys: [CTRL_C]",
    );
    bc22_daily_assert_actor_vector(
        &profile,
        b"root@t:/# ",
        false,
        false,
        None,
        "printf X",
        b"printf X\r\nno candidate\r\n",
        "no candidate\r\n",
        bc22_daily_expected_recovered("no candidate\n^C", Some("root@t:/# ")),
    );
}

/// 列 39 的後半：clear 後第一筆 `D("")`、E=∅；之後收到真實換行與完整新前綴，下一筆可信互證仍可學 E。
fn bc22_daily_row_039_clear_then_next_echo_relearns() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", BC22_DAILY_RB);
    let h = ActorRig::new(&profile).ready();
    h.rx.clear();
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    let tx_count = h.wal_tx_payloads().len();

    let (matched, result) = bc22_daily_run_command_step(
        &h,
        "printf before",
        b"printf before\r\nbefore root@t:/# ",
        Some(Bc22ExpectedMeta::regex_tail(
            &["regex_only", "tx_boundary_echo_assumed"],
            true,
            false,
        )),
    );
    bc22_daily_assert_done_tuple("row 39 首筆", matched, &result, "");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "clear 後失去行首來源的那一段不得學習"
    );

    h.inject_rx_reader_processed(b"\r\n");
    let (matched, result) = bc22_daily_run_command_step(
        &h,
        "printf after",
        b"root@t:/# printf after\r\nafter\r\nroot@t:/# ",
        Some(Bc22ExpectedMeta::mutual_echo_proven()),
    );
    bc22_daily_assert_done_tuple("row 39 下一筆", matched, &result, "after");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# "),
        "收到真實換行與完整新前綴後可以重新互證學習"
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf before\nprintf after\n");
    assert_eq!(state_of(&h), "READY");
}

/// 列 98→99 的自然序列：RT，先 `cd /new`（列 98），接著 `pwd`（列 99）。列 99 的「前=Q」在實際使用中
/// 就是上一筆留下的尾 prompt，行首有真實來源、也沒有被 evidence 重設擋住。設計 §3.10 與列 99 固定
/// 結果為 `DP("/new\n"+Q)`、E=∅：符號 regex 不擴張 evidence 來源，不得由 echo 前綴互證學到 E。
/// （`bc22_daily_row_099` 以 `clear_prompt_evidence_for_test` 取得 E=∅，那個掛鉤同時讓前綴失去學習
/// 資格，測不到這條路徑。）
#[test]
fn bc22_daily_row_098_099_natural_sequence() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
    let h = ActorRig::new(&profile).ready();
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    let tx_count = h.wal_tx_payloads().len();

    let (matched, result) = bc22_daily_run_command_step(
        &h,
        "cd /new",
        b"cd /new\r\nroot@t:/new# ",
        Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true)),
    );
    assert!(matched, "列 98：{result:?}");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("root@t:/new# "), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "列 98：E=∅");

    let (matched, result) = bc22_daily_run_command_step(
        &h,
        "pwd",
        b"pwd\r\n/new\r\nroot@t:/new# ",
        Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true)),
    );
    assert!(matched, "列 99：{result:?}");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(
        result["stdout"],
        PyValue::from("/new\nroot@t:/new# "),
        "列 99：符號 regex 的尾行保留在 stdout：{result:?}"
    );
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "列 99：符號 regex 不得由 echo 前綴互證學到 evidence"
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"cd /new\npwd\n");
    assert_eq!(state_of(&h), "READY");
}

/// silence 逾時的「另一種順序」：RX 在第一個 silence chunk 的 RX 基準**之後**才到。
/// `settle_auto_replies_before_tx_report` 固定的是「自動回覆先於基準」那一種（只需一個 chunk）；這裡以
/// 明確事件重現相反的順序：第一個 chunk 到期時因期間有 RX 而不作逾時決策、重新起算一個 chunk，
/// 第二個 chunk 到期才決策。human pending 使結果為 U、零救援。
#[test]
fn bc22_silence_chunk_restarts_when_rx_arrives_after_baseline() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock);
    let (entered_tx, entered_rx) = bounded(1);
    let (release_entered_tx, release_entered_rx) = bounded::<()>(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            entered_tx
                .send(())
                .expect("第一個 silence chunk 的基準已取、waiter 尚未開始等待");
            let _ = release_entered_rx.recv();
        })));
    let (decision_tx, decision_rx) = bounded(1);
    h.rx
        .set_human_timeout_decision_hook_for_test(Some(Arc::new(move || {
            decision_tx.send(()).expect("human timeout 決策事件");
        })));
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf X", |request| {
        request.timeout_s = 2.0;
        request.expected_duration_s = Some(120.0);
    });
    wait_tx(&h, b"printf X\n");
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command 已進入第一個 silence chunk");
    // RX 落在第一個 chunk 的基準之後。
    h.inject_rx_reader_processed(b"printf X\r\npartial output\r\n");
    release_entered_tx
        .send(())
        .expect("釋放第一個 silence chunk 的 waiter");
    // 第一個掛鉤返回後才裝第二個；它在 OpRunner 重新進入 snapshot wait（第二個 chunk）時觸發。
    let (reentered_tx, reentered_rx) = bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            reentered_tx.send(()).expect("第二個 silence chunk 已建立");
        })));

    h.clock.advance(Duration::from_millis(2_001));
    h.send_control(ControlEvent::Tick);
    reentered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第一個 chunk 到期時因期間有 RX 而重新起算");
    assert!(
        decision_rx.try_recv().is_err(),
        "第一個 chunk 到期不得直接作出逾時決策"
    );
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "bc22_silence_chunk_restarts running");

    h.clock.advance(Duration::from_millis(2_001));
    h.send_control(ControlEvent::Tick);
    decision_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第二個 chunk 到期且期間沒有 RX 才作出逾時決策");
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "bc22_silence_chunk_restarts terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("printf X\npartial output"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n");
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_new_vector(row: u16) {
    // 設計 §3.8 表後：列 111～145 中非生命週期專屬的完成向量要再跑一次 background。
    let also_background = matches!(
        row,
        111 | 112 | 113 | 115 | 117 | 118 | 119 | 120 | 121 | 122 | 125 | 126 | 128
    );
    macro_rules! run {
        ($regex:expr, $prompt:expr, $clear:expr, $prefix:expr, $command:expr, $response:expr, $marker:expr, $expected:expr) => {{
            let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", $regex);
            bc22_daily_assert_actor_vector(
                &profile,
                $prompt,
                $clear,
                matches!(row, 36 | 39 | 132),
                $prefix,
                $command,
                $response,
                $marker,
                $expected,
            );
            if also_background {
                bc22_daily_assert_actor_vector_in_mode(
                    &profile,
                    $prompt,
                    $clear,
                    false,
                    $prefix,
                    $command,
                    $response,
                    $marker,
                    $expected,
                    true,
                );
            }
        }};
    }

    match row {
        5 => run!(
            "root@prplOS", b"root@prplOS:/# ", true, None,
            "printf X", b"\r\nX\r\noutput root@prplOS:/# ", "root@prplOS:/# ",
            bc22_daily_expected(
                "done", "X\noutput root@prplOS:/# ", true,
                None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["inline_match"], false, true))
            )
        ),
        7 => run!(
            r"(?m)[>#]\s*$", b"root@t:/# ", true, None,
            "printf X", b"printf X\r\nabc# ", "abc# ",
            bc22_daily_expected(
                "done", "abc# ", true, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true))
            )
        ),
        8 => run!(
            r"(?m)[>#]\s*$", b"root@t:/# ", true, None,
            "printf X", b"printf X\r\nabc # ", "abc # ",
            bc22_daily_expected(
                "done", "abc # ", true, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true))
            )
        ),
        92 => run!(
            "root@prplOS", b"root@prplOS:/# ", true, None,
            "cd /new", b"cd /new\r\nroot@prplOS:/new# ", "root@prplOS:/new# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        93 => run!(
            "root@prplOS", b"root@prplOS:/new# ", true, None,
            "pwd", b"pwd\r\n/new\r\nroot@prplOS:/new# ", "root@prplOS:/new# ",
            bc22_daily_expected(
                "done", "/new", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false))
            )
        ),
        94 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", false, None,
            "cd /new", b"cd /new\r\nroot@t:/new# ", "root@t:/new# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        36 => run!(
            "root@prplOS", b"root@prplOS:/# ", true, None,
            "printf X", b"printf X\r\nX\r\nroot@prplOS", "root@prplOS",
            bc22_daily_expected(
                "error", "X\nroot@prplOS", true,
                Some("PROMPT_TIMEOUT"), Some("NONE"), None, None, false,
                None
            )
        ),
        96 => run!(
            r"(?m)^(?:~|/[^\s#]*) # $", b"~ # ", true, None,
            "cd /tmp", b"cd /tmp\r\n/tmp # ", "/tmp # ",
            bc22_daily_expected(
                "done", "", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        95 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", false, Some(b"\r\nroot@t:/new# "),
            "pwd", b"pwd\r\n/new\r\nroot@t:/new# ", "root@t:/new# ",
            bc22_daily_expected(
                "done", "/new", false, None, None, None, Some("root@t:/new# "), true,
                Some(Bc22ExpectedMeta::mutual_echo_proven())
            )
        ),
        38 => run!(
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$", b"root@t:/# ", false, None,
            "printf UNKNOWN", b"printf UNKNOWN\r\nUNKNOWNroot@new:/# ", "UNKNOWNroot@new:/# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        39 => run!(
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$", b"root@t:/# ", true, None,
            "printf before", b"printf before\r\nbefore root@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(
                    &["regex_only", "tx_boundary_echo_assumed"],
                    true,
                    false
                ))
            )
        ),
        // 列 42：沿用既有 fixture 的「連續前綴」刺激——TX 後 RX 先接續兩個 prompt，再是命令 echo。
        42 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", false, None,
            "printf R3_CONTIGUOUS",
            b"root@t:/# root@t:/new# printf R3_CONTIGUOUS\r\nOUT\r\nroot@t:/new# ",
            "OUT\r\nroot@t:/new# ",
            bc22_daily_expected(
                "done", "OUT", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        43 => {
            // 列 43：前線上＝真實換行後的 `root@t:/`＋`x×2000`＋`# `（與既有 fixture 相同：clear 後注入），E=∅。
            let line_prefix = format!("\r\nroot@t:/{}# ", "x".repeat(2_000));
            let profile = SHELL_PROFILE.to_string();
            bc22_daily_assert_actor_vector(
                &profile,
                b"root@t:/# ",
                true,
                true,
                Some(line_prefix.as_bytes()),
                "printf R3_LONG",
                b"printf R3_LONG\r\nOUT\r\nroot@t:/different# ",
                "root@t:/different# ",
                bc22_daily_expected(
                    "done", "OUT", false, None, None, None, None, true,
                    Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
                ),
            );
        }
        21 => run!(
            r"(?m)^.*[>#][ \t]*", b"root@t:/# ", false, None,
            "printf CWD_ARROW", b"printf CWD_ARROW\r\nroot@prplOS:/tmp/a=>b# ", "root@prplOS:/tmp/a=>b# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        27 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", false, None,
            "printf X", b"abcroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "abc", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::exact_literal_proven())
            )
        ),
        98 => run!(
            r"(?m)[>#]\s*$", b"root@t:/# ", true, None,
            "cd /new", b"cd /new\r\nroot@t:/new# ", "root@t:/new# ",
            bc22_daily_expected(
                "done", "root@t:/new# ", true, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true))
            )
        ),
        99 => run!(
            r"(?m)[>#]\s*$", b"root@t:/new# ", true, None,
            "pwd", b"pwd\r\n/new\r\nroot@t:/new# ", "root@t:/new# ",
            bc22_daily_expected(
                "done", "/new\nroot@t:/new# ", true, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true))
            )
        ),
        101 => run!(
            r"root@t:/#[ \t]*", b"root@t:/# ", true, None,
            "printf X", b"printf X\r\nX\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "X", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false))
            )
        ),
        102 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", true, None,
            "printf X", b"printf X\r\nX\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "X", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false))
            )
        ),
        103 => run!(
            r".*[$#] $", b"root@t:/# ", false, None,
            "echo hi", b"echo hi\r\nhi\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "hi", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::exact_literal_proven())
            )
        ),
        105 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", false, None,
            "echo hi", b"echo hi\r\nhi\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "hi", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::exact_literal_proven())
            )
        ),
        106 => run!(
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$", b"root@t:/# ", false, None,
            "echo hi", b"echo hi\r\nhi\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "hi", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::exact_literal_proven())
            )
        ),
        104 => run!(
            r"(?m)^root@(?:t|new):/#[ \t]*$", b"root@t:/# ", true, None,
            "printf AFTER_BARRIER", b"printf AFTER_BARRIER\r\nAFTER\r\nroot@new:/# ", "root@new:/# ",
            bc22_daily_expected(
                "done", "AFTER", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        107 => run!(
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$", b"root@t:/# ", false, None,
            "cd /new", b"cd /new\r\nroot@t:/new# ", "root@t:/new# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        109 => run!(
            r".*[$#] $", b"root@t:/# ", false, None,
            "cd /new", b"cd /new\r\nroot@t:/new# ", "root@t:/new# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        110 => run!(
            r"(?m)[>#]\s*$", b"root@t:/# ", true, None,
            "echo hi", b"echo hi\r\nhi\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "hi\nroot@t:/# ", true, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true))
            )
        ),
        111 => {
            run!(
                r"(?m)^root@t:.*# ", b"root@t:/# ", false, None,
                "cd /new", b"cd /new\r\nroot@t:/new# ", "root@t:/new# ",
                bc22_daily_expected(
                    "done", "", false, None, None, None, Some("root@t:/# "), true,
                    Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
                )
            );
            run!(
                r"(?m)^root@t:.*# ", b"root@t:/# ", false, None,
                "cd /new", b"\r\nroot@t:/new# ", "root@t:/new# ",
                bc22_daily_expected(
                    "done", "", false, None, None, None, Some("root@t:/# "), true,
                    Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
                )
            );
        }
        112 => run!(
            r"(?m)^(?:root|user)@t:.*# ", b"root@t:/# ", false, None,
            "su user", b"su user\r\nuser@t:/# ", "user@t:/# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        113 => run!(
            r"(?m)^root@[^:]+:.*# ", b"root@t:/# ", false, None,
            "hostname new", b"hostname new\r\nroot@new:/# ", "root@new:/# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        115 => run!(
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$", b"root@t:/# ", false, None,
            "exit", b"exit\r\nBCM>", "BCM>",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        117 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", false, None,
            "true", b"true\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::exact_literal_proven())
            )
        ),
        118 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", false, None,
            "printf X", b"printf X\r\nX\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "X", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::exact_literal_proven())
            )
        ),
        119 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", false, None,
            "printf X", b"Xroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "X", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::exact_literal_proven())
            )
        ),
        120 => run!(
            r"(?m)[>#]\s*$", b"root@t:/# ", true, None,
            "printf X", b"\r\nX\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "X\nroot@t:/# ", true, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true))
            )
        ),
        121 => run!(
            r"(?m)[>#]\s*$", b"root@t:/# ", true, None,
            "printf X", b"printf X\r\nmodel\0root@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "model\0root@t:/# ", true, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true))
            )
        ),
        122 => run!(
            "root@prplOS", b"root@prplOS:/# ", true, None,
            "printf X", b"Xroot@prplOS:/# ", "root@prplOS:/# ",
            bc22_daily_expected(
                "done", "Xroot@prplOS:/# ", true, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["inline_match"], false, true))
            )
        ),
        125 => run!(
            r"(?m)^=>[ \t]*$", b"=> ", true, None,
            "version", b"version\r\nU-Boot\r\n=> ", "=> ",
            bc22_daily_expected(
                "done", "U-Boot", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false))
            )
        ),
        126 => run!(
            r"(?m)^=>[ \t]*$", b"=> ", true, None,
            "version", b"\r\nU-Boot\r\n=> ", "=> ",
            bc22_daily_expected(
                "done", "U-Boot", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false))
            )
        ),
        128 => run!(
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$", b"root@t:/# ", false, None,
            "cd /tmp/a=>b", b"cd /tmp/a=>b\r\nroot@t:/tmp/a=>b# ", "root@t:/tmp/a=>b# ",
            bc22_daily_expected(
                "done", "", false, None, None, None, Some("root@t:/# "), true,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false))
            )
        ),
        132 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", true, None,
            "printf X", b"printf X\r\nX\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "X", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(
                    &["regex_only", "tx_boundary_echo_assumed"],
                    true,
                    false
                ))
            )
        ),
        133 => run!(
            r"(?m)^root@t:.*# ", b"root@t:/# ", true, Some(b"\r\n"),
            "printf X", b"printf X\r\nX\r\nroot@t:/# ", "root@t:/# ",
            bc22_daily_expected(
                "done", "X", false, None, None, None, None, true,
                Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false))
            )
        ),
        _ => panic!("未實作為獨立向量的 BC-22 daily row: {row}"),
    }
}

#[test]
fn bc22_daily_row_033() {
    let profile = SHELL_PROFILE
        .replace("(?m)^root@t:.*# ", r"(?m)^")
        .replace(
            "timeout_s: 2.0",
            "timeout_s: 2.0\n    timeout_recovery_keys: [CTRL_C]",
        );
    let h = ActorRig::new_with_hub(&profile).ready_with_prompt(b"root@t:/# ");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "空 match regex 在 READY 後自然不學習 evidence（不需 rx.clear()，維持真實行首已知）"
    );

    let command = "printf BC22_DAILY_EMPTY_MATCH";
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(|snapshot| snapshot.contains("OUT")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    // 空 match regex 會讓救援後的 prompt 等待在第一次檢查就成立；若不擋住 waiter，stdout 是否含
    // peer 對 Ctrl-C 的回覆取決於 reader 與 op runner 的先後。這裡在 waiter 進入時暫停，確認回覆
    // 已由 reader 追加後才放行，讓 `R(...)` 的 stdout 由事件順序決定，而不是由排程決定。
    let (recovery_wait_tx, recovery_wait_rx) = bounded(1);
    let (resume_recovery_tx, resume_recovery_rx) = bounded(1);
    h.rx
        .set_regex_wait_enter_hook_for_test(Some(Arc::new(move || {
            recovery_wait_tx
                .send(())
                .expect("row 33 recovery prompt waiter 已建立");
            resume_recovery_rx
                .recv()
                .expect("釋放 row 33 recovery prompt waiter");
        })));

    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf BC22_DAILY_EMPTY_MATCH\n");
    h.inject_rx_reader_processed(b"printf BC22_DAILY_EMPTY_MATCH\r\nOUT\r\n");
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("OUT snapshot 已由非空 regex match 防線分類");
    if !matched {
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &id, "row 033 running");
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
    }
    resume_tx.send(()).expect("釋放已分類的空 match snapshot");
    assert!(!matched, "zero-width match 不得成為完成候選：{snapshot:?}");

    recovery_wait_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("row 33 Ctrl-C 送出後已進入 recovery prompt 等待");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf BC22_DAILY_EMPTY_MATCH\n\x03",
        "進入 recovery prompt 等待前已送出唯一一次 Ctrl-C"
    );
    h.inject_rx_reader_processed(b"^C\r\nroot@t:/# ");
    resume_recovery_tx
        .send(())
        .expect("peer 回覆已追加後釋放 recovery prompt waiter");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "row 033 terminal");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("OUT\n^C"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(tail["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"), "{tail:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf BC22_DAILY_EMPTY_MATCH\n\x03",
        "空 regex match 不得跳過唯一一次 Ctrl-C 救援"
    );
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(
        actual_rx,
        b"printf BC22_DAILY_EMPTY_MATCH\r\nOUT\r\n^C\r\nroot@t:/# "
    );
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    assert_eq!(state_of(&h), "READY");
}

#[test]
fn bc22_daily_cap_windows_com_p7_login_ready_no_echo_equivalent() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let h = ActorRig::new_with_hub(&profile).ready_with_prompt(b"root@prplOS:/# ");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "RP 在登入 READY 後自然 E=∅（不呼叫 rx.clear()，與原生 cap_windows_com__p7_login_ready 一致）"
    );

    let (wait_entered_tx, wait_entered_rx) = bounded(1);
    let (resume_wait_tx, resume_wait_rx) = bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            wait_entered_tx.send(()).expect("無 echo 命令已建立等待");
            resume_wait_rx.recv().expect("釋放無 echo 命令等待");
        })));

    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let id = h.submit_with("echo P7_COM_OK", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"echo P7_COM_OK\n");
    wait_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("無 echo 命令已建立等待");
    h.inject_rx_reader_processed(b"\r\nP7_COM_OK\r\nroot@prplOS:/# ");
    h.clock.advance(Duration::from_millis(51));
    h.send_control(ControlEvent::Tick);
    resume_wait_tx.send(()).expect("釋放無 echo 命令等待");

    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("P7_COM_OK"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
        &["echo P7_COM_OK", "P7_COM_OK", "root@prplOS:/# "],
        "row 100 terminal",
    );
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo P7_COM_OK\n");
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(actual_rx, b"\r\nP7_COM_OK\r\nroot@prplOS:/# ");
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_console_idle_does_not_create_human_signal() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let _console = h.attach_pty_console("bc22-idle-console");
    let tx_count = h.wal_tx_payloads().len();
    let (wait_entered_tx, wait_entered_rx) = bounded(1);
    let (resume_wait_tx, resume_wait_rx) = bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            wait_entered_tx.send(()).expect("console idle 命令已建立等待");
            resume_wait_rx.recv().expect("釋放 console idle 命令等待");
        })));

    let id = h.submit_with("echo IDLE_CONSOLE", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"echo IDLE_CONSOLE\n");
    wait_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command.submit 已進入 completion wait");
    // 列 138：console 只掛著、沒有任何 human 訊號；RX=`e+x+Q`（尾 prompt 與送出前不同）。
    h.inject_rx_reader_processed(
        b"echo IDLE_CONSOLE\r\nIDLE_CONSOLE\r\nroot@t:/new# ",
    );
    h.clock.advance(Duration::from_millis(51));
    h.send_control(ControlEvent::Tick);
    resume_wait_tx.send(()).expect("釋放 console idle 命令等待");

    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("IDLE_CONSOLE"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
        &["echo IDLE_CONSOLE", "IDLE_CONSOLE", "root@t:/new# "],
        "row 138 terminal",
    );
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# "),
        "heuristic 完成不更新 evidence"
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo IDLE_CONSOLE\n");
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_human_prompt_timeout(row: u16) {
    match row {
        139 => bc22_daily_human_prompt_timeout_case(Bc22HumanPromptCase::Row139),
        141 => bc22_daily_human_prompt_timeout_case(Bc22HumanPromptCase::Row141NaturalEmptyEvidence),
        _ => panic!("未支援的 human prompt timeout 列：{row}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bc22HumanPromptCase {
    /// 列 139：RI、E=P；單獨一筆 RX=P。
    Row139,
    /// 列 141：RT 的自然 evidence（∅）；RX=`n+x+P`。
    Row141NaturalEmptyEvidence,
    /// 列 141 的延伸：RS（未錨定、整行匹配），READY 後自然 E=P。
    Row141UnanchoredNaturalEvidence,
}

/// 列 141 的延伸向量（編排者裁決 NR-1）：RS=`.*[$#] $`（未錨定但對 P 整行匹配，READY 後自然 E=P），
/// pending human、RX=`n+x+P`。human 否決分支在有已知完整字面時以該字面界定 stdout（`f611abed` 的行為）
/// → `U("X")`。`f611abed` 綠；目前產品因 `regex_suffix_only` 分支得到 `"\nX\nroot@t:/# "`（產品缺陷 D-4）。
/// 原本另有一支在 RT 下以命令前綴互證 seed E=P 的節點；符號 regex 依設計不由前綴學 evidence
/// （第二批裁決 NR-10），那個前提不成立，已刪除。
#[test]
fn bc22_daily_row_141_known_literal_under_unanchored_regex() {
    bc22_daily_human_prompt_timeout_case(Bc22HumanPromptCase::Row141UnanchoredNaturalEvidence);
}

fn bc22_daily_human_prompt_timeout_case(case: Bc22HumanPromptCase) {
    let profile = match case {
        Bc22HumanPromptCase::Row139 => SHELL_PROFILE.to_string(),
        Bc22HumanPromptCase::Row141NaturalEmptyEvidence => {
            SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$")
        }
        Bc22HumanPromptCase::Row141UnanchoredNaturalEvidence => {
            SHELL_PROFILE.replace("(?m)^root@t:.*# ", r".*[$#] $")
        }
    };
    let h = ActorRig::new(&profile).ready();
    match case {
        Bc22HumanPromptCase::Row141NaturalEmptyEvidence => assert_eq!(
            h.rx.prompt_evidence_literal_for_test(),
            None,
            "列 141：符號 regex（RT）在 READY 後的自然 evidence 為 ∅"
        ),
        Bc22HumanPromptCase::Row141UnanchoredNaturalEvidence => assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "RS 對 P 整行匹配，READY 後自然 E=P"
        ),
        Bc22HumanPromptCase::Row139 => {}
    }
    h.rx.record_human_tx_for_test(b"echo HUMAN_PENDING\n", &*h.clock);
    let command = "printf X";
    let response: &[u8] = if case == Bc22HumanPromptCase::Row139 {
        b"root@t:/# "
    } else {
        b"\r\nX\r\nroot@t:/# "
    };
    // 列 141 的 stdout：設計表寫 `U("X\n"+P)`，省略了 RX `n+x+P` 開頭那個換行。human 否決分支在沒有
    // 已知字面可界定時回傳未修剪的清理後 snapshot（`f611abed` command_completion.rs 第 214～218 行的
    // `unwrap_or_else(|| cleaned.clone())`；既有測試對同一分支斷言 `"partial output\n"`，列 03 的同形狀
    // 向量斷言 `"\nX\nroot@prplOS:/# "`），所以精確值含開頭換行。有已知完整字面（E=P）時則以該字面
    // 界定並修剪換行 → `X`（編排者裁決 NR-1）。
    let (expected_stdout, evidence) = match case {
        Bc22HumanPromptCase::Row139 => ("", Some("root@t:/# ")),
        Bc22HumanPromptCase::Row141NaturalEmptyEvidence => ("\nX\nroot@t:/# ", None),
        Bc22HumanPromptCase::Row141UnanchoredNaturalEvidence => ("X", Some("root@t:/# ")),
    };
    let row = format!("{case:?}");
    let tx_count = h.wal_tx_payloads().len();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let rx = Arc::clone(&h.rx);
    let marker = "root@t:/# ".to_string();
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(move |snapshot| snapshot.ends_with(&marker)),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));

    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, format!("{command}\n").as_bytes());
    h.inject_rx_reader_processed(response);
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|error| {
            panic!(
                "row {row} human prompt snapshot 已經過 completion predicate：{error:?}，command={:?}",
                h.command_get(&id)
            )
        });
    assert!(!matched, "human 單獨 prompt 不得完成：{snapshot:?}");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, &format!("row {row} running"));
    h.clock.advance(Duration::from_millis(201));
    h.send_control(ControlEvent::Tick);
    resume_tx.send(()).expect("釋放 human prompt timeout snapshot");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, &format!("row {row} terminal"));
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        format!("{command}\n").as_bytes(),
        "human prompt 不得增加救援 TX"
    );
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), evidence);
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_wait_for_snapshot_classification(
    h: &ActorRig,
    marker: &str,
) -> (
    crossbeam_channel::Receiver<(bool, String)>,
    crossbeam_channel::Sender<()>,
) {
    bc22_daily_watch_snapshot(Arc::clone(&h.rx), marker)
}

fn bc22_daily_wait_for_snapshot_suffix(
    h: &ActorRig,
    suffix: &str,
) -> (
    crossbeam_channel::Receiver<(bool, String)>,
    crossbeam_channel::Sender<()>,
) {
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let suffix = suffix.to_owned();
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(move |snapshot| snapshot.ends_with(&suffix)),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    (event_rx, resume_tx)
}

fn bc22_daily_watch_snapshot(
    rx: Arc<sw_core::uart_bridge::RxShared>,
    marker: &str,
) -> (
    crossbeam_channel::Receiver<(bool, String)>,
    crossbeam_channel::Sender<()>,
) {
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let marker = marker.to_owned();
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(move |snapshot| snapshot.contains(&marker)),
    });
    rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    (event_rx, resume_tx)
}

fn bc22_daily_manager(new_profile_regex: &str) -> ManagerRig {
    let config = manager_yaml(&[]).replace(
        "(?m)^root@prpl:.*# ",
        new_profile_regex,
    );
    let mut loaded = LoadedState::default();
    loaded
        .profile_detected
        .insert(DEVICE_BY_ID.to_string(), "t".to_string());
    let console = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::TcpTelnet);
    let manager = ManagerRig::with_console(&config, loaded, None, Arc::new(console));
    manager.devices(&[DEVICE_BY_ID]);
    manager.mgr.prepare_dynamic_rank(&manager.device_keys());
    let device = manager.device(&manager.real_of(DEVICE_BY_ID));
    i294_r17_install_manager_ready_replies(&device, b"root@t:/# ");
    manager.mgr.update_devices(&manager.snapshot());
    manager.mgr.bootstrap_attach();
    manager.wait_state("COM0", "READY");
    manager
}

fn bc22_daily_switch_profile(
    manager: &ManagerRig,
    new_real: &str,
    prompt: &[u8],
) -> (Arc<sw_core::uart_bridge::RxShared>, sw_pal::fakes::serial::FakeDevice) {
    manager.mgr.update_devices(&[]);
    manager.wait_state("COM0", "DETACHED");
    let pin = manager.mgr.pin("COM0", "prpl-template").expect("profile pin");
    assert_eq!(pin.get("ok"), Some(&PyValue::Bool(true)), "{pin:?}");

    let (entered_tx, entered_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    manager
        .mgr
        .set_open_bridge_pre_take_hook_for_test(Box::new(move || {
            entered_tx.send(()).expect("profile bridge open 已暫停");
            release_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("釋放 profile bridge open");
        }));
    manager.retarget_by_id_no_wait(DEVICE_BY_ID, new_real);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("profile bridge open barrier");
    let device = manager.device(new_real);
    device.clear_replies();
    i294_r17_install_manager_ready_replies(&device, prompt);
    release_tx.send(()).expect("釋放 profile bridge open");
    manager.wait_state("COM0", "READY");

    let sid = manager.mgr.resolve("COM0").expect("profile session");
    assert!(sid.starts_with("prpl-template:"), "profile 已重新物化：{sid}");
    let (rx, _, _, _) = manager
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("新 profile RX snapshot");
    (rx, device)
}

fn bc22_daily_row_040_after_barrier_new_echo_case(kind: &str) {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
    );
    let h = ActorRig::new(&profile).ready();
    match kind {
        "clear" => h.rx.clear(),
        "profile" => h
            .rx
            .set_human_prompt_regex_for_test(r"(?m)^root@new:/#[ \t]*$"),
        "takeover" => h.rx.activate_epoch_for_test(9),
        other => panic!("未知列 40 barrier：{other}"),
    }
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "{kind}");

    // 這列精確驗證 barrier 後的新命令；既有 stale-proposal fixture 另在 command_exec 全量回歸。
    h.inject_rx_reader_processed(b"\r\n");
    let command = "printf AFTER_BARRIER";
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let new_prompt = "root@new:/# ";
    let (classified_rx, resume_tx) =
        bc22_daily_wait_for_snapshot_classification(&h, new_prompt);
    let id = h.submit_with(command, |request| request.timeout_s = 2.0);
    wait_tx(&h, b"printf AFTER_BARRIER\n");
    let second_rx = format!("printf AFTER_BARRIER\r\nAFTER\r\n{new_prompt}");
    h.inject_rx_reader_processed(second_rx.as_bytes());
    let (matched, snapshot) = classified_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("barrier 後第二筆命令的 snapshot 已分類");
    bc22_assert_zero_decision_meta(&h, &id, &format!("row 040 ({kind}) pre-commit"));
    if !matched {
        h.clock.advance(Duration::from_millis(2_001));
        h.send_control(ControlEvent::Tick);
    }
    resume_tx.send(()).expect("釋放 barrier 後的新命令完成判定");
    assert!(matched, "barrier 後新命令應由當筆 echo 與 prompt 完成：{snapshot:?}");

    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{kind}: {result:?}");
    assert_eq!(result["stdout"], PyValue::from("AFTER"), "{kind}: {result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{kind}: {result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{kind}: {result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{kind}: {result:?}");
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
        &[command, "AFTER", new_prompt],
        &format!("row 040 ({kind}) terminal"),
    );
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "{kind}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf AFTER_BARRIER\n", "{kind}");
    let actual_rx = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(actual_rx, second_rx.as_bytes(), "{kind}");
    assert_eq!(state_of(&h), "READY", "{kind}");
}

fn bc22_daily_row_040_after_barrier_new_echo_completes() {
    for kind in ["clear", "profile", "takeover"] {
        bc22_daily_row_040_after_barrier_new_echo_case(kind);
    }
}

fn bc22_daily_row_060_absolute_deadline_no_candidate_vector() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (wait_entered_tx, wait_entered_rx) = bounded(1);
    let (resume_wait_tx, resume_wait_rx) = bounded(1);
    let (deadline_tx, deadline_rx) = bounded(1);
    let (recovery_wait_tx, recovery_wait_rx) = bounded(1);
    h.rx
        .set_regex_wait_enter_hook_for_test(Some(Arc::new(move || {
            recovery_wait_tx
                .send(())
                .expect("row 60 recovery prompt waiter 已建立");
        })));
    h.rx
        .set_snapshot_wait_deadline_hook_for_test(Some(Arc::new(move || {
            deadline_tx.send(()).expect("row 60 外層 deadline snapshot 已完成");
        })));
    h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        wait_entered_tx
            .send(())
            .expect("外層 deadline 已建立且 command completion wait 已進入");
        resume_wait_rx
            .recv()
            .expect("釋放已建立的 command completion wait");
    })));

    let command = "echo OUTER_DEADLINE";
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"echo OUTER_DEADLINE\n");
    wait_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("FakeClock 推進前確認外層 deadline wait 已建立");

    h.advance(Duration::from_millis(201));
    h.inject_rx_reader_processed(b"echo OUTER_DEADLINE\r\npartial output\r\n");
    resume_wait_tx
        .send(())
        .expect("deadline 到期後釋放 snapshot wait");
    deadline_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("row 60 completion waiter 已結算 deadline snapshot");

    for key in h.timeout_recovery_keys() {
        wait_tx(&h, key.payload());
        recovery_wait_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("row 60 recovery prompt waiter 已進入明確等待");
        h.advance(Duration::from_secs(2));
    }

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "row 060 terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(""), "deadline 後的 RX 不回填 cutoff snapshot：{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        expected_timeout_tx(&h, b"echo OUTER_DEADLINE\n")
    );
    let actual_rx = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(actual_rx, b"echo OUTER_DEADLINE\r\npartial output\r\n");
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(tail["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{tail:?}");
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
    assert_eq!(state_of(&h), "ATTACHED");
}

fn bc22_daily_row_129_split_prpl_echo_and_prompt() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let prompt = b"root@prplOS:/# ";
    for background in [false, true] {
        let mode_label = if background { "background" } else { "line" };
        let h = if background {
            ActorRig::new_with_hub(&profile).ready_with_prompt(prompt)
        } else {
            ActorRig::new(&profile).ready_with_prompt(prompt)
        };
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "{mode_label}");
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_with("printf X", |request| {
            request.timeout_s = 2.0;
            if background {
                request.mode = "background".into();
            }
        });
        wait_tx(&h, b"printf X\n");

        let (first_classified, first_resume) =
            bc22_daily_wait_for_snapshot_classification(&h, "printf ");
        h.inject_rx_reader_processed(b"printf ");
        let (matched, snapshot) = first_classified
            .recv_timeout(Duration::from_secs(5))
            .expect("第一個 echo chunk 已完成分類");
        assert!(!matched, "不完整 command echo 不得完成（{mode_label}）：{snapshot:?}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 129 chunk1 running ({mode_label})"));
        first_resume.send(()).expect("釋放第一個 echo chunk 的分類");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "{mode_label}");

        let (second_classified, second_resume) =
            bc22_daily_wait_for_snapshot_classification(&h, "root@prpl");
        h.inject_rx_reader_processed(b"X\r\nX\r\nroot@prpl");
        let (matched, snapshot) = second_classified
            .recv_timeout(Duration::from_secs(5))
            .expect("裸 identity chunk 已完成分類");
        assert!(!matched, "裸 identity chunk 不得提前完成（{mode_label}）：{snapshot:?}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 129 chunk2 running ({mode_label})"));
        second_resume.send(()).expect("釋放裸 identity chunk 的分類");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "{mode_label}");

        let (third_classified, third_resume) =
            bc22_daily_wait_for_snapshot_classification(&h, "root@prplOS:/# ");
        h.inject_rx_reader_processed(b"OS:/# ");
        let last_rx_watermark = h.rx.watermark();
        let (matched, snapshot) = third_classified
            .recv_timeout(Duration::from_secs(5))
            .expect("prompt suffix chunk 已完成分類");
        assert!(matched, "完整分段 prompt 應使 echo 命令完成（{mode_label}）：{snapshot:?}");
        third_resume.send(()).expect("釋放完整 prompt 的完成判定");

        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
            &["printf X", "X", "root@prplOS:/# "],
            &format!("row 129 terminal ({mode_label})"),
        );
        if background {
            assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
            bc22_daily_assert_background_capture(
                &h,
                &id,
                last_rx_watermark,
                "printf X\nX\nroot@prplOS:/# ",
                "row 129 background",
            );
        }
        assert_eq!(result["status"], PyValue::from("done"), "{mode_label}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from("X"), "{mode_label}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "{mode_label}: {result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "{mode_label}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{mode_label}: {result:?}");
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "{mode_label}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n", "{mode_label}");
        let actual_rx = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(actual_rx, b"printf X\r\nX\r\nroot@prplOS:/# ", "{mode_label}");
        assert_eq!(state_of(&h), "READY", "{mode_label}");
    }
}

fn bc22_daily_row_130_single_wrapped_echo_completes() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^root@t:.*# ");
    let busybox_cmd = format!("echo {} {}", "x".repeat(40), "y".repeat(40));
    let busybox_cut = "echo ".len() + 40 + 1;
    let busybox_rx = format!(
        "{}\r\r\n{}\r\nX\r\nroot@t:/new# ",
        &busybox_cmd[..busybox_cut],
        &busybox_cmd[busybox_cut..]
    );
    let busybox_capture = format!(
        "{}\n{}\nX\nroot@t:/new# ",
        &busybox_cmd[..busybox_cut],
        &busybox_cmd[busybox_cut..]
    );

    let readline_cmd = format!("echo {} {}", "x".repeat(74), "y".repeat(20));
    let readline_cut_before_space = "echo ".len() + 74;
    let readline_rx_before = format!(
        "{} \r{}\r\nX\r\nroot@t:/new# ",
        &readline_cmd[..readline_cut_before_space],
        &readline_cmd[readline_cut_before_space..]
    );
    let readline_capture_before = format!(
        "{} {}\nX\nroot@t:/new# ",
        &readline_cmd[..readline_cut_before_space],
        &readline_cmd[readline_cut_before_space..]
    );
    let readline_cut_after_space = "echo ".len() + 74 + 1;
    let readline_rx_after = format!(
        "{} \r{}\r\nX\r\nroot@t:/new# ",
        &readline_cmd[..readline_cut_after_space],
        &readline_cmd[readline_cut_after_space..]
    );
    let readline_capture_after = format!(
        "{} {}\nX\nroot@t:/new# ",
        &readline_cmd[..readline_cut_after_space],
        &readline_cmd[readline_cut_after_space..]
    );

    let cases = [
        ("busybox", busybox_cmd.as_str(), busybox_rx.as_str(), busybox_capture.as_str()),
        (
            "readline-before-space",
            readline_cmd.as_str(),
            readline_rx_before.as_str(),
            readline_capture_before.as_str(),
        ),
        (
            "readline-after-space",
            readline_cmd.as_str(),
            readline_rx_after.as_str(),
            readline_capture_after.as_str(),
        ),
    ];

    for (wrap_label, command, wrapped, expected_capture) in cases {
        for background in [false, true] {
            let mode_label = if background { "background" } else { "line" };
            let label = format!("row 130 {wrap_label} ({mode_label})");
            let h = if background {
                ActorRig::new_with_hub(&profile).ready()
            } else {
                ActorRig::new(&profile).ready()
            };
            assert_eq!(
                h.rx.prompt_evidence_literal_for_test().as_deref(),
                Some("root@t:/# "),
                "{label}"
            );
            let tx_count = h.wal_tx_payloads().len();
            let rx_count = h
                .wal_all_rows()
                .iter()
                .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
                .count();
            let id = h.submit_with(command, |request| {
                request.timeout_s = 2.0;
                if background {
                    request.mode = "background".into();
                }
            });
            wait_tx(&h, format!("{command}\n").as_bytes());
            let (classified_rx, resume_tx) =
                bc22_daily_wait_for_snapshot_classification(&h, "root@t:/new# ");
            h.inject_rx_reader_processed(wrapped.as_bytes());
            let rx_watermark = h.rx.watermark();
            let (matched, snapshot) = classified_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("單次 BusyBox/readline 折行 echo 已分類");
            assert!(matched, "{label}: 單次 command wrap 完整 echo 應完成：{snapshot:?}");
            bc22_assert_zero_decision_meta(&h, &id, &format!("{label} pre-commit"));
            resume_tx.send(()).expect("釋放單次 wrapped echo 完成判定");

            let result = h.wait_done(&id);
            bc22_assert_cmd_decision_meta(
                &h,
                &id,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
                &["X", "root@t:/new# "],
                &format!("{label} terminal"),
            );
            if background {
                assert_eq!(result["execution_mode"], PyValue::from("background"), "{label}: {result:?}");
                bc22_daily_assert_background_capture(&h, &id, rx_watermark, expected_capture, &label);
            }
            assert_eq!(result["status"], PyValue::from("done"), "{label}: {result:?}");
            assert_eq!(result["stdout"], PyValue::from("X"), "{label}: {result:?}");
            assert_eq!(result["partial"], PyValue::Bool(false), "{label}: {result:?}");
            assert_eq!(result["error_code"], PyValue::Null, "{label}: {result:?}");
            assert_eq!(result["recovery_action"], PyValue::Null, "{label}: {result:?}");
            assert_eq!(
                h.rx.prompt_evidence_literal_for_test().as_deref(),
                Some("root@t:/# "),
                "{label}"
            );
            assert_eq!(
                wal_tx_bytes_since(&h, tx_count),
                format!("{command}\n").as_bytes(),
                "{label}"
            );
            let actual_rx =
                wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect::<Vec<_>>();
            assert_eq!(actual_rx, wrapped.as_bytes(), "{label}");
            assert_eq!(state_of(&h), "READY", "{label}");
        }
    }
}

fn bc22_daily_row_131_multiple_wrapped_echo_is_partial() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^root@t:.*# ");
    let command = format!("echo {}", "x".repeat(180));
    let first = &command[..70];
    let second = &command[70..140];
    let third = &command[140..];
    let response = format!(
        "{first}\r\r\n{second}\r\r\n{third}\r\nX\r\nroot@t:/new# "
    );
    let expected_capture = format!("{first}\n{second}\n{third}\nX\nroot@t:/new# ");

    for background in [false, true] {
        let mode_label = if background { "background" } else { "line" };
        let h = if background {
            ActorRig::new_with_hub(&profile).ready()
        } else {
            ActorRig::new(&profile).ready()
        };
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_with(&command, |request| {
            request.timeout_s = 2.0;
            if background {
                request.mode = "background".into();
            }
        });
        wait_tx(&h, format!("{command}\n").as_bytes());
        let (classified_rx, resume_tx) =
            bc22_daily_wait_for_snapshot_classification(&h, "root@t:/new# ");
        h.inject_rx_reader_processed(response.as_bytes());
        let rx_watermark = h.rx.watermark();
        let (matched, snapshot) = classified_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("多次 wrap 與後續 no-echo prompt 已分類");
        assert!(matched, "完整尾端 prompt 可結束 partial 命令（{mode_label}）：{snapshot:?}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 131 pre-commit ({mode_label})"));
        resume_tx.send(()).expect("釋放 multiple-wrap prompt 分類");

        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::regex_tail(
                &["prompt_changed", "unknown_origin"],
                true,
                true,
            )),
            &[first, second, third, "X", "root@t:/new# "],
            &format!("row 131 terminal ({mode_label})"),
        );
        if background {
            assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
            bc22_daily_assert_background_capture(
                &h,
                &id,
                rx_watermark,
                &expected_capture,
                "row 131 background",
            );
        }
        assert_eq!(result["status"], PyValue::from("done"), "{mode_label}: {result:?}");
        assert_eq!(
            result["stdout"],
            PyValue::from(format!("{first}\n{second}\n{third}\nX")),
            "{mode_label}: {result:?}"
        );
        assert_eq!(result["partial"], PyValue::Bool(true), "{mode_label}: {result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "{mode_label}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{mode_label}: {result:?}");
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "{mode_label}"
        );
        assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes(), "{mode_label}");
        let actual_rx = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(actual_rx, response.as_bytes(), "{mode_label}");
        assert_eq!(state_of(&h), "READY", "{mode_label}");
    }
}

fn bc22_daily_row_134_recover_ready_evidence_is_usable() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let recovered = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(recovered["ok"], PyValue::Bool(true), "{recovered:?}");
    assert_eq!(recovered["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"), "{recovered:?}");
    assert_eq!(recovered["stdout"], PyValue::from("^C"), "{recovered:?}");
    assert_eq!(recovered["partial"], PyValue::Bool(true), "{recovered:?}");
    assert_eq!(recovered["recovery_action"], PyValue::from("CTRL_C"), "{recovered:?}");
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));

    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (classified_rx, resume_tx) =
        bc22_daily_wait_for_snapshot_classification(&h, "printf X\r\nX\r\nroot@t:/# ");
    let id = h.submit_with("printf X", |request| request.timeout_s = 2.0);
    wait_tx(&h, b"printf X\n");
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/# ");
    let (matched, snapshot) = classified_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("recover 後 command echo 與 READY prompt 已分類");
    assert!(matched, "recover 後可信 READY evidence 必須可用：{snapshot:?}");
    bc22_assert_zero_decision_meta(&h, &id, "row 134 pre-commit");
    resume_tx.send(()).expect("釋放 recover 後命令完成判定");
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["printf X", "X", "root@t:/# "],
        "row 134 terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("X"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n");
    let actual_rx = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(actual_rx, b"printf X\r\nX\r\nroot@t:/# ");
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_row_135_new_epoch_command_uses_only_current_rx() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));

    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let (proposal_tx, proposal_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    h.rx
        .set_prompt_evidence_before_write_hook_for_test(Some(Arc::new(move |snapshot| {
            proposal_tx
                .send(snapshot.clone())
                .expect("takeover 前的 prompt evidence proposal");
            release_rx.recv().expect("釋放 takeover 前的 proposal");
        })));

    h.inject_rx_reader_processed(b"\r\nroot@t:/new# ");
    let old = h.submit_with("printf OLD_EPOCH", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf OLD_EPOCH\n");
    h.inject_rx_reader_processed(b"printf OLD_EPOCH\r\nOLD\r\nroot@t:/new# ");
    let stale = proposal_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("舊 epoch snapshot 已提出 evidence proposal");
    assert!(stale.text.ends_with("root@t:/new# "), "{stale:?}");
    assert_eq!(h.command_get(&old)["status"], PyValue::from("running"));

    h.rx.activate_epoch_for_test(9);
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    assert_eq!(h.rx.snapshot_from(0).watermark.0, 9);
    h.clock.advance(Duration::from_millis(201));
    h.send_control(ControlEvent::Tick);
    release_tx.send(()).expect("釋放已 stale 的舊 epoch proposal");
    let _ = h.wait_done(&old);
    bc22_assert_zero_decision_meta(&h, &old, "row 135 stale old epoch");
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "舊 proposal 不得復活 evidence");

    h.inject_rx_reader_processed(b"\r\n");

    let command = "printf X";
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (classified_rx, resume_tx) =
        bc22_daily_wait_for_snapshot_classification(&h, "printf X\r\nX\r\nroot@t:/# ");
    let id = h.submit_with(command, |request| request.timeout_s = 2.0);
    wait_tx(&h, b"printf X\n");
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/# ");
    let (matched, snapshot) = classified_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("takeover 後的新命令 RX 已分類");
    assert!(matched, "新 epoch 內真實 echo 與 prompt 應完成：{snapshot:?}");
    bc22_assert_zero_decision_meta(&h, &id, "row 135 pre-commit");
    resume_tx.send(()).expect("釋放 takeover 後命令完成判定");

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
        &["printf X", "X", "root@t:/# "],
        "row 135 terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("X"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "舊 epoch evidence 不得寫回");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n");
    let actual_rx = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(actual_rx, b"printf X\r\nX\r\nroot@t:/# ");
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_row_136_profile_change_rejects_old_evidence() {
    let manager = bc22_daily_manager(r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$");
    let (old_rx, _, _, _) = manager
        .mgr
        .actor_snapshot_for_test(&manager.mgr.resolve("COM0").expect("舊 profile session"))
        .expect("舊 profile RX snapshot");
    assert_eq!(old_rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
    let (rx, device) = bc22_daily_switch_profile(&manager, "/dev/ttyNEW-BC22-136", b"BCM>");
    assert_eq!(rx.prompt_evidence_literal_for_test().as_deref(), Some("BCM>"));
    assert_ne!(old_rx.watermark().0, rx.watermark().0, "profile 切換建立新 RX epoch");

    let tx_before = i1_r16_manager_tx_payloads(&manager).len();
    let (classified_rx, resume_tx) = bc22_daily_watch_snapshot(Arc::clone(&rx), "show\r\nOK\r\nBCM>");
    let id = i1_r16_submit_manager_command(&manager, "show", I1R16TimeoutEntry::OperationDeadline);
    i1_r16_wait_for_command_tx(&manager, "show");
    i1_r16_push_rx_reader_and_wait(&rx, &device, b"show\r\nOK\r\nBCM>");
    let (matched, snapshot) = classified_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("新 profile 的 command output 與 BCM prompt 已分類");
    assert!(matched, "新 profile regex 匹配 BCM prompt：{snapshot:?}");
    bc22_assert_zero_decision_meta_in_rows(&manager.wal_rows(), &id, "row 136 pre-commit");
    resume_tx.send(()).expect("釋放 profile change 命令完成判定");

    wait_until("BC22 row 136 command terminal", || {
        manager.reg.get(&id).is_some_and(|record| {
            record.get("done_at").is_some_and(|done| !done.is_null())
        })
    });
    let result = manager.reg.get(&id).expect("command.get terminal record");
    bc22_assert_cmd_decision_meta_in_rows(
        &manager.wal_rows(),
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["show", "OK", "BCM>"],
        "row 136 terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("OK"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(rx.prompt_evidence_literal_for_test().as_deref(), Some("BCM>"), "只保留新 profile READY evidence");
    assert_eq!(
        i1_r16_manager_tx_payloads(&manager).into_iter().skip(tx_before).collect::<Vec<_>>(),
        vec![b"show\n".to_vec()],
        "agent TX 僅送 show 命令"
    );
    assert_eq!(manager.state_of("COM0").as_deref(), Some("READY"));
}

fn bc22_daily_row_137_old_profile_prompt_uses_recovery() {
    let manager = bc22_daily_manager(r"(?m)^BCM>[ \t]*$");
    let (rx, device) = bc22_daily_switch_profile(&manager, "/dev/ttyNEW-BC22-137", b"BCM>");
    assert_eq!(rx.prompt_evidence_literal_for_test().as_deref(), Some("BCM>"));
    device.on_tx_reply(b"\x03", b"^C\r\nBCM>");

    let tx_before = i1_r16_manager_tx_payloads(&manager).len();
    let (classified_rx, resume_tx) = bc22_daily_watch_snapshot(Arc::clone(&rx), "enter-cli\r\nroot@t:/# ");
    let timeout_entry = I1R16TimeoutEntry::OperationDeadline;
    let id = i1_r16_submit_manager_command(&manager, "enter-cli", timeout_entry);
    i1_r16_wait_for_command_tx(&manager, "enter-cli");
    i1_r16_push_rx_reader_and_wait(&rx, &device, b"enter-cli\r\nroot@t:/# ");
    let (matched, snapshot) = classified_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("只匹配舊 RI 的 prompt 已由新 profile regex 分類");
    assert!(!matched, "舊 profile prompt 不得成為新 profile 候選：{snapshot:?}");
    bc22_assert_zero_decision_meta_in_rows(&manager.wal_rows(), &id, "row 137 running");
    timeout_entry.advance(&manager);
    resume_tx.send(()).expect("釋放舊 prompt 的 no-candidate 分類");

    wait_until("BC22 row 137 command terminal", || {
        manager.reg.get(&id).is_some_and(|record| {
            record.get("done_at").is_some_and(|done| !done.is_null())
        })
    });
    let result = manager.reg.get(&id).expect("command.get terminal record");
    bc22_assert_zero_decision_meta_in_rows(&manager.wal_rows(), &id, "row 137 terminal");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("root@t:/# ^C"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
    let tail = manager.mgr.route(
        &manager.mgr.resolve("COM0").expect("session"),
        SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
        },
        Duration::from_secs(5),
    ).expect("result tail");
    assert_eq!(tail["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"), "{tail:?}");
    assert_eq!(rx.prompt_evidence_literal_for_test().as_deref(), Some("BCM>"));
    assert_eq!(
        i1_r16_manager_tx_payloads(&manager).into_iter().skip(tx_before).collect::<Vec<_>>(),
        vec![b"enter-cli\n".to_vec(), b"\x03".to_vec()],
        "原命令後僅送一次 Ctrl-C 救援"
    );
    assert_eq!(manager.state_of("COM0").as_deref(), Some("READY"));
}

fn bc22_daily_row_116_recovery_without_regex_candidate() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^root@t:.*# ");
    let h = ActorRig::new_with_hub(&profile).ready_with_prompt(b"root@t:/# ");
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let command = "enter-cli";
    let tx_count = h.wal_tx_payloads().len();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let rx = Arc::clone(&h.rx);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(|snapshot| snapshot.contains("BCM>")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));

    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"enter-cli\n");
    h.inject_rx_reader_processed(b"enter-cli\r\nBCM>");
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("BCM> 已由正式 predicate 分類");
    assert!(!matched, "不符合 regex 的 BCM> 不是完成候選：{snapshot:?}");
    bc22_assert_zero_decision_meta(&h, &id, "row 116 running");
    h.clock.advance(Duration::from_millis(201));
    h.send_control(ControlEvent::Tick);
    resume_tx.send(()).expect("釋放 no-candidate snapshot");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "row 116 terminal");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("BCM>^C"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(tail["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"), "{tail:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"enter-cli\n\x03");
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_row_123_prompt_shaped_output_is_preserved() {
    for background in [false, true] {
        bc22_daily_assert_actor_vector_in_mode(
            SHELL_PROFILE,
            b"root@t:/# ",
            false,
            false,
            None,
            "printf X",
            b"printf X\r\nroot@t:/# \r\nMORE\r\nroot@t:/# ",
            "root@t:/# ",
            bc22_daily_expected(
                "done",
                "root@t:/# \nMORE",
                false,
                None,
                None,
                None,
                Some("root@t:/# "),
                true,
                Some(Bc22ExpectedMeta::exact_literal_proven()),
            ),
            background,
        );
    }
}

fn bc22_daily_row_124_terminal_snapshot_is_immutable() {
    for background in [false, true] {
        let mode_label = if background { "background" } else { "line" };
        let h = if background {
            ActorRig::new_with_hub(SHELL_PROFILE).ready()
        } else {
            ActorRig::new(SHELL_PROFILE).ready()
        };
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "row 124 ({mode_label})"
        );
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_with("printf X", |request| {
            request.timeout_s = 0.2;
            if background {
                request.mode = "background".into();
            }
        });
        wait_tx(&h, b"printf X\n");
        let (accepted_rx, resume_accepted_tx) =
            pause_on_snapshot_accepted(&h.rx, |snapshot| snapshot.text.ends_with("root@t:/# "));
        h.inject_rx_reader_processed(b"printf X\r\nroot@t:/# ");
        let accepted = accepted_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("第一個 P 已通過 stale 檢查並提交");
        assert!(accepted.ends_with("root@t:/# "), "{mode_label}: {accepted:?}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 124 pre-commit ({mode_label})"));
        h.inject_rx_reader_processed(b"\r\nMORE\r\nroot@t:/# ");
        let late_rx_watermark = h.rx.watermark();
        resume_accepted_tx
            .send(())
            .expect("釋放不可被後到 RX 改寫的 terminal snapshot");

        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &["printf X", "root@t:/# "],
            &format!("row 124 terminal ({mode_label})"),
        );
        if background {
            assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
            bc22_daily_assert_background_capture(
                &h,
                &id,
                late_rx_watermark,
                "printf X\nroot@t:/# \nMORE\nroot@t:/# ",
                "row 124 background",
            );
        }
        assert_eq!(result["status"], PyValue::from("done"), "{mode_label}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from(""), "{mode_label}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "{mode_label}: {result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "{mode_label}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{mode_label}: {result:?}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n", "{mode_label}");
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(
            actual_rx,
            b"printf X\r\nroot@t:/# \r\nMORE\r\nroot@t:/# ",
            "row 124 ({mode_label}): 後到內容必須完整保留在 RX WAL"
        );
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "{mode_label}"
        );
        assert_eq!(state_of(&h), "READY", "{mode_label}");
    }
}

fn bc22_daily_row_127_arrow_output_requires_later_prompt() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
    for background in [false, true] {
        let mode_label = if background { "background" } else { "line" };
        let h = if background {
            ActorRig::new_with_hub(&profile).ready()
        } else {
            ActorRig::new(&profile).ready()
        };
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test(),
            None,
            "row 127 ({mode_label}): RT 在 READY 後自然 E=∅"
        );
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let command = "printf BC22_DAILY_ARROW";
        let id = h.submit_with(command, |request| {
            request.timeout_s = 0.2;
            if background {
                request.mode = "background".into();
            }
        });
        wait_tx(&h, b"printf BC22_DAILY_ARROW\n");

        let (first_event_tx, first_event_rx) = bounded(1);
        let (first_resume_tx, first_resume_rx) = bounded(1);
        let first_rx = Arc::clone(&h.rx);
        let first_watch = Arc::new(Bc22DailyDecisionWatch {
            rx: Arc::clone(&first_rx),
            events: first_event_tx,
            resume: first_resume_rx,
            matches: Arc::new(|snapshot| snapshot.ends_with("Device.X => ")),
        });
        h.rx
            .set_snapshot_wait_decision_hook_for_test(Some(first_watch.hook()));
        h.inject_rx_reader_processed(b"printf BC22_DAILY_ARROW\r\nDevice.X => ");
        let (first_matched, first_snapshot) = first_event_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("箭頭尾行已由 completion predicate 分類");
        assert!(
            !first_matched,
            "文字箭頭尾行不得由孤立 > 完成（{mode_label}）：{first_snapshot:?}"
        );
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "{mode_label}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 127 running ({mode_label})"));
        h.rx.set_snapshot_wait_decision_hook_for_test(None);
        first_resume_tx.send(()).expect("釋放箭頭尾行分類");

        let (last_event_tx, last_event_rx) = bounded(1);
        let (last_resume_tx, last_resume_rx) = bounded(1);
        let last_rx = Arc::clone(&h.rx);
        let last_watch = Arc::new(Bc22DailyDecisionWatch {
            rx: Arc::clone(&last_rx),
            events: last_event_tx,
            resume: last_resume_rx,
            matches: Arc::new(|snapshot| snapshot.ends_with("root@t:/# ")),
        });
        h.rx
            .set_snapshot_wait_decision_hook_for_test(Some(last_watch.hook()));
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        let last_rx_watermark = h.rx.watermark();
        let (last_matched, last_snapshot) = last_event_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("完整 prompt 到達後重新分類");
        if !last_matched {
            h.clock.advance(Duration::from_millis(201));
            h.send_control(ControlEvent::Tick);
        }
        last_resume_tx.send(()).expect("釋放完整 prompt 分類");

        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true)),
            &["printf BC22_DAILY_ARROW", "Device.X => ", "root@t:/# "],
            &format!("row 127 terminal ({mode_label})"),
        );
        if background {
            assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
            bc22_daily_assert_background_capture(
                &h,
                &id,
                last_rx_watermark,
                "printf BC22_DAILY_ARROW\nDevice.X => \nroot@t:/# ",
                "row 127 background",
            );
        }
        assert!(last_matched, "完整 prompt 是完成候選（{mode_label}）：{last_snapshot:?}");
        assert_eq!(result["status"], PyValue::from("done"), "{mode_label}: {result:?}");
        assert_eq!(
            result["stdout"],
            PyValue::from("Device.X => \nroot@t:/# "),
            "{mode_label}: {result:?}"
        );
        assert_eq!(result["partial"], PyValue::Bool(true), "{mode_label}: {result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "{mode_label}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{mode_label}: {result:?}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf BC22_DAILY_ARROW\n", "{mode_label}");
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(
            actual_rx,
            b"printf BC22_DAILY_ARROW\r\nDevice.X => \r\nroot@t:/# ",
            "{mode_label}"
        );
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test(),
            None,
            "row 127 ({mode_label}): RT 完成後 E 仍為 ∅"
        );
        assert_eq!(state_of(&h), "READY", "{mode_label}");
    }
}

fn bc22_daily_row_018_greedy_arrow_prompt_shaped_value() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*[>#][ \t]*");
    let command = "obuspa -c get Device.DNS.Diagnostics.HostName";
    let prompt_shaped = "Device.DNS.Diagnostics.HostName => a# ";
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let marker = prompt_shaped.to_string();
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(move |snapshot| snapshot.ends_with(&marker)),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));

    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, format!("{command}\n").as_bytes());
    let first_rx = format!("{command}\r\n{prompt_shaped}");
    h.inject_rx_reader_processed(first_rx.as_bytes());
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("18a 的分包 arrow tail 已由完成 predicate 分類");
    bc22_assert_zero_decision_meta(&h, &id, "row 018a pre-commit");
    resume_tx.send(()).expect("釋放 18a prompt 樣式輸出分類");
    if !matched {
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
    }
    assert!(matched, "18a 應按 greedy 尾端符號完成：{snapshot:?}");

    let terminal = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
        &[command, prompt_shaped],
        "row 018a terminal",
    );
    assert_eq!(terminal["status"], PyValue::from("done"), "{terminal:?}");
    assert_eq!(terminal["stdout"], PyValue::from(""), "{terminal:?}");
    assert_eq!(terminal["partial"], PyValue::Bool(false), "{terminal:?}");
    assert_eq!(terminal["error_code"], PyValue::Null, "{terminal:?}");
    assert_eq!(terminal["recovery_action"], PyValue::Null, "{terminal:?}");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        format!("{command}\n").as_bytes()
    );

    h.inject_rx_reader_processed(b"b");
    assert_eq!(h.command_get(&id), terminal, "18a terminal snapshot 不得被後到 b 回填");
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
        &[command, prompt_shaped],
        "row 018a after late b",
    );
    assert_eq!(
        wal_rx_payloads_since(&h, rx_count),
        [first_rx.into_bytes(), b"b".to_vec()]
    );
    assert_eq!(state_of(&h), "READY");

    let co_packed_profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*[>#][ \t]*");
    let co_packed_rx = format!("{command}\r\nDevice.DNS.Diagnostics.HostName => a# b");
    bc22_daily_assert_actor_vector(
        &co_packed_profile,
        b"root@t:/# ",
        false,
        false,
        None,
        command,
        co_packed_rx.as_bytes(),
        "Device.DNS.Diagnostics.HostName => a# b",
        bc22_daily_expected(
            "error",
            "Device.DNS.Diagnostics.HostName => a# b",
            true,
            Some("PROMPT_TIMEOUT"),
            Some("NONE"),
            None,
            Some("root@t:/# "),
            false,
            None,
        ),
    );
}

fn bc22_daily_row_004_closed_prefix_prompt_uses_recovery() {
    let prompt = "root@prplOS:/# ";
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "RP 在 READY 後自然 E=∅");
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@prplOS:/# ");
    let command = "printf X";
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let marker = format!("{prompt}\r\n");
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(move |snapshot| snapshot.ends_with(&marker)),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));

    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf X\n");
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@prplOS:/# \r\n");
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("換行封閉的 prefix prompt 已由 completion predicate 分類");
    assert!(!matched, "已換行 prompt 不得成為候選：{snapshot:?}");
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "已換行 prompt 分類為未命中時，命令必須保持 running 等待"
    );
    bc22_assert_zero_decision_meta(&h, &id, "row 004 running");
    h.clock.advance(Duration::from_millis(201));
    h.send_control(ControlEvent::Tick);
    resume_tx.send(()).expect("釋放封閉 prompt snapshot");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "row 004 terminal");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("X\nroot@prplOS:/# \n^C"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(tail["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"), "{tail:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n\x03");
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(actual_rx, b"printf X\r\nX\r\nroot@prplOS:/# \r\n^C\r\nroot@prplOS:/# ");
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_row_009_split_symbol_prompt_preserves_prefix_stdout() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
    let h = ActorRig::new(&profile).ready();
    h.rx.clear();
    let command = "printf BC22_DAILY_PATH";
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (first_event_tx, first_event_rx) = bounded(1);
    let (first_resume_tx, first_resume_rx) = bounded(1);
    let first_watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: first_event_tx,
        resume: first_resume_rx,
        matches: Arc::new(|snapshot| snapshot.ends_with("/ ")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(first_watch.hook()));

    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf BC22_DAILY_PATH\n");
    h.inject_rx_reader_processed(b"printf BC22_DAILY_PATH\r\n/ ");
    let (first_matched, first_snapshot) = first_event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("路徑字元已由 prompt predicate 分類");
    assert!(!first_matched, "單獨 / 不完成：{first_snapshot:?}");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "row 009.01 running");
    h.rx.set_snapshot_wait_decision_hook_for_test(None);
    first_resume_tx.send(()).expect("釋放路徑前綴 snapshot");

    let (last_event_tx, last_event_rx) = bounded(1);
    let (last_resume_tx, last_resume_rx) = bounded(1);
    let last_watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: last_event_tx,
        resume: last_resume_rx,
        matches: Arc::new(|snapshot| snapshot.ends_with("/ # ")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(last_watch.hook()));
    h.inject_rx_reader_processed(b"# ");
    let (last_matched, last_snapshot) = last_event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("完成的 / # 尾端已由 prompt predicate 分類");
    bc22_assert_zero_decision_meta(&h, &id, "row 009.02 pre-commit");
    last_resume_tx.send(()).expect("釋放 / # prompt 分類");
    assert!(last_matched, "完整 / # suffix 應完成：{last_snapshot:?}");

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(
            &["symbol_suffix", "tx_boundary_echo_assumed"],
            true,
            false,
        )),
        &["printf BC22_DAILY_PATH", "/ # "],
        "row 009.02 terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("/ "), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf BC22_DAILY_PATH\n");
    let raw_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(raw_rx, b"printf BC22_DAILY_PATH\r\n/ # ");
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_row_010_unanchored_suffix_after_multiline_output() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
    let command = "printf BC22_DAILY_KERNEL";
    let response = format!("{command}\r\nRESULT:kernel\r\n/ # ");
    bc22_daily_assert_actor_vector(
        &profile,
        b"root@t:/# ",
        true,
        false,
        None,
        command,
        response.as_bytes(),
        "/ # ",
        bc22_daily_expected(
            "done",
            "RESULT:kernel\n/ ",
            false,
            None,
            None,
            None,
            None,
            true,
            Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], true, false)),
        ),
    );
}

fn bc22_daily_row_013_late_rx_does_not_backfill_terminal_stdout() {
    let prompt = "root@Speedport Smart 4 Typ A:~# ";
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
    );
    let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some(prompt),
        "READY 前完整 Speedport prompt 是可信 evidence"
    );
    let command = "printf X";
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf X\n");
    h.inject_rx_reader_processed(format!("{command}\r\n{prompt}").as_bytes());

    let terminal = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &[command, prompt],
        "row 013 terminal",
    );
    assert_eq!(terminal["status"], PyValue::from("done"), "{terminal:?}");
    assert_eq!(terminal["stdout"], PyValue::from(""), "{terminal:?}");
    assert_eq!(terminal["partial"], PyValue::Bool(false), "{terminal:?}");
    assert_eq!(terminal["error_code"], PyValue::Null, "{terminal:?}");
    assert_eq!(terminal["recovery_action"], PyValue::Null, "{terminal:?}");

    h.inject_rx_reader_processed(format!("diagnostic{prompt}").as_bytes());
    assert_eq!(
        h.command_get(&id),
        terminal,
        "已提交的第一個完整 suffix 不得被後到 diagnostic 與 prompt 回填"
    );
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &[command, prompt],
        "row 013 after late RX",
    );
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some(prompt),
        "後到資料不能改寫本命令的 evidence"
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n");
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(
        actual_rx,
        [format!("{command}\r\n{prompt}").as_bytes(), format!("diagnostic{prompt}").as_bytes()]
            .concat(),
        "兩段 RX 都進 WAL，但只用首段 snapshot 決定 stdout"
    );
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_row_014_known_prompt_prefix_without_final_suffix() {
    let prompt = "root@Speedport Smart 4 Typ A:~# ";
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
    );
    let command = "printf BC22_DAILY_MISSING_SUFFIX";
    let response = format!("{command}\r\n{prompt}diagnostic");
    bc22_daily_assert_actor_vector(
        &profile,
        prompt.as_bytes(),
        false,
        false,
        None,
        command,
        response.as_bytes(),
        "diagnostic",
        bc22_daily_expected(
            "error",
            "root@Speedport Smart 4 Typ A:~# diagnostic",
            true,
            Some("PROMPT_TIMEOUT"),
            Some("NONE"),
            None,
            Some(prompt),
            false,
            None,
        ),
    );
}

fn bc22_daily_row_022_greedy_cwd_arrow_known_evidence() {
    let prompt = "root@prplOS:/tmp/a=>b# ";
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*[>#][ \t]*");
    let command = "printf BC22_DAILY_CWD_ARROW_KNOWN";
    let response = format!("{command}\r\n{prompt}");
    bc22_daily_assert_actor_vector(
        &profile,
        prompt.as_bytes(),
        false,
        false,
        None,
        command,
        response.as_bytes(),
        prompt,
        bc22_daily_expected(
            "done",
            "",
            false,
            None,
            None,
            None,
            Some(prompt),
            true,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
        ),
    );
}

// 第 3、4 子向量（多次與混合折行、無 human）保留了未證明的命令樣式內容：依 r2f2d7 不變式 21 與
// 編排者裁決 NR-8，成功結果必須 partial=true（與列 131 一致）。
fn bc22_daily_row_056_exact_vectors() {
    let prompt = b"root@t:/# ";
    let command = format!("echo {} {}", "x".repeat(40), "y".repeat(40));
    let busybox_cut = 5 + 40 + 1;
    let response = format!(
        "{}\r\r\n{}\r\nOUT\r\nroot@t:/# ",
        &command[..busybox_cut],
        &command[busybox_cut..]
    );
    bc22_daily_assert_actor_vector(
        SHELL_PROFILE,
        prompt,
        false,
        false,
        None,
        &command,
        response.as_bytes(),
        "root@t:/# ",
        Bc22DailyExpected {
            status: "done",
            stdout: "OUT",
            partial: false,
            error_code: None,
            recovery_action: None,
            result_tail_error: None,
            evidence: Some("root@t:/# "),
            matched: true,
            rescue: b"",
            meta: Some(Bc22ExpectedMeta::exact_literal_proven()),
        },
    );

    let command = format!("echo {} {}", "x".repeat(74), "y".repeat(20));
    for cut in [5 + 74, 5 + 74 + 1] {
        let wrapped = format!("{} \r{}", &command[..cut], &command[cut..]);
        let response = format!("{wrapped}\r\nOUT\r\nroot@t:/# ");
        bc22_daily_assert_actor_vector(
            SHELL_PROFILE,
            prompt,
            false,
            false,
            None,
            &command,
            response.as_bytes(),
            "root@t:/# ",
            Bc22DailyExpected {
                status: "done",
                stdout: "OUT",
                partial: false,
                error_code: None,
                recovery_action: None,
                result_tail_error: None,
                evidence: Some("root@t:/# "),
                matched: true,
                rescue: b"",
                meta: Some(Bc22ExpectedMeta::exact_literal_proven()),
            },
        );
    }

    let command = format!("echo {} {}", "x".repeat(50), "y".repeat(40));
    let first = &command[..25];
    let second = &command[25..60];
    let third = &command[60..];
    let response = format!("{first}\r\r\n{second}\r\r\n{third}\r\nOUT\r\nroot@t:/# ");
    let expected_stdout = format!("{first}\n{second}\n{third}\nOUT");
    bc22_daily_assert_actor_vector(
        SHELL_PROFILE,
        prompt,
        false,
        false,
        None,
        &command,
        response.as_bytes(),
        "root@t:/# ",
        Bc22DailyExpected {
            status: "done",
            stdout: &expected_stdout,
            partial: true,
            error_code: None,
            recovery_action: None,
            result_tail_error: None,
            evidence: Some("root@t:/# "),
            matched: true,
            rescue: b"",
            meta: Some(Bc22ExpectedMeta::exact_literal(&["unknown_origin"], true)),
        },
    );

    let command = format!("echo {} {} {}", "a".repeat(30), "b".repeat(35), "c".repeat(40));
    let response = format!(
        "{}\r\r\n{} \r{}\r\nOUT\r\nroot@t:/# ",
        &command[..25],
        &command[25..60],
        &command[60..]
    );
    let expected_stdout = format!("{}\n{} {}\nOUT", &command[..25], &command[25..60], &command[60..]);
    bc22_daily_assert_actor_vector(
        SHELL_PROFILE,
        prompt,
        false,
        false,
        None,
        &command,
        response.as_bytes(),
        "root@t:/# ",
        Bc22DailyExpected {
            status: "done",
            stdout: &expected_stdout,
            partial: true,
            error_code: None,
            recovery_action: None,
            result_tail_error: None,
            evidence: Some("root@t:/# "),
            matched: true,
            rescue: b"",
            meta: Some(Bc22ExpectedMeta::exact_literal(&["unknown_origin"], true)),
        },
    );

    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let console = h.attach_pty_console("bc22-daily-no-wrap-source");
    let tx_count = h.wal_tx_payloads().len();
    let command = format!("echo {} {}", "x".repeat(50), "y".repeat(40));
    let first = &command[..65];
    let second = &command[65..];
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");

    let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            deadline_started_tx
                .send(())
                .expect("BC-22 row 56 command deadline 已建立");
        })));
    let id = h.submit_with(&command, |request| request.timeout_s = 0.2);
    wait_tx(&h, format!("{command}\n").as_bytes());
    deadline_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("row 56 FakeClock 推進前 deadline 已建立");

    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(|snapshot| snapshot.ends_with("root@t:/# ")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    let response = format!("{first}\r\n{second}\r\nOUT\r\nroot@t:/# ");
    h.inject_rx_reader_processed(response.as_bytes());
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("row 56 無 wrap source 的尾 prompt 已分類");
    assert!(!matched, "無 wrap source 與 human pending 不得被剝成 echo：{snapshot:?}");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "row 056.05 running");
    h.advance(Duration::from_millis(201));
    resume_tx.send(()).expect("釋放 row 56 無 wrap source 判定");

    let expected_stdout = format!("{first}\n{second}\nOUT");
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "row 056.05 terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        format!("echo HUMAN\n{command}\n").as_bytes(),
        "human TX 與 agent TX 的逐 byte 順序"
    );
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(actual_rx, response.as_bytes());
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_row_057_long_rx_snapshot() {
    let long_stdout = "e".repeat(100_000);
    let response = format!("{long_stdout}\r\nroot@t:/# ");
    let expected = Bc22DailyExpected {
        status: "done",
        stdout: &long_stdout,
        partial: false,
        error_code: None,
        recovery_action: None,
        result_tail_error: None,
        evidence: Some("root@t:/# "),
        matched: true,
        rescue: b"",
        meta: Some(Bc22ExpectedMeta::exact_literal_proven()),
    };
    bc22_daily_assert_actor_vector(
        SHELL_PROFILE,
        b"root@t:/# ",
        false,
        false,
        None,
        "echo x",
        response.as_bytes(),
        "root@t:/# ",
        expected,
    );
}

fn bc22_daily_row_140_human_prompt_then_own_echo() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    h.rx
        .record_human_tx_for_test(b"echo HUMAN_PENDING\n", &*h.clock);
    assert!(h.rx.human_tx_state().pending_human);
    let command = "printf BC22_DAILY_HUMAN_THEN_ECHO";
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let rx = Arc::clone(&h.rx);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(|snapshot| snapshot.ends_with("root@t:/# ")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));

    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf BC22_DAILY_HUMAN_THEN_ECHO\n");
    h.inject_rx_reader_processed(b"root@t:/# ");
    let (matched, first_snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("human prompt 已由 predicate 分類");
    assert!(!matched, "human 單獨 prompt 不得完成：{first_snapshot:?}");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "row 140 running");
    h.rx.set_snapshot_wait_decision_hook_for_test(None);
    resume_tx.send(()).expect("釋放 human prompt snapshot");

    h.inject_rx_reader_processed(
        b"printf BC22_DAILY_HUMAN_THEN_ECHO\r\nX\r\nroot@t:/# ",
    );
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["root@t:/# ", "printf BC22_DAILY_HUMAN_THEN_ECHO", "X"],
        "row 140 terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("X"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf BC22_DAILY_HUMAN_THEN_ECHO\n"
    );
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(
        actual_rx,
        b"root@t:/# printf BC22_DAILY_HUMAN_THEN_ECHO\r\nX\r\nroot@t:/# "
    );
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_background_row(row: u16) {
    let (profile, command, response, response_marker, expected_stdout, expected_capture) = match row {
        142 => (
            SHELL_PROFILE.to_string(),
            "cd /new",
            b"cd /new\r\nroot@t:/new# ".as_slice(),
            "root@t:/new# ",
            "",
            "cd /new\nroot@t:/new# ",
        ),
        143 => (
            SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$"),
            "echo hi",
            b"echo hi\r\nhi\r\nroot@t:/# ".as_slice(),
            "root@t:/# ",
            "hi\nroot@t:/# ",
            "echo hi\nhi\nroot@t:/# ",
        ),
        _ => panic!("未支援的 BC-22 background row: {row}"),
    };
    let h = ActorRig::new_with_hub(&profile).ready();
    let tx_count = h.wal_tx_payloads().len();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let marker = response_marker.to_string();
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(move |snapshot| snapshot.ends_with(&marker)),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    let id = h.submit_with(command, |request| request.mode = "background".into());
    wait_tx(&h, format!("{command}\n").as_bytes());
    h.inject_rx_reader_processed(response);
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("background 收到預期 RX 後，completion predicate 應分類該 snapshot");
    bc22_assert_zero_decision_meta(&h, &id, &format!("row {row} pre-commit"));
    resume_tx.send(()).expect("釋放已分類的 background snapshot");
    assert!(matched, "background prompt 是完成候選：{snapshot:?}");
    let result = h.wait_done(&id);
    let expected_meta = match row {
        142 => Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false),
        143 => Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true),
        _ => unreachable!(),
    };
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(expected_meta),
        &[command, response_marker],
        &format!("row {row} terminal"),
    );
    assert_eq!(result["status"], PyValue::from("done"), "{row}: {result:?}");
    let active_tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 20,
    });
    assert_eq!(active_tail["status"], PyValue::from("active"), "{active_tail:?}");
    let PyValue::List(active_chunks) = &active_tail["chunks"] else {
        panic!("background capture chunks 應為 list：{active_tail:?}");
    };
    let active_text: String = active_chunks.iter().filter_map(PyValue::as_str).collect();
    assert_eq!(active_text, expected_capture);
    assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{result:?}");
    assert_eq!(result["partial"], PyValue::from(row == 143), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes());
    let final_tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 20,
    });
    assert_eq!(final_tail["status"], PyValue::from("active"), "{final_tail:?}");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        if row == 142 { Some("root@t:/# ") } else { None },
        "列 {row}：heuristic／suffix 完成不更新 evidence"
    );
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_background_with_human_prompt_before_tx() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("bc22-daily-background-human");
    let tx_count = h.wal_tx_payloads().len();
    let human_generation = h.rx.human_tx_state().generation;
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");
    // WAL 出現 TX 不代表 human TX observation 已登錄；先等它提交，human 的回覆才會落在 TX 邊界之後。
    // 並且等 human writer 的在途 guard 歸零：guard 仍在途時收到的 prompt 依既有規則不結案。
    h.wait_for("pre-TX human TX observation 已提交且 writer 已回報", |rig| {
        let state = rig.rx.human_tx_state();
        state.generation > human_generation
            && state.pending_human
            && rig.rx.human_in_flight_for_test() == 0
    });
    h.inject_rx_reader_processed(b"echo HUMAN\r\nHUMAN\r\nroot@t:/# ");
    // reader 幾乎隨時都在途（阻塞於下一次 read），「reader idle」不是可等待的事件。這裡等待的是
    // 產品狀態：actor 已完成分派這段 pre-TX human RX 的 watermark，之後才建立 background capture。
    let human_rx_watermark = h.rx.watermark();
    h.wait_for("actor 已分派指定 pre-TX human RX watermark", |rig| {
        rig.actor_probe()
            .last_rx_dispatched()
            .is_some_and(|dispatched| dispatched >= human_rx_watermark)
    });
    assert!(
        !h.rx.human_tx_state().pending_human,
        "pre-TX human prompt 已在 TX 前依原規則結案"
    );

    let command = "echo BACKGROUND";
    let id = h.submit_with(command, |request| request.mode = "background".into());
    wait_tx(&h, b"echo BACKGROUND\n");
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "送出前已收的舊 prompt 不得完成 background command"
    );
    bc22_assert_zero_decision_meta(&h, &id, "row 077 pre-TX human running");
    h.inject_rx_reader_processed(b"echo BACKGROUND\r\nBACKGROUND\r\nroot@t:/# ");

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["echo BACKGROUND", "BACKGROUND", "root@t:/# "],
        "row 077 pre-TX human terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("BACKGROUND"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");

    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 20,
    });
    assert_eq!(tail["status"], PyValue::from("active"), "{tail:?}");
    let PyValue::List(chunks) = &tail["chunks"] else {
        panic!("background capture chunks 應為 list：{tail:?}");
    };
    let capture: String = chunks.iter().filter_map(PyValue::as_str).collect();
    assert_eq!(capture, "echo BACKGROUND\nBACKGROUND\nroot@t:/# ");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo HUMAN\necho BACKGROUND\n",
        "背景完成判定不增加 TX"
    );
    assert_eq!(state_of(&h), "READY");
}

#[test]
fn bc22_daily_row_077_post_tx_human_prompt() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("bc22-daily-row-077-post-tx-human");
    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");
    h.wait_for("human TX observation 已提交並等待 post-TX prompt", |rig| {
        rig.rx.human_tx_state().pending_human
    });

    let command = "echo BACKGROUND";
    let id = h.submit_with(command, |request| request.mode = "background".into());
    wait_tx(&h, b"echo BACKGROUND\n");
    let (prompt_event_tx, prompt_event_rx) = bounded(1);
    let (resume_prompt_tx, resume_prompt_rx) = bounded(1);
    let prompt_watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: prompt_event_tx,
        resume: resume_prompt_rx,
        matches: Arc::new(|snapshot| snapshot.ends_with("root@t:/# ")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(prompt_watch.hook()));
    h.inject_rx_reader_processed(b"root@t:/# ");
    let (prompt_matched, prompt) = prompt_event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("TX 後 human prompt 已由 completion predicate 分類");
    assert!(!prompt_matched, "human prompt 不得完成 background command：{prompt:?}");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "row 077 post-TX human running");
    let (barrier_tx, barrier_rx) = bounded(1);
    h.data_sender()
        .send(DataEvent::TestBarrier { reply: barrier_tx })
        .expect("排入 post-TX human prompt barrier");
    barrier_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("post-TX human prompt effects 已處理");

    let (response_event_tx, response_event_rx) = bounded(1);
    let (resume_response_tx, resume_response_rx) = bounded(1);
    let response_watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: response_event_tx,
        resume: resume_response_rx,
        matches: Arc::new(|snapshot| {
            snapshot.contains("echo BACKGROUND") && snapshot.ends_with("root@t:/# ")
        }),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(response_watch.hook()));
    resume_prompt_tx
        .send(())
        .expect("釋放 TX 後前置 prompt 的分類事件");

    h.inject_rx_reader_processed(b"echo BACKGROUND\r\nBACKGROUND\r\nroot@t:/# ");
    let (response_matched, response) = response_event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command echo 與完成 prompt 已由 completion predicate 分類");
    assert!(response_matched, "自身 echo 與 prompt 應完成命令：{response:?}");
    bc22_assert_zero_decision_meta(&h, &id, "row 077 post-TX human pre-commit");
    resume_response_tx
        .send(())
        .expect("釋放 background 完成候選");

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["root@t:/# ", "echo BACKGROUND", "BACKGROUND"],
        "row 077 post-TX human terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["execution_mode"], PyValue::from("background"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("BACKGROUND"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 20,
    });
    let PyValue::List(chunks) = &tail["chunks"] else {
        panic!("background capture chunks 應為 list：{tail:?}");
    };
    let joined: String = chunks.iter().filter_map(PyValue::as_str).collect();
    assert_eq!(
        joined,
        "root@t:/# echo BACKGROUND\nBACKGROUND\nroot@t:/# "
    );
    assert_eq!(tail["status"], PyValue::from("active"), "{tail:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo HUMAN\necho BACKGROUND\n"
    );
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_stale_rx_row_144() {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:root@t:/# |looks# )",
    );
    let h = ActorRig::new(&profile).ready();
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# "),
        "列 144 依共同前提保留 READY evidence P"
    );
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let command = "printf BC22_DAILY_STALE_RX";
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf BC22_DAILY_STALE_RX\n");
    let (evaluated_rx, resume_evaluated_tx) = pause_on_snapshot_evaluated(&h.rx, |snapshot| {
        snapshot.text.ends_with("looks# ")
    });
    h.inject_rx_reader_processed(b"\r\nlooks# ");
    evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第一個 heuristic snapshot 已評估、尚未通過 stale 檢查");
    bc22_assert_zero_decision_meta(&h, &id, "row 144 pre-stale");

    let (event_tx, event_rx) = bounded(1);
    let (resume_decision_tx, resume_decision_rx) = bounded(1);
    let rx = Arc::clone(&h.rx);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&rx),
        events: event_tx,
        resume: resume_decision_rx,
        matches: Arc::new(|snapshot| snapshot.contains("looks# more")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    h.inject_rx_reader_processed(b"more");
    resume_evaluated_tx
        .send(())
        .expect("釋放尾行改變前的 heuristic snapshot");
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("修改後的尾行已重新分類");
    assert!(!matched, "stale heuristic 不得提交：{snapshot:?}");
    resume_decision_tx
        .send(())
        .expect("釋放重新分類後的 snapshot");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "row 144 running");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    h.clock.advance(Duration::from_millis(201));
    h.send_control(ControlEvent::Tick);

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "row 144 terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("looks# more"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf BC22_DAILY_STALE_RX\n");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_stale_human_row_145() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let command = "printf BC22_DAILY_HUMAN_STALE";
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf BC22_DAILY_HUMAN_STALE\n");
    let (evaluated_rx, resume_evaluated_tx) = pause_on_snapshot_evaluated(&h.rx, |snapshot| {
        snapshot.text.ends_with("root@t:/new# ")
    });
    h.inject_rx_reader_processed(b"X\r\nroot@t:/new# ");
    evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("無 human 時 heuristic 候選已評估、尚未通過 stale 檢查");
    bc22_assert_zero_decision_meta(&h, &id, "row 145 pre-stale");
    h.rx.record_human_tx_for_test(b"echo HUMAN_PENDING\n", &*h.clock);

    let (event_tx, event_rx) = bounded(1);
    let (resume_decision_tx, resume_decision_rx) = bounded(1);
    let rx = Arc::clone(&h.rx);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&rx),
        events: event_tx,
        resume: resume_decision_rx,
        matches: Arc::new(|snapshot| snapshot.ends_with("root@t:/new# ")),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    resume_evaluated_tx
        .send(())
        .expect("釋放 human guard 出現前的舊 heuristic snapshot");
    let (matched, snapshot) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("human guard 出現後的 snapshot 已重新分類");
    assert!(!matched, "human guard 必須使 stale 候選失效：{snapshot:?}");
    resume_decision_tx
        .send(())
        .expect("釋放 human guard 下的 snapshot");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "row 145 running");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    h.clock.advance(Duration::from_millis(201));
    h.send_control(ControlEvent::Tick);

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "row 145 terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("X\nroot@t:/new# "), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf BC22_DAILY_HUMAN_STALE\n");
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
    assert_eq!(state_of(&h), "READY");
}

fn bc22_daily_row_003_human_contexts_preserve_pending() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let response = b"\r\nX\r\nroot@prplOS:/# ";

    for context in ["pending", "in_flight", "submit_pending"] {
        let h = ActorRig::new(&profile).ready_with_prompt(b"root@prplOS:/# ");
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test(),
            None,
            "{context}: RP 在 READY 後自然 E=∅（不呼叫 rx.clear()，前線上=A 真實行首已知）"
        );
        h.dev
            .on_tx_reply(b"\x03", b"^C\r\nroot@prplOS:/# ");
        let in_flight = (context == "in_flight").then(|| h.rx.begin_human_submit());
        if context == "in_flight" {
            assert_eq!(h.rx.human_in_flight_for_test(), 1, "{context}: 起點 in-flight guard");
        }
        if context == "pending" {
            h.rx
                .record_human_tx_for_test(b"echo HUMAN_PENDING\n", &*h.clock);
            assert!(h.rx.human_tx_state().pending_human, "{context}: 起點 pending_human");
        }
        let entering_wait = if context == "submit_pending" {
            let (entered_tx, entered_rx) = bounded(1);
            let (resume_tx, resume_rx) = bounded(1);
            h.rx
                .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
                    entered_tx.send(()).expect("row 03 submit-pending wait entered");
                    resume_rx.recv().expect("row 03 submit-pending wait released");
                })));
            Some((entered_rx, resume_tx))
        } else {
            None
        };

        let (event_tx, event_rx) = bounded(1);
        let (resume_decision_tx, resume_decision_rx) = bounded(1);
        let marker = "root@prplOS:/# ".to_string();
        let watch = Arc::new(Bc22DailyDecisionWatch {
            rx: Arc::clone(&h.rx),
            events: event_tx,
            resume: resume_decision_rx,
            matches: Arc::new(move |snapshot| snapshot.ends_with(&marker)),
        });

        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_with("printf X", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf X\n");

        if let Some((entered_rx, resume_enter_tx)) = entering_wait {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("row 03 submit-pending command entered completion wait");
            // 在命令自身 TX 的 TxSubmitPendingGuard 釋放並進入等待後，才打開 tx_submit_pending，
            // 並放行 waiter 進入等待迴圈，確保 RX 到達當下 tx_submit_pending 真實為 true。
            h.rx.set_tx_submit_pending_for_test(true);
            assert!(
                h.rx.snapshot_from(0).tx_submit_pending,
                "{context}: 進入等待後 tx_submit_pending 必須為 true"
            );
            resume_enter_tx
                .send(())
                .expect("release row 03 submit-pending wait");
            h.inject_rx_reader_processed(response);
            assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "{context}");
            assert!(
                h.rx.snapshot_from(0).tx_submit_pending,
                "{context}: prefix prompt RX 到達時不得清除 tx_submit_pending"
            );
            h.rx
                .record_human_tx_for_test(b"echo HUMAN_PENDING\n", &*h.clock);
            assert!(
                h.rx.human_tx_state().pending_human,
                "{context}: 已登錄 human pending"
            );
            h.rx
                .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
            h.rx.set_tx_submit_pending_for_test(false);
        } else {
            h.rx
                .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
            h.inject_rx_reader_processed(response);
        }

        let (matched, snapshot) = event_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("row 03 RX snapshot classified under the human guard");
        assert!(!matched, "human pending/in-flight must reject prefix fallback: {snapshot:?}");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "{context}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 003 running ({context})"));
        match context {
            "pending" | "submit_pending" => {
                assert!(
                    h.rx.human_tx_state().pending_human,
                    "{context}: prefix prompt RX 不得清除 pending_human"
                );
            }
            "in_flight" => {
                assert_eq!(
                    h.rx.human_in_flight_for_test(),
                    1,
                    "{context}: prefix prompt RX 不得清除 in-flight guard"
                );
            }
            _ => unreachable!(),
        }
        if !matched {
            h.clock.advance(Duration::from_millis(201));
            h.send_control(ControlEvent::Tick);
        }
        resume_decision_tx
            .send(())
            .expect("release row 03 completion decision");

        let result = h.wait_done(&id);
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 003 terminal ({context})"));
        assert_eq!(result["status"], PyValue::from("error"), "{context}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from("\nX\nroot@prplOS:/# "), "{context}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(true), "{context}: {result:?}");
        assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{context}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{context}: {result:?}");
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf X\n",
            "{context}: pending human suppresses rescue TX"
        );
        assert_eq!(
            wal_rx_payloads_since(&h, rx_count),
            [response.to_vec()],
            "{context}: RX bytes remain exact"
        );
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "{context}");
        assert_eq!(state_of(&h), "READY", "{context}");
        if context == "in_flight" {
            assert_eq!(
                h.rx.human_in_flight_for_test(),
                1,
                "{context}: timeout 結束前 guard 尚未釋放，in_flight 仍為 1"
            );
        }
        drop(in_flight);
        if context == "in_flight" {
            assert_eq!(h.rx.human_in_flight_for_test(), 0, "{context}: drop guard 後歸零");
        }
    }
}

/// 列 001 的獨立精確向量（保留指定保護測試 `i294_r2_echo_line_start_prefix_prompt_completes_without_rescue` 本體不動）：
/// 1) 001.02：RP、前=A（不呼叫 `rx.clear()`，真實行首已知）、E=∅、`e+x+A` → `D("X")`、`reasons=[regex_only]`；
/// 2) 001.01 伴隨 META 驗證：重播保護測試 `rx.clear()`＋分包 RX，驗證 `reasons=[regex_only, tx_boundary_echo_assumed]`。
fn bc22_daily_row_001_exact_vector() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    bc22_daily_assert_actor_vector(
        &profile,
        b"root@prplOS:/# ",
        false,
        false,
        None,
        "printf X",
        b"printf X\r\nX\r\nroot@prplOS:/# ",
        "root@prplOS:/# ",
        bc22_daily_expected(
            "done",
            "X",
            false,
            None,
            None,
            None,
            None,
            true,
            Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
        ),
    );
    // 001.01 保護測試本體不動；此處以同刺激重播驗證其 clear 後採 TX 邊界 echo 假設之 META（running=0, terminal=1）
    bc22_daily_assert_actor_vector(
        &profile,
        b"root@prplOS:/# ",
        true,
        true,
        None,
        "printf P7_COM_OK",
        b"printf P7_COM_OK\r\nP7_COM_OK\r\nroot@prplOS:/# ",
        "root@prplOS:/# ",
        bc22_daily_expected(
            "done",
            "P7_COM_OK",
            false,
            None,
            None,
            None,
            None,
            true,
            Some(Bc22ExpectedMeta::regex_tail(
                &["regex_only", "tx_boundary_echo_assumed"],
                true,
                false,
            )),
        ),
    );
}

/// 列 002 的獨立精確向量（保留既有回歸測試本體不動）：
/// RP、前=A（不呼叫 `rx.clear()`，真實行首已知）、E=∅、無 echo `n+x+A` → `D("X")`、完整 tuple、E=∅、TX／RX WAL、READY。
fn bc22_daily_row_002_exact_vector() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    bc22_daily_assert_actor_vector(
        &profile,
        b"root@prplOS:/# ",
        false,
        false,
        None,
        "printf X",
        b"\r\nX\r\nroot@prplOS:/# ",
        "root@prplOS:/# ",
        bc22_daily_expected(
            "done",
            "X",
            false,
            None,
            None,
            None,
            None,
            true,
            Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
        ),
    );
}

/// 列 012 的獨立精確向量：同時覆蓋非 NUL（`diagnostic`）與 NUL（`diagnostic\0`）變體，
/// 補齊 error_code、recovery_action、E=S→S、救援 TX=0、RX WAL 與 session=READY 斷言。
fn bc22_daily_row_012_exact_vectors() {
    let prompt = "root@Speedport Smart 4 Typ A:~# ";
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
    );
    for (label, suffix_payload) in [("plain", "diagnostic"), ("nul", "diagnostic\0")] {
        let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some(prompt),
            "row 012 ({label}) 起點 E=S"
        );
        let command = "printf BC22_STALE_SUFFIX";
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let prompt_at_start = prompt.to_string();
        let id = h.submit_ok(command);
        wait_tx(&h, b"printf BC22_STALE_SUFFIX\n");
        let (evaluated_rx, resume_tx) = pause_on_snapshot_evaluated(&h.rx, move |snapshot| {
            snapshot.text.contains(command) && snapshot.text.ends_with(&prompt_at_start)
        });
        let first_chunk = format!("{command}\r\n{prompt}");
        let second_chunk = format!("{suffix_payload}{prompt}");
        h.inject_rx_reader_processed(first_chunk.as_bytes());
        let first_snapshot = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("第一個 suffix snapshot 已由命令路徑判定");
        assert!(first_snapshot.ends_with(prompt), "{label}: {first_snapshot:?}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 012 pre-stale ({label})"));
        h.inject_rx_reader_processed(second_chunk.as_bytes());
        resume_tx.send(()).expect("釋放第一個 snapshot，觸發 stale 重查");

        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &[command, prompt, suffix_payload],
            &format!("row 012 terminal ({label})"),
        );
        assert_eq!(result["status"], PyValue::from("done"), "row 012 ({label}): {result:?}");
        assert_eq!(
            result["stdout"],
            PyValue::from(format!("{prompt}{suffix_payload}")),
            "row 012 ({label}): 必須以同一有效 snapshot 的最後 S 裁切"
        );
        assert_eq!(result["partial"], PyValue::Bool(false), "row 012 ({label}): {result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "row 012 ({label}): {result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "row 012 ({label}): {result:?}");
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some(prompt),
            "row 012 ({label}) 結束 E=S"
        );
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf BC22_STALE_SUFFIX\n",
            "row 012 ({label}) 救援 TX=0"
        );
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
            .into_iter()
            .flatten()
            .collect();
        let expected_rx = format!("{first_chunk}{second_chunk}");
        assert_eq!(actual_rx, expected_rx.as_bytes(), "row 012 ({label}) RX WAL");
        assert_eq!(state_of(&h), "READY", "row 012 ({label})");
    }
}

/// 列 019.01～019.05 的獨立精確向量：全部以設計表規定的 RG=`(?m)^.*[>#][ \t]*` 與 E=P 執行，
/// 補齊 error_code、recovery_action、E=P→P、救援 TX=0、RX WAL 與 session=READY 斷言。
fn bc22_daily_row_019_exact_vectors() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*[>#][ \t]*");

    // 019.01: row 15 後補 `\r\nDevice.DNS.Diagnostics.HostName => 1\r\nP`
    {
        let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        let command = "obuspa -c get Device.DNS.Diagnostics.";
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_with(command, |request| request.timeout_s = 2.0);
        wait_tx(&h, format!("{command}\n").as_bytes());
        let chunk1 = format!("{command}\r\nDevice.DNS.Diagnostics.NumberOfRepetitions => 0\r\n");
        let chunk2 = "Device.DNS.Diagnostics.DNSServer => ";
        let chunk3 = "\r\nDevice.DNS.Diagnostics.HostName => 1\r\nroot@t:/# ";
        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, chunk2);
        h.inject_rx_reader_processed(chunk1.as_bytes());
        h.inject_rx_reader_processed(chunk2.as_bytes());
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("019.01 中途分類");
        assert!(!matched, "019.01: 箭頭尾行不得提前完成");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &id, "row 019.01 running");
        resume.send(()).expect("釋放 019.01 中途分類");

        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, "root@t:/# ");
        h.inject_rx_reader_processed(chunk3.as_bytes());
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("019.01 尾 prompt 分類");
        assert!(matched, "019.01: 補上真 prompt 應完成");
        bc22_assert_zero_decision_meta(&h, &id, "row 019.01 pre-commit");
        resume.send(()).expect("釋放 019.01 尾 prompt 分類");

        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &[command, "Device.DNS.Diagnostics.HostName => 1", "root@t:/# "],
            "row 019.01 terminal",
        );
        bc22_daily_assert_done_tuple(
            "019.01",
            matched,
            &result,
            "Device.DNS.Diagnostics.NumberOfRepetitions => 0\n\
Device.DNS.Diagnostics.DNSServer => \n\
Device.DNS.Diagnostics.HostName => 1",
        );
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes());
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(actual_rx, format!("{chunk1}{chunk2}{chunk3}").as_bytes());
        assert_eq!(state_of(&h), "READY");
    }

    // 019.02: row 16 分段 `=> ` + `8` + `\r\nP`
    {
        let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        let command = "obuspa -c get Device.DNS.Diagnostics.DNSServer";
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_with(command, |request| request.timeout_s = 2.0);
        wait_tx(&h, format!("{command}\n").as_bytes());
        let chunk1 = format!("{command}\r\nDevice.DNS.Diagnostics.DNSServer => ");
        let chunk2 = "8";
        let chunk3 = "\r\nroot@t:/# ";
        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, "DNSServer => ");
        h.inject_rx_reader_processed(chunk1.as_bytes());
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("019.02 第一段分類");
        assert!(!matched, "019.02 第一段不得完成");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &id, "row 019.02 chunk1 running");
        resume.send(()).expect("釋放 019.02 第一段分類");

        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, "DNSServer => 8");
        h.inject_rx_reader_processed(chunk2.as_bytes());
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("019.02 第二段分類");
        assert!(!matched, "019.02 第二段不得完成");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &id, "row 019.02 chunk2 running");
        resume.send(()).expect("釋放 019.02 第二段分類");

        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, "root@t:/# ");
        h.inject_rx_reader_processed(chunk3.as_bytes());
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("019.02 尾 prompt 分類");
        assert!(matched, "019.02 補上真 prompt 應完成");
        bc22_assert_zero_decision_meta(&h, &id, "row 019.02 pre-commit");
        resume.send(()).expect("釋放 019.02 尾 prompt 分類");

        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &[command, "Device.DNS.Diagnostics.DNSServer => 8", "root@t:/# "],
            "row 019.02 terminal",
        );
        bc22_daily_assert_done_tuple("019.02", matched, &result, "Device.DNS.Diagnostics.DNSServer => 8");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes());
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(actual_rx, format!("{chunk1}{chunk2}{chunk3}").as_bytes());
        assert_eq!(state_of(&h), "READY");
    }

    // 019.03 (row 17) & 019.04 (row 18b)
    for (label, command, output) in [
        (
            "019.03",
            "obuspa -c get Device.DNS.Diagnostics.DNSServer",
            "Device.DNS.Diagnostics.DNSServer => 8",
        ),
        (
            "019.04",
            "obuspa -c get Device.DNS.Diagnostics.HostName",
            "Device.DNS.Diagnostics.HostName => a# b",
        ),
    ] {
        let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_with(command, |request| request.timeout_s = 2.0);
        wait_tx(&h, format!("{command}\n").as_bytes());
        let chunk1 = format!("{command}\r\n{output}");
        let chunk2 = "\r\nroot@t:/# ";
        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, output);
        h.inject_rx_reader_processed(chunk1.as_bytes());
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("019 合包段分類");
        assert!(!matched, "{label}: 未補真 prompt 前不得完成");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "{label}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row {label} running"));
        resume.send(()).expect("釋放 019 合包段分類");

        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, "root@t:/# ");
        h.inject_rx_reader_processed(chunk2.as_bytes());
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("019 尾 prompt 分類");
        assert!(matched, "{label}: 補上真 prompt 應完成");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row {label} pre-commit"));
        resume.send(()).expect("釋放 019 尾 prompt 分類");

        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &[command, output, "root@t:/# "],
            &format!("row {label} terminal"),
        );
        bc22_daily_assert_done_tuple(label, matched, &result, output);
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes());
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(actual_rx, format!("{chunk1}{chunk2}").as_bytes());
        assert_eq!(state_of(&h), "READY");
    }

    // 019.05: split `=> a# ` 先到提早完成，補齊 E=P→P 與三段 RX WAL 斷言
    {
        let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        let command = "obuspa -c get Device.DNS.Diagnostics.HostName";
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_ok(command);
        wait_tx(&h, format!("{command}\n").as_bytes());
        let chunk1 = format!("{command}\r\nDevice.DNS.Diagnostics.HostName => a# ");
        let (matched_rx, resume_matched_tx) = pause_on_snapshot_match(&h.rx, |snapshot| {
            snapshot.text.ends_with("Device.DNS.Diagnostics.HostName => a# ")
        });
        h.inject_rx_reader_processed(chunk1.as_bytes());
        let matched_text = matched_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("019.05 split 正式匹配");
        assert!(matched_text.ends_with("Device.DNS.Diagnostics.HostName => a# "));
        bc22_assert_zero_decision_meta(&h, &id, "row 019.05 pre-commit");
        resume_matched_tx.send(()).expect("釋放 019.05 split 判定");
        let terminal = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
            &[command, "Device.DNS.Diagnostics.HostName => a# "],
            "row 019.05 terminal",
        );
        bc22_daily_assert_done_tuple("019.05", true, &terminal, "");
        h.inject_rx_reader_processed(b"b");
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        assert_eq!(h.command_get(&id), terminal, "019.05: 後到 RX 不回填");
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
            &[command, "Device.DNS.Diagnostics.HostName => a# "],
            "row 019.05 after late RX",
        );
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes());
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(actual_rx, format!("{chunk1}b\r\nroot@t:/# ").as_bytes());
        assert_eq!(state_of(&h), "READY");
    }
}

/// 列 020 的獨立精確向量：RP、前=A、E=∅、`e+"root@prplOS:/tmp/a=>b# "` → `D("")`、
/// 補齊 error_code、recovery_action、E=∅、救援 TX=0、RX WAL 與 session=READY 斷言。
fn bc22_daily_row_020_exact_vector() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    bc22_daily_assert_actor_vector(
        &profile,
        b"root@prplOS:/# ",
        false,
        false,
        None,
        "printf X",
        b"printf X\r\nroot@prplOS:/tmp/a=>b# ",
        "root@prplOS:/tmp/a=>b# ",
        bc22_daily_expected(
            "done",
            "",
            false,
            None,
            None,
            None,
            None,
            true,
            Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
        ),
    );
}

/// 列 024 的獨立精確向量：arrow regex、clear 後 E=∅、`printf PATH\r\nPath => ` → `U("Path => ")`、
/// 補齊 RX WAL 與 session=READY 斷言。
fn bc22_daily_row_024_exact_vector() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^.*=>[ \t]*$");
    bc22_daily_assert_actor_vector(
        &profile,
        b"Path => ",
        true,
        true,
        None,
        "printf PATH",
        b"printf PATH\r\nPath => ",
        "Path => ",
        bc22_daily_expected(
            "error",
            "Path => ",
            true,
            Some("PROMPT_TIMEOUT"),
            Some("NONE"),
            None,
            None,
            false,
            None,
        ),
    );
}

/// 列 030 的獨立精確向量：RP、前=A、自然 E=∅（無 clear）、`e+x+A+"extra"` → `U("X\n"+A+"extra")`、
/// 補齊 E=∅→∅、救援 TX=0、RX WAL 與 session=READY 斷言。
fn bc22_daily_row_030_exact_vector() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    bc22_daily_assert_actor_vector(
        &profile,
        b"root@prplOS:/# ",
        false,
        false,
        None,
        "printf X",
        b"printf X\r\nX\r\nroot@prplOS:/# extra",
        "root@prplOS:/# extra",
        bc22_daily_expected(
            "error",
            "X\nroot@prplOS:/# extra",
            true,
            Some("PROMPT_TIMEOUT"),
            Some("NONE"),
            None,
            None,
            false,
            None,
        ),
    );
}

/// 列 041.01（silence timeout）與 041.02（absolute deadline）的獨立精確向量：
/// RB、前=P、E=P、`e+"candidate "+N` → `D("")`（兩期限設定皆不等到 timeout），補齊 RX WAL 與 session=READY。
fn bc22_daily_row_041_exact_vectors() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", BC22_DAILY_RB);
    for (label, silence_entry) in [("041.01 silence", true), ("041.02 absolute", false)] {
        let h = ActorRig::new(&profile).ready();
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "), "{label}");
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let command = "printf X";
        let id = h.submit_with(command, |request| {
            request.timeout_s = 0.2;
            if silence_entry {
                request.expected_duration_s = Some(1.0);
            }
        });
        wait_tx(&h, b"printf X\n");
        let (evaluated_rx, resume_tx) =
            bc22_daily_wait_for_snapshot_classification(&h, "candidate root@new:/# ");
        h.inject_rx_reader_processed(b"printf X\r\ncandidate root@new:/# ");
        let (matched, evaluated) = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("row 041 候選 snapshot 已分類");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row {label} pre-commit"));
        if !matched {
            h.advance(Duration::from_millis(if silence_entry { 1_001 } else { 201 }));
        }
        resume_tx.send(()).expect("釋放 row 041 候選 snapshot");
        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
            &[command, "candidate root@new:/# "],
            &format!("row {label} terminal"),
        );
        assert!(evaluated.ends_with("candidate root@new:/# "), "{label}: {evaluated:?}");
        bc22_daily_assert_done_tuple(label, matched, &result, "");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "), "{label}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n", "{label}");
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(actual_rx, b"printf X\r\ncandidate root@new:/# ", "{label}");
        assert_eq!(state_of(&h), "READY", "{label}");
    }
}

/// 列 045 的獨立精確向量（保留指定保護測試 `i271_complete_echo_prefix_updates_changed_prompt_evidence` 本體不動）：
/// 直接斷言第一筆 `cd /new` 後 E 由 `root@t:/# ` 更新為 `root@new:/# `、第二筆 `printf abc` 得 `D("abc")`，
/// 以及兩筆完整 tuple、TX、RX WAL 與 session=READY。
fn bc22_daily_row_045_exact_vector() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", BC22_DAILY_RB);
    let h = ActorRig::new(&profile).ready();
    assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
    h.inject_rx_reader_processed(b"\r\n");
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();

    let (matched, cd_result) = bc22_daily_run_command_step(
        &h,
        "cd /new",
        b"root@new:/# cd /new\r\nroot@new:/# ",
        Some(Bc22ExpectedMeta::mutual_echo_proven()),
    );
    bc22_daily_assert_done_tuple("row 045 cd /new", matched, &cd_result, "");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@new:/# "),
        "row 045: 新前綴互證必須直接更新 evidence 為 N"
    );
    assert_eq!(state_of(&h), "READY");

    let (matched, inline_result) = bc22_daily_run_command_step(
        &h,
        "printf abc",
        b"printf abc\r\nabcroot@new:/# ",
        Some(Bc22ExpectedMeta::exact_literal_proven()),
    );
    bc22_daily_assert_done_tuple("row 045 printf abc", matched, &inline_result, "abc");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@new:/# ")
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"cd /new\nprintf abc\n");
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
    assert_eq!(
        actual_rx,
        b"root@new:/# cd /new\r\nroot@new:/# printf abc\r\nabcroot@new:/# "
    );
    assert_eq!(state_of(&h), "READY");
}

/// 列 046.01（clear）與 046.02（READY rejected）的獨立精確序列：
/// 補齊每筆 error_code、recovery_action、E 精確值（None → None → Some(P) → Some(P)）、RX WAL 與 session=READY。
fn bc22_daily_row_046_exact_sequences() {
    for kind in ["clear", "READY rejected"] {
        let h = i294_r3_no_evidence_rig(kind);
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "row 046 ({kind}) 起點 E=∅");
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let steps = [
            (
                "printf R2_NO_ECHO",
                b"NO ECHO\r\nroot@t:/# ".as_slice(),
                "NO ECHO",
                None,
                Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false),
            ),
            (
                "printf R2_ECHO_ONE",
                b"printf R2_ECHO_ONE\r\nECHO ONE\r\nroot@t:/# ".as_slice(),
                "ECHO ONE",
                Some("root@t:/# "),
                Bc22ExpectedMeta::mutual_echo_proven(),
            ),
            (
                "printf R2_ECHO_TWO",
                b"printf R2_ECHO_TWO\r\nECHO TWO\r\nroot@t:/# ".as_slice(),
                "ECHO TWO",
                Some("root@t:/# "),
                Bc22ExpectedMeta::exact_literal_proven(),
            ),
        ];
        let mut expected_rx = Vec::new();
        for (index, (command, raw, stdout, expected_evidence, expected_meta)) in
            steps.into_iter().enumerate()
        {
            let (matched, result) =
                bc22_daily_run_command_step(&h, command, raw, Some(expected_meta));
            bc22_daily_assert_done_tuple(&format!("row 046 ({kind}) #{index}"), matched, &result, stdout);
            assert_eq!(
                h.rx.prompt_evidence_literal_for_test().as_deref(),
                expected_evidence,
                "row 046 ({kind}) #{index} evidence 精確值"
            );
            assert_eq!(state_of(&h), "READY", "row 046 ({kind}) #{index}");
            expected_rx.extend_from_slice(raw);
        }
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf R2_NO_ECHO\nprintf R2_ECHO_ONE\nprintf R2_ECHO_TWO\n",
            "row 046 ({kind}) 救援 TX=0"
        );
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(actual_rx, expected_rx, "row 046 ({kind}) RX WAL");
    }
}

/// 列 047 的獨立精確向量（clear／READY rejected／profile／takeover 四種 barrier）：
/// 補齊每筆 error_code=null、recovery_action=null、E=∅→P→P→P、RX WAL 與 session=READY。
fn bc22_daily_row_047_exact_vectors() {
    for kind in ["clear", "READY rejected", "profile", "takeover"] {
        let h = i294_r3_no_evidence_rig(kind);
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "row 047 ({kind}) 起點 E=∅");
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let mut expected_tx = Vec::new();
        let mut expected_rx = Vec::new();
        for index in 0..3 {
            let command = format!("printf R3_BARE_{index}");
            let stdout = format!("BARE {index}");
            let raw = format!("{command}\r\n{stdout}\r\nroot@t:/# ");
            expected_tx.extend_from_slice(format!("{command}\n").as_bytes());
            expected_rx.extend_from_slice(raw.as_bytes());
            let expected_meta = if index == 0 {
                Bc22ExpectedMeta::mutual_echo_proven()
            } else {
                Bc22ExpectedMeta::exact_literal_proven()
            };
            let (matched, result) =
                bc22_daily_run_command_step(&h, &command, raw.as_bytes(), Some(expected_meta));
            bc22_daily_assert_done_tuple(&format!("row 047 ({kind}) #{index}"), matched, &result, &stdout);
            assert_eq!(
                h.rx.prompt_evidence_literal_for_test().as_deref(),
                Some("root@t:/# "),
                "row 047 ({kind}) #{index} E=P"
            );
            assert_eq!(state_of(&h), "READY", "row 047 ({kind}) #{index}");
        }
        assert_eq!(wal_tx_bytes_since(&h, tx_count), expected_tx, "row 047 ({kind}) TX");
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(actual_rx, expected_rx, "row 047 ({kind}) RX WAL");
    }
}

/// 列 048.01～048.05 的獨立精確向量：補齊 session=READY、RX WAL 與 048.05 第二筆完整 tuple 斷言。
fn bc22_daily_row_048_exact_vectors() {
    for kind in ["clear", "READY rejected", "profile", "takeover"] {
        let h = i294_r3_no_evidence_rig(kind);
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "row 048 ({kind})");
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_with("printf R3_HUMAN_PREFIX", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf R3_HUMAN_PREFIX\n");
        h.rx
            .record_human_tx_for_test(b"echo R3_HUMAN\n", &*h.clock);
        let (rx_ev, resume) =
            bc22_daily_wait_for_snapshot_classification(&h, "HUMAN PREFIX\r\nroot@t:/# ");
        h.inject_rx_reader_processed(b"printf R3_HUMAN_PREFIX\r\nHUMAN PREFIX\r\nroot@t:/# ");
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("row 048 分類");
        assert!(!matched, "row 048 ({kind}): human guard 下不得完成");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "row 048 ({kind})");
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 048 running ({kind})"));
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
        resume.send(()).expect("釋放 row 048 分類");

        let result = h.wait_done(&id);
        bc22_assert_zero_decision_meta(&h, &id, &format!("row 048 terminal ({kind})"));
        assert_eq!(result["status"], PyValue::from("error"), "row 048 ({kind}): {result:?}");
        assert_eq!(
            result["stdout"],
            PyValue::from("HUMAN PREFIX\nroot@t:/# "),
            "row 048 ({kind}): {result:?}"
        );
        assert_eq!(result["partial"], PyValue::Bool(true), "row 048 ({kind}): {result:?}");
        assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "row 048 ({kind}): {result:?}");
        assert_eq!(result["recovery_action"], PyValue::from("NONE"), "row 048 ({kind}): {result:?}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf R3_HUMAN_PREFIX\n", "row 048 ({kind})");
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(
            actual_rx,
            b"printf R3_HUMAN_PREFIX\r\nHUMAN PREFIX\r\nroot@t:/# ",
            "row 048 ({kind}) RX WAL"
        );
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None, "row 048 ({kind})");
        assert_eq!(state_of(&h), "READY", "row 048 ({kind})");
    }

    // 048.05: R4 真實 human writer effect guard + 釋放後第二筆完整斷言
    {
        let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
        let console = h.attach_pty_console("bc22-row-048-05-r4");
        h.rx.clear();
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
        let human_generation = h.rx.human_tx_state().generation;
        let (pump_paused_tx, pump_paused_rx) = bounded(1);
        let (release_pump_tx, release_pump_rx) = bounded(1);
        h.rx
            .set_human_pump_before_take_hook_for_test(Some(Arc::new(move || {
                pump_paused_tx.send(()).expect("048.05 human job 到達 writer 前屏障");
                release_pump_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("048.05 釋放 human pump");
            })));
        console.push_input(b"echo R4_HUMAN\n");
        pump_paused_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("048.05 真實 HumanTx effect 已建立 guard");
        assert_eq!(h.rx.human_in_flight_for_test(), 1);

        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let id = h.submit_with("printf R4_GUARDED", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf R4_GUARDED\n");
        let (rx_ev, resume) =
            bc22_daily_wait_for_snapshot_classification(&h, "GUARDED\r\nroot@t:/# ");
        h.inject_rx_reader_processed(b"printf R4_GUARDED\r\nGUARDED\r\nroot@t:/# ");
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("048.05 第一筆分類");
        assert!(!matched, "048.05: human effect guard 在途時不得完成");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &id, "row 048.05 first running");
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
        resume.send(()).expect("釋放 048.05 第一筆分類");

        let first = h.wait_done(&id);
        bc22_assert_zero_decision_meta(&h, &id, "row 048.05 first terminal");
        assert_eq!(first["status"], PyValue::from("error"), "048.05 first: {first:?}");
        assert_eq!(first["stdout"], PyValue::from("GUARDED\nroot@t:/# "), "048.05 first: {first:?}");
        assert_eq!(first["partial"], PyValue::Bool(true), "048.05 first: {first:?}");
        assert_eq!(first["error_code"], PyValue::from("PROMPT_TIMEOUT"), "048.05 first: {first:?}");
        assert_eq!(first["recovery_action"], PyValue::from("NONE"), "048.05 first: {first:?}");
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
        assert_eq!(state_of(&h), "READY");

        release_pump_tx.send(()).expect("釋放 048.05 HumanTx");
        h.wait_for("048.05 HumanTx guard 結算", |rig| {
            rig.rx.human_in_flight_for_test() == 0
                && rig.rx.human_tx_state().generation > human_generation
        });
        wait_tx(&h, b"echo R4_HUMAN\n");
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        h.wait_for("048.05 human pending 結案", |rig| {
            !rig.rx.human_tx_state().pending_human
        });

        let (matched, second) = bc22_daily_run_command_step(
            &h,
            "printf R4_AFTER",
            b"printf R4_AFTER\r\nAFTER\r\nroot@t:/# ",
            Some(Bc22ExpectedMeta::mutual_echo_proven()),
        );
        bc22_daily_assert_done_tuple("048.05 second", matched, &second, "AFTER");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf R4_GUARDED\necho R4_HUMAN\nprintf R4_AFTER\n"
        );
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(
            actual_rx,
            b"printf R4_GUARDED\r\nGUARDED\r\nroot@t:/# \r\nroot@t:/# printf R4_AFTER\r\nAFTER\r\nroot@t:/# "
        );
        assert_eq!(state_of(&h), "READY");
    }
}

/// 列 050 的獨立精確向量：乾淨起點（線上無前筆殘餘）、`^#[ \t]*$`、E=∅、`printf ok` → `D("ok")`、
/// 補齊 error_code、recovery_action、E=∅、救援 TX=0、RX WAL 與 session=READY 斷言。
fn bc22_daily_row_050_exact_vector() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^#[ \t]*$");
    bc22_daily_assert_actor_vector(
        &profile,
        b"# ",
        false,
        false,
        None,
        "printf ok",
        b"printf ok\r\nok\r\n# ",
        "# ",
        bc22_daily_expected(
            "done",
            "ok",
            false,
            None,
            None,
            None,
            None,
            true,
            Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
        ),
    );
}

/// 列 052.01 與 052.02 的獨立精確向量：補齊每子例完整 tuple、E=P→P、RX WAL 與 session=READY 斷言。
fn bc22_daily_row_052_exact_vectors() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // 052.01: human 回覆在 submit 內抵達，後續 post-write prompt 結清 pending → 下一筆無 echo `D("NO_ECHO")`
    {
        let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        let console = h.attach_pty_console("bc22-row-052-01");
        let before_generation = h.rx.human_tx_state().generation;
        let reply = b"echo HUMAN\r\nHUMAN\r\nroot@t:/# ".to_vec();
        let rx = Arc::clone(&h.rx);
        let dev = h.dev.clone();
        let called = Arc::new(AtomicBool::new(false));
        let called_hook = Arc::clone(&called);
        let (arrived_tx, arrived_rx) = bounded(1);
        let (resume_tx, resume_rx) = bounded(1);
        h.dev.on_os_submit_after_write(Box::new(move || {
            if called_hook.swap(true, Ordering::SeqCst) {
                return;
            }
            let expected = rx.total_bytes().saturating_add(reply.len() as u64);
            let expected_end = rx
                .snapshot_len()
                .saturating_add(String::from_utf8_lossy(&reply).chars().count() as u64);
            dev.push_rx(&reply);
            assert!(rx.wait_for_reader_snapshot_for_test(
                expected,
                expected_end,
                Duration::from_secs(5)
            ));
            arrived_tx.send(()).expect("052.01 submit 交錯點");
            resume_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("052.01 釋放 writer");
        }));
        console.push_input(b"echo HUMAN\n");
        arrived_rx.recv_timeout(Duration::from_secs(5)).expect("052.01 human TX 已寫入");
        resume_tx.send(()).expect("052.01 釋放 writer");
        wait_tx(&h, b"echo HUMAN\n");
        h.wait_for("052.01 human TX observation 已提交", |rig| {
            rig.rx.human_tx_state().generation > before_generation
        });
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        h.wait_for("052.01 write 後新 prompt 結清 pending", |rig| {
            !rig.rx.human_tx_state().pending_human
        });

        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        let (matched, result) = bc22_daily_run_command_step(
            &h,
            "printf NO_ECHO",
            b"NO_ECHO\r\nroot@t:/# ",
            Some(Bc22ExpectedMeta::exact_literal_proven()),
        );
        bc22_daily_assert_done_tuple("052.01", matched, &result, "NO_ECHO");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf NO_ECHO\n");
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(actual_rx, b"NO_ECHO\r\nroot@t:/# ");
        assert_eq!(state_of(&h), "READY");
    }

    // 052.02: human 回覆不完整（無 prompt）→ 下一筆無 echo `U("AGENT")`
    {
        let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        let console = h.attach_pty_console("bc22-row-052-02");
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        console.push_input(b"echo HUMAN\n");
        wait_tx(&h, b"echo HUMAN\n");
        h.inject_rx_reader_processed(b"echo HUMAN\r\nHUMAN\r\n");

        let id = h.submit_with("printf AGENT", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf AGENT\n");
        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, "AGENT\r\nroot@t:/# ");
        h.inject_rx_reader_processed(b"AGENT\r\nroot@t:/# ");
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("052.02 分類");
        assert!(!matched, "052.02: human pending 未結案不得完成無 echo 命令");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &id, "052.02 running");
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
        resume.send(()).expect("釋放 052.02 分類");

        let result = h.wait_done(&id);
        bc22_assert_zero_decision_meta(&h, &id, "052.02 terminal");
        assert_eq!(result["status"], PyValue::from("error"), "052.02: {result:?}");
        assert_eq!(result["stdout"], PyValue::from("AGENT"), "052.02: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(true), "052.02: {result:?}");
        assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "052.02: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::from("NONE"), "052.02: {result:?}");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo HUMAN\nprintf AGENT\n");
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(actual_rx, b"echo HUMAN\r\nHUMAN\r\nAGENT\r\nroot@t:/# ");
        assert_eq!(state_of(&h), "READY");
    }
}

/// 列 055.01（BusyBox 無關標記）與 055.02（readline 無關標記）的獨立精確向量：
/// 補齊每子例完整 tuple（error_code=null、recovery_action=null）、E=P→P、RX WAL 與 session=READY。
fn bc22_daily_row_055_exact_vectors() {
    let command = format!("/tmp/{}", "x".repeat(60));
    let busybox_unrelated = format!(
        "root@t:/# \r\nnoiseX\x08\x1b[31m\r\r\n\x1b[0m{}\r\n{}\r\nroot@t:/# ",
        &command[..40],
        &command[40..]
    );
    let readline_unrelated = format!(
        "root@t:/# \r\nnoise \r\n{} {}\r\nroot@t:/# ",
        &command[..40],
        &command[40..]
    );
    for (label, unrelated) in [
        ("055.01 busybox", busybox_unrelated.as_str()),
        ("055.02 readline", readline_unrelated.as_str()),
    ] {
        let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "), "{label}");
        let console = h.attach_pty_console(&format!("bc22-row-{label}"));
        let tx_count = h.wal_tx_payloads().len();
        let rx_count = h
            .wal_all_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .count();
        console.push_input(b"echo HUMAN\n");
        wait_tx(&h, b"echo HUMAN\n");
        h.inject_rx_reader_processed(b"echo HUMAN\r\nHUMAN\r\n");

        let id = h.submit_with(&command, |request| request.timeout_s = 2.0);
        wait_tx(&h, format!("{command}\n").as_bytes());
        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, &command[40..]);
        h.inject_rx_reader_processed(unrelated.as_bytes());
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("055 無關標記分類");
        assert!(!matched, "{label}: 無關 wrap marker 不得拼接候選 echo");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"), "{label}");
        bc22_assert_zero_decision_meta(&h, &id, &format!("{label} running"));
        resume.send(()).expect("釋放 055 無關標記分類");

        let true_echo = format!("{command}\r\nOK\r\nroot@t:/# ");
        let (rx_ev, resume) = bc22_daily_wait_for_snapshot_classification(&h, "OK\r\nroot@t:/# ");
        h.inject_rx_reader_processed(true_echo.as_bytes());
        let (matched, _) = rx_ev.recv_timeout(Duration::from_secs(5)).expect("055 真 echo 分類");
        assert!(matched, "{label}: 真 echo 應完成");
        resume.send(()).expect("釋放 055 真 echo 分類");

        let result = h.wait_done(&id);
        bc22_daily_assert_done_tuple(label, matched, &result, "OK");
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &[&command, "root@t:/# "],
            &format!("{label} terminal"),
        );
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "), "{label}");
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            format!("echo HUMAN\n{command}\n").as_bytes(),
            "{label}"
        );
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
        assert_eq!(
            actual_rx,
            format!("echo HUMAN\r\nHUMAN\r\n{unrelated}{true_echo}").as_bytes(),
            "{label} RX WAL"
        );
        assert_eq!(state_of(&h), "READY", "{label}");
    }
}

/// 列 097：RO、READY 起點 `~ # ` 自然 E=∅，前線上為真實行首 `/tmp # `，執行 `true` 後互證學習 E=`/tmp # `。
/// 直接斷言命令前 E=∅、命令後 E=`/tmp # `，明確區分是本次互證學到而非 READY 留下。
fn bc22_daily_row_097_relearn_evidence() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^(?:~|/[^\s#]*) # $");
    let h = ActorRig::new(&profile).ready_with_prompt(b"~ # ");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "row 097: READY 於 `~ # ` 後自然 E=∅"
    );
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    h.inject_rx_reader_processed(b"\r\n/tmp # ");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "row 097: 命令送出前 E 仍為 ∅（未由 READY 預填 `/tmp # `）"
    );
    let tx_count = h.wal_tx_payloads().len();
    let (matched, result) = bc22_daily_run_command_step(
        &h,
        "true",
        b"true\r\n/tmp # ",
        Some(Bc22ExpectedMeta::mutual_echo_proven()),
    );
    bc22_daily_assert_done_tuple("row 097", matched, &result, "");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("/tmp # "),
        "row 097: 本次 `true` 的前綴與尾端 `/tmp # ` 互證後必須學到 E=`/tmp # `"
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"true\n");
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
    assert_eq!(actual_rx, b"\r\n/tmp # true\r\n/tmp # ");
    assert_eq!(state_of(&h), "READY");
}

/// 列 108：RB、READY 起點 P=`root@t:/# `（E=P），前線上切換為真實行首 Q=`root@t:/new# `，
/// 執行 `pwd` 後互證更新 E=P→Q。直接斷言命令前 E=P、命令後 E=Q，明確區分是本次互證學到而非 READY 留下。
fn bc22_daily_row_108_relearn_evidence() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", BC22_DAILY_RB);
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@t:/# ");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# "),
        "row 108: READY 起點 E=P"
    );
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    h.inject_rx_reader_processed(b"\r\nroot@t:/new# ");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# "),
        "row 108: 命令送出前 E 仍為 P（未由 READY 預填 Q）"
    );
    let tx_count = h.wal_tx_payloads().len();
    let (matched, result) = bc22_daily_run_command_step(
        &h,
        "pwd",
        b"pwd\r\n/new\r\nroot@t:/new# ",
        Some(Bc22ExpectedMeta::mutual_echo_proven()),
    );
    bc22_daily_assert_done_tuple("row 108", matched, &result, "/new");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/new# "),
        "row 108: 本次 `pwd` 的前綴與尾端 Q 互證後必須把 E 由 P 更新為 Q"
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"pwd\n");
    let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count).into_iter().flatten().collect();
    assert_eq!(actual_rx, b"\r\nroot@t:/new# pwd\r\n/new\r\nroot@t:/new# ");
    assert_eq!(state_of(&h), "READY");
}

/// BC-22 h2：從現行 WAL 取得指定 `cmd_id` 的 `command_prompt_decision` 外層紀錄。
fn bc22_decision_meta_records_for_cmd(h: &ActorRig, cmd_id: &str) -> Vec<PyDict> {
    bc22_decision_meta_records_in_rows(&h.wal_all_rows(), cmd_id)
}

/// BC-22 h2：依 `(wal_after_seq, wal_through_seq]` 與 `com`、`dir=RX` 還原原始 RX bytes。
fn bc22_reconstruct_rx_from_rows(
    rows: &[PyDict],
    com: &str,
    wal_after_seq: u64,
    wal_through_seq: u64,
) -> Vec<u8> {
    let mut seq_rows: Vec<(u64, &PyDict)> = rows
        .iter()
        .filter_map(|row| {
            if row.get("com").and_then(PyValue::as_str) != Some(com)
                || row.get("dir").and_then(PyValue::as_str) != Some("RX")
            {
                return None;
            }
            let seq = row.get("seq").and_then(PyValue::as_i64)?;
            let seq = u64::try_from(seq).ok()?;
            (seq > wal_after_seq && seq <= wal_through_seq).then_some((seq, row))
        })
        .collect();
    seq_rows.sort_by_key(|(seq, _)| *seq);
    seq_rows.dedup_by_key(|(seq, _)| *seq);
    seq_rows
        .into_iter()
        .flat_map(|(_, row)| b64(row))
        .collect()
}

/// BC-22 h2：讀取 `PyDict` 內非負整數欄位。
fn bc22_meta_u64(meta: &PyDict, key: &str) -> u64 {
    let raw = meta
        .get(key)
        .and_then(PyValue::as_i64)
        .unwrap_or_else(|| panic!("META 欄位 `{key}` 應為整數：{meta:?}"));
    u64::try_from(raw).unwrap_or_else(|_| panic!("META 欄位 `{key}` 不得為負：{raw}"))
}

#[allow(dead_code)]
struct Bc22DecisionMetaFields {
    epoch: u64,
    prompt_revision: u64,
    snapshot_revision: u64,
    rx_from: u64,
    rx_through: u64,
    wal_after_seq: u64,
    wal_through_seq: u64,
    candidate_start: usize,
    candidate_end: usize,
    cut_start: Option<usize>,
}

/// BC-22 h2：斷言 `command_prompt_decision` 的外層欄位、17 個內層鍵、不變式與零敏感原文。
#[allow(clippy::too_many_arguments)]
fn bc22_assert_decision_meta(
    rec: &PyDict,
    cmd_id: &str,
    method: &str,
    heuristic: bool,
    boundary_proven: bool,
    expected_reasons: &[&str],
    cut_is_some: bool,
    partial: bool,
    forbidden_substrings: &[&str],
) -> Bc22DecisionMetaFields {
    assert_eq!(rec.get("dir"), Some(&PyValue::from("META")), "{rec:?}");
    assert_eq!(rec.get("source"), Some(&PyValue::from("system")), "{rec:?}");
    assert_eq!(rec.get("com"), Some(&PyValue::from("COM0")), "{rec:?}");
    assert_eq!(rec.get("cmd_id"), Some(&PyValue::from(cmd_id)), "{rec:?}");
    assert_eq!(rec.get("payload_b64"), Some(&PyValue::from("")), "{rec:?}");
    assert_eq!(rec.get("len"), Some(&PyValue::from(0)), "{rec:?}");
    assert_eq!(rec.get("crc32"), Some(&PyValue::from("00000000")), "{rec:?}");
    assert_eq!(rec.get("loss_flag"), Some(&PyValue::Bool(false)), "{rec:?}");

    let meta = match rec.get("meta") {
        Some(PyValue::Dict(d)) => d,
        other => panic!("外層 meta 應為 object：{other:?}"),
    };
    let expected_keys = [
        "boundary_proven",
        "candidate_end",
        "candidate_start",
        "cut_start",
        "epoch",
        "event",
        "heuristic",
        "method",
        "partial",
        "prompt_revision",
        "reasons",
        "rx_from",
        "rx_through",
        "snapshot_revision",
        "version",
        "wal_after_seq",
        "wal_through_seq",
    ];
    let actual_keys: Vec<&str> = meta.0.keys().map(String::as_str).collect();
    assert_eq!(
        actual_keys, expected_keys,
        "command_prompt_decision 必須恰含 17 個排序鍵，不得夾帶額外欄位：{meta:?}"
    );
    assert_eq!(
        meta.get("event"),
        Some(&PyValue::from("command_prompt_decision"))
    );
    assert_eq!(meta.get("version"), Some(&PyValue::from(1)));
    assert_eq!(meta.get("method"), Some(&PyValue::from(method)));
    assert_eq!(meta.get("heuristic"), Some(&PyValue::Bool(heuristic)));
    assert_eq!(
        meta.get("boundary_proven"),
        Some(&PyValue::Bool(boundary_proven))
    );
    assert_eq!(meta.get("partial"), Some(&PyValue::Bool(partial)));
    let reasons: Vec<&str> = meta
        .get("reasons")
        .and_then(PyValue::as_array)
        .expect("reasons 應為陣列")
        .iter()
        .map(|v| v.as_str().expect("reason 應為字串"))
        .collect();
    assert_eq!(reasons, expected_reasons, "reasons 精確比對：{meta:?}");

    let epoch = bc22_meta_u64(meta, "epoch");
    let prompt_revision = bc22_meta_u64(meta, "prompt_revision");
    let snapshot_revision = bc22_meta_u64(meta, "snapshot_revision");
    let rx_from = bc22_meta_u64(meta, "rx_from");
    let rx_through = bc22_meta_u64(meta, "rx_through");
    let wal_after_seq = bc22_meta_u64(meta, "wal_after_seq");
    let wal_through_seq = bc22_meta_u64(meta, "wal_through_seq");
    let candidate_start = usize::try_from(bc22_meta_u64(meta, "candidate_start")).unwrap();
    let candidate_end = usize::try_from(bc22_meta_u64(meta, "candidate_end")).unwrap();
    let cut_start = match meta.get("cut_start") {
        Some(PyValue::Null) => None,
        Some(v) => {
            let n = v
                .as_i64()
                .unwrap_or_else(|| panic!("cut_start 應為整數或 null：{v:?}"));
            Some(usize::try_from(n).expect("cut_start 不得為負"))
        }
        None => panic!("缺 cut_start"),
    };
    assert!(rx_from <= rx_through, "rx_from <= rx_through: {meta:?}");
    assert!(
        wal_after_seq <= wal_through_seq,
        "wal_after_seq <= wal_through_seq: {meta:?}"
    );
    assert!(
        candidate_start <= candidate_end,
        "candidate_start <= candidate_end: {meta:?}"
    );
    if cut_is_some {
        assert_eq!(
            cut_start,
            Some(candidate_start),
            "裁切時 cut_start 應等於 candidate_start：{meta:?}"
        );
    } else {
        assert_eq!(cut_start, None, "保留尾行時 cut_start 必須為 null：{meta:?}");
    }

    let serialized = sw_proto::pyjson::dumps_dict(meta, &sw_proto::pyjson::DISK_STABLE);
    for forbidden in forbidden_substrings {
        if forbidden.is_empty() {
            continue;
        }
        assert!(
            !serialized.contains(forbidden),
            "META 不得包含敏感／原文子字串 {forbidden:?}：{serialized}"
        );
    }

    Bc22DecisionMetaFields {
        epoch,
        prompt_revision,
        snapshot_revision,
        rx_from,
        rx_through,
        wal_after_seq,
        wal_through_seq,
        candidate_start,
        candidate_end,
        cut_start,
    }
}

fn bc22_char_slice(text: &str, start: usize, end: usize) -> String {
    text.chars().skip(start).take(end.saturating_sub(start)).collect()
}

/// 列 146：heuristic 成功且 WAL 正常；原 RX 完整存在、由 cmd_id 找到 META 再還原 (wal_after_seq, wal_through_seq]、
/// background 變體、晚到 RX 不擴張已提交 META，以及全 method/reasons 與不寫入路徑矩陣。
fn bc22_daily_row_146_raw_rx_and_meta_lookup() {
    use sw_proto::pycompat::clean_text;

    // 146.01 (line) & 146.02 (background)
    for is_bg in [false, true] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with("cd /new", |request| {
            request.timeout_s = 0.2;
            if is_bg {
                request.mode = "background".into();
            }
        });
        wait_tx(&h, b"cd /new\n");
        let raw_rx = b"cd /new\r\nroot@t:/new# ";
        h.inject_rx_reader_processed(raw_rx);
        let result = h.wait_done(&id);
        assert_eq!(result["status"], PyValue::from("done"), "is_bg={is_bg}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from(""), "is_bg={is_bg}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "is_bg={is_bg}: {result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "is_bg={is_bg}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "is_bg={is_bg}: {result:?}");
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "is_bg={is_bg}: heuristic 完成不改 E"
        );
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"cd /new\n");
        assert_eq!(state_of(&h), "READY");
        if is_bg {
            let tail = h.request(SessionRequest::ResultTail {
                cmd_id: id.clone(),
                from_chunk: 0,
                limit: 20,
            });
            assert_eq!(tail["status"], PyValue::from("active"), "{tail:?}");
            let PyValue::List(chunks) = &tail["chunks"] else {
                panic!("background capture chunks 應為 list：{tail:?}");
            };
            let text: String = chunks.iter().filter_map(PyValue::as_str).collect();
            assert_eq!(text, "cd /new\nroot@t:/new# ", "{tail:?}");
        }

        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(
            metas.len(),
            1,
            "is_bg={is_bg}: 每筆命令必須且只能寫 1 筆 command_prompt_decision META：{metas:?}"
        );
        let fields = bc22_assert_decision_meta(
            &metas[0],
            &id,
            "regex_tail",
            true,
            false,
            &["prompt_changed"],
            true,
            false,
            &["root@t:/new# ", "root@t:/# ", "cd /new"],
        );
        assert!(
            fields.wal_after_seq < fields.wal_through_seq,
            "wal_after_seq < wal_through_seq: {} vs {}",
            fields.wal_after_seq,
            fields.wal_through_seq
        );
        assert_eq!(
            fields.rx_through - fields.rx_from,
            "cd /new\r\nroot@t:/new# ".chars().count() as u64
        );
        let cleaned = clean_text("cd /new\r\nroot@t:/new# ");
        assert_eq!(
            bc22_char_slice(&cleaned, fields.candidate_start, fields.candidate_end),
            "root@t:/new# ",
            "candidate 座標必須對齊 snapshot 清理後字元座標（不含 line_prefix_before_from 偏移）"
        );
        assert_eq!(
            bc22_reconstruct_rx_from_rows(
                &h.wal_all_rows(),
                "COM0",
                fields.wal_after_seq,
                fields.wal_through_seq
            ),
            raw_rx,
            "由 META 範圍解碼之 RX 必須含遭裁切之尾端 prompt"
        );
        let mirror = String::from_utf8_lossy(&h.wal_mirror_bytes()).into_owned();
        assert!(
            !mirror.contains("command_prompt_decision"),
            "空 payload META 不得寫入 mirror：{mirror:?}"
        );
    }

    // 146.03：晚到 RX 不擴張已提交 META 的 rx_through／wal_through_seq
    {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let id = h.submit_with("cd /new", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"cd /new\n");
        let rx1 = b"cd /new\r\nroot@t:/new# ";
        h.inject_rx_reader_processed(rx1);
        let result = h.wait_done(&id);
        assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
        let metas_before = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas_before.len(), 1);
        let before = bc22_assert_decision_meta(
            &metas_before[0],
            &id,
            "regex_tail",
            true,
            false,
            &["prompt_changed"],
            true,
            false,
            &["root@t:/new# ", "cd /new"],
        );

        let rx2 = b"LATE_AFTER_COMMIT\r\n";
        h.inject_rx_reader_processed(rx2);
        let metas_after = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas_after.len(), 1, "晚到 RX 不得補寫第二筆 META");
        let after = bc22_assert_decision_meta(
            &metas_after[0],
            &id,
            "regex_tail",
            true,
            false,
            &["prompt_changed"],
            true,
            false,
            &["LATE_AFTER_COMMIT"],
        );
        assert_eq!(after.rx_through, before.rx_through);
        assert_eq!(after.wal_through_seq, before.wal_through_seq);
        assert_eq!(
            bc22_reconstruct_rx_from_rows(
                &h.wal_all_rows(),
                "COM0",
                after.wal_after_seq,
                after.wal_through_seq
            ),
            rx1,
            "已提交 META 的查證範圍不得被晚到 RX 擴張"
        );
        let late_rx_seq = h
            .wal_all_rows()
            .into_iter()
            .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
            .filter(|row| b64(row) == rx2)
            .filter_map(|row| row.get("seq").and_then(PyValue::as_i64))
            .next_back()
            .expect("晚到 RX 仍應寫入 WAL");
        assert!(
            u64::try_from(late_rx_seq).unwrap() > after.wal_through_seq,
            "晚到 RX 的 seq 必須大於已提交 META 的 wal_through_seq"
        );
    }

    // 146.04：全 method / reasons 與不寫入路徑矩陣
    {
        // (a) exact_literal
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let id = h.submit_ok("echo EX");
        wait_tx(&h, b"echo EX\n");
        h.inject_rx_reader_processed(b"echo EX\r\nEX\r\nroot@t:/# ");
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"));
        assert_eq!(res["stdout"], PyValue::from("EX"));
        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1);
        bc22_assert_decision_meta(
            &metas[0],
            &id,
            "exact_literal",
            false,
            true,
            &[],
            true,
            false,
            &["echo EX", "EX", "root@t:/# "],
        );

        // (b) mutual_echo（clear 後注入真實換行＋新前綴 Q 互證）
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.rx.clear();
        h.inject_rx_reader_processed(b"\r\nroot@t:/new# ");
        let id = h.submit_ok("echo MUT");
        wait_tx(&h, b"echo MUT\n");
        h.inject_rx_reader_processed(b"echo MUT\r\nMUT\r\nroot@t:/new# ");
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"));
        assert_eq!(res["stdout"], PyValue::from("MUT"));
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/new# ")
        );
        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1);
        bc22_assert_decision_meta(
            &metas[0],
            &id,
            "mutual_echo",
            false,
            true,
            &[],
            true,
            false,
            &["echo MUT", "MUT", "root@t:/new# "],
        );

        // (c) regex_tail + regex_only（RP, E=∅）
        let rp = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
        let h = ActorRig::new(&rp).ready_with_prompt(b"root@prplOS:/# ");
        let id = h.submit_ok("printf X");
        wait_tx(&h, b"printf X\n");
        h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@prplOS:/# ");
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"));
        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1);
        bc22_assert_decision_meta(
            &metas[0],
            &id,
            "regex_tail",
            true,
            false,
            &["regex_only"],
            true,
            false,
            &["root@prplOS:/# "],
        );

        // (d) regex_tail + inline_match（RP, E=∅, "output "+A -> cut_start=null, partial=true）
        let id = h.submit_ok("printf INLINE");
        wait_tx(&h, b"printf INLINE\n");
        h.inject_rx_reader_processed(b"printf INLINE\r\noutput root@prplOS:/# ");
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"));
        assert_eq!(res["partial"], PyValue::Bool(true));
        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1);
        bc22_assert_decision_meta(
            &metas[0],
            &id,
            "regex_tail",
            true,
            false,
            &["inline_match"],
            false,
            true,
            &["output", "root@prplOS:/# "],
        );

        // (e) regex_tail + symbol_suffix（保留尾行 cut_start=null 與 short_line_prompt `/ # ` cut_start=Some）
        let rt = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
        let h = ActorRig::new(&rt).ready();
        let id1 = h.submit_ok("echo hi");
        wait_tx(&h, b"echo hi\n");
        h.inject_rx_reader_processed(b"echo hi\r\nhi\r\nroot@t:/# ");
        let res1 = h.wait_done(&id1);
        assert_eq!(res1["partial"], PyValue::Bool(true));
        let metas1 = bc22_decision_meta_records_for_cmd(&h, &id1);
        assert_eq!(metas1.len(), 1);
        bc22_assert_decision_meta(
            &metas1[0],
            &id1,
            "regex_tail",
            true,
            false,
            &["symbol_suffix"],
            false,
            true,
            &["root@t:/# "],
        );

        let id2 = h.submit_ok("printf SLASH");
        wait_tx(&h, b"printf SLASH\n");
        h.inject_rx_reader_processed(b"printf SLASH\r\nRESULT\r\n/ # ");
        let res2 = h.wait_done(&id2);
        assert_eq!(res2["stdout"], PyValue::from("RESULT\n/ "));
        assert_eq!(res2["partial"], PyValue::Bool(false));
        let metas2 = bc22_decision_meta_records_for_cmd(&h, &id2);
        assert_eq!(metas2.len(), 1);
        let f2 = bc22_assert_decision_meta(
            &metas2[0],
            &id2,
            "regex_tail",
            true,
            false,
            &["symbol_suffix"],
            true,
            false,
            &["RESULT", "/ # "],
        );
        let cleaned2 = clean_text("printf SLASH\r\nRESULT\r\n/ # ");
        assert_eq!(
            bc22_char_slice(&cleaned2, f2.candidate_start, f2.candidate_end),
            "# "
        );

        // (f) regex_tail + tx_boundary_echo_assumed（clear 後實際採用 TX 邊界 echo 假設剝除首行）
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.rx.clear();
        let id = h.submit_ok("printf UNK");
        wait_tx(&h, b"printf UNK\n");
        h.inject_rx_reader_processed(b"printf UNK\r\nUNK\r\nroot@t:/# ");
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"));
        assert_eq!(res["stdout"], PyValue::from("UNK"));
        assert_eq!(res["partial"], PyValue::Bool(false));
        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1);
        bc22_assert_decision_meta(
            &metas[0],
            &id,
            "regex_tail",
            true,
            false,
            &["regex_only", "tx_boundary_echo_assumed"],
            true,
            false,
            &["printf UNK", "UNK", "root@t:/# "],
        );

        // (f2) exact_literal + tx_boundary_echo_assumed（pre-TX trim 保留 E=P 且行首未證，採用 TX 邊界 echo 假設剝除首行）
        let h = ActorRig::new(SHELL_PROFILE).ready();
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# ")
        );
        let pre_trim = vec![b'\r'; sw_core::resources::RX_WINDOW_MAX_CHARS];
        h.inject_rx_reader_processed(&pre_trim);
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "pre-TX 修剪不清除已認證的 E=P"
        );
        let id = h.submit_ok("printf EXACT_TX");
        wait_tx(&h, b"printf EXACT_TX\n");
        let rx_exact_tx = b"printf EXACT_TX\r\nEXACT_TX\r\nroot@t:/# ";
        h.inject_rx_reader_processed(rx_exact_tx);
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"), "{res:?}");
        assert_eq!(res["stdout"], PyValue::from("EXACT_TX"), "{res:?}");
        assert_eq!(res["partial"], PyValue::Bool(false), "{res:?}");
        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1);
        let f_exact_tx = bc22_assert_decision_meta(
            &metas[0],
            &id,
            "exact_literal",
            true,
            false,
            &["tx_boundary_echo_assumed"],
            true,
            false,
            &["printf EXACT_TX", "EXACT_TX", "root@t:/# "],
        );
        assert_eq!(
            bc22_reconstruct_rx_from_rows(
                &h.wal_all_rows(),
                "COM0",
                f_exact_tx.wal_after_seq,
                f_exact_tx.wal_through_seq
            ),
            rx_exact_tx
        );

        // (f3) regex_tail + unknown_origin（未採用 TX 邊界 echo 假設、保留未證命令樣式內容 → partial=true）
        let any_root = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^root@.*# ");
        let h = ActorRig::new(&any_root).ready();
        h.rx.clear();
        let id = h.submit_ok("printf UNK_RETAIN");
        wait_tx(&h, b"printf UNK_RETAIN\n");
        h.inject_rx_reader_processed(b"root@fake:/# printf UNK_RETAIN\r\nOUT\r\nroot@fake:/# ");
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"), "{res:?}");
        assert_eq!(res["partial"], PyValue::Bool(true), "{res:?}");
        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1);
        bc22_assert_decision_meta(
            &metas[0],
            &id,
            "regex_tail",
            true,
            false,
            &["regex_only", "unknown_origin"],
            true,
            true,
            &["printf UNK_RETAIN", "OUT", "root@fake:/# "],
        );

        // (g) regex_tail + unknown_origin + rx_trimmed（post-TX trim）
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.rx.clear();
        let id = h.submit_ok("printf TRIM");
        wait_tx(&h, b"printf TRIM\n");
        let window_max = sw_core::resources::RX_WINDOW_MAX_CHARS;
        let head = "printf TRIM\r\n";
        let tail = "OUT\r\nroot@t:/different# ";
        let filler = window_max - head.chars().count() - tail.chars().count();
        let response = format!("LOST\r\n{head}{}{tail}", "\r".repeat(filler));
        h.inject_rx_reader_processed(response.as_bytes());
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"));
        assert_eq!(res["partial"], PyValue::Bool(true));
        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1);
        bc22_assert_decision_meta(
            &metas[0],
            &id,
            "regex_tail",
            true,
            false,
            &["regex_only", "unknown_origin", "rx_trimmed"],
            true,
            true,
            &["printf TRIM", "OUT", "root@t:/different# "],
        );

        // (h) 不寫入路徑：completion_regex、expect_reboot、passthrough
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let id_cr = h.submit_with("echo DONE_CMD", |request| {
            request.completion_regex = Some("(?m)^DONE_MARK\\r?$".into());
        });
        wait_tx(&h, b"echo DONE_CMD\n");
        h.inject_rx_reader_processed(b"echo DONE_CMD\r\nDONE_MARK\r\nroot@t:/# ");
        let res_cr = h.wait_done(&id_cr);
        assert_eq!(res_cr["status"], PyValue::from("done"));
        assert!(
            bc22_decision_meta_records_for_cmd(&h, &id_cr).is_empty(),
            "completion_regex 不得寫 command_prompt_decision META"
        );
        assert!(
            h.wal_meta_events()
                .iter()
                .any(|m| m.get("event") == Some(&PyValue::from("command_completion"))),
            "completion_regex 應保留既有的 command_completion META"
        );

        let id_rb = h.submit_with("echo RB_CMD", |request| {
            request.expect_reboot = true;
            request.timeout_s = 0.2;
        });
        wait_tx(&h, b"echo RB_CMD\n");
        advance_until(&h, Duration::from_millis(50), "expect_reboot 結算", |h| {
            is_done(h, &id_rb)
        });
        let _ = h.wait_done(&id_rb);
        assert!(
            bc22_decision_meta_records_for_cmd(&h, &id_rb).is_empty(),
            "expect_reboot 不得寫 command_prompt_decision META"
        );

        let hp = passthrough_ready(UBOOT_PASSTHROUGH_PROFILE);
        let id_pt = hp.submit_with("version", |request| request.timeout_s = 0.2);
        wait_tx(&hp, b"version\n");
        hp.inject_rx_reader_processed(b"version\r\nU-Boot\r\n=> ");
        let res_pt = hp.wait_done(&id_pt);
        assert_eq!(res_pt["status"], PyValue::from("done"));
        assert!(
            bc22_decision_meta_records_for_cmd(&hp, &id_pt).is_empty(),
            "passthrough 不得寫 command_prompt_decision META"
        );
    }
}

/// 列 147：suffix DP 含 NUL 與 ANSI 時，WAL 保留原 bytes、mirror 含 `\x00`／`\x1b`、stdout 保留 NUL；
/// 既有秘密遮罩保留，且 META 絕不包含秘密、prompt、命令或 stdout 原文。
fn bc22_daily_row_147_nul_ansi_and_secret_raw_log() {
    use sw_proto::pycompat::clean_text;

    // 147.01：RT、NUL + ANSI、suffix DP
    {
        let rt = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
        let h = ActorRig::new(&rt).ready();
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_ok("printf X");
        wait_tx(&h, b"printf X\n");
        let raw_rx = b"printf X\r\nmodel\x00\x1b[31mOK\x1b[0mroot@t:/# ";
        h.inject_rx_reader_processed(raw_rx);
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"), "{res:?}");
        assert_eq!(
            res["stdout"],
            PyValue::from("model\0OKroot@t:/# "),
            "stdout 應保留 NUL 並清理 ANSI：{res:?}"
        );
        assert_eq!(res["partial"], PyValue::Bool(true), "{res:?}");
        assert_eq!(res["error_code"], PyValue::Null, "{res:?}");
        assert_eq!(res["recovery_action"], PyValue::Null, "{res:?}");
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf X\n");
        assert_eq!(state_of(&h), "READY");

        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1);
        let fields = bc22_assert_decision_meta(
            &metas[0],
            &id,
            "regex_tail",
            true,
            false,
            &["symbol_suffix"],
            false,
            true,
            &["model", "OK", "root@t:/# ", "printf X", "\\u0000", "\\u001b"],
        );
        let cleaned = clean_text(&String::from_utf8_lossy(raw_rx));
        assert_eq!(
            bc22_char_slice(&cleaned, fields.candidate_start, fields.candidate_end),
            "model\0OKroot@t:/# "
        );
        assert_eq!(
            bc22_reconstruct_rx_from_rows(
                &h.wal_all_rows(),
                "COM0",
                fields.wal_after_seq,
                fields.wal_through_seq
            ),
            raw_rx,
            "WAL RX 必須逐 byte 保留 NUL 與 ANSI"
        );
        let mirror = String::from_utf8_lossy(&h.wal_mirror_bytes()).into_owned();
        assert!(mirror.contains("\\x00"), "mirror 應含 \\x00：{mirror:?}");
        assert!(mirror.contains("\\x1b"), "mirror 應含 \\x1b：{mirror:?}");
        assert!(
            !mirror.contains("command_prompt_decision"),
            "mirror 不得含 META 事件名稱"
        );
    }

    // 147.02：既有密碼遮罩保存（Password: 後人類輸入秘密），且 META 絕不洩漏秘密／命令／輸出／prompt 原文
    {
        let password_profile = SHELL_PROFILE.replace(
            "timeout_s: 2.0",
            "password_regex: 'Password: ?$'\n    timeout_s: 2.0",
        );
        let h = ActorRig::new_with_hub(&password_profile).ready();
        let console = h.attach_pty_console("bc22-row147-secret");
        let secret = "S3CR3T_H2_TOKEN";
        h.inject_rx_reader_processed(b"\r\nPassword: ");
        console.push_input(format!("{secret}\n").as_bytes());
        h.wait_for("secret_tx META 已寫入 WAL", |rig| {
            rig.wal_meta_events()
                .iter()
                .any(|m| m.get("event") == Some(&PyValue::from("secret_tx")))
        });
        h.inject_rx_reader_processed(format!("{secret}\r\nroot@t:/# ").as_bytes());
        h.wait_for("human secret prompt 結案", |rig| {
            !rig.rx.human_tx_state().pending_human
        });

        // 全 WAL 與 mirror 均不得出現明文秘密
        let all_rows = h.wal_all_rows();
        for row in &all_rows {
            let line = sw_proto::pyjson::dumps_dict(row, &sw_proto::pyjson::DISK_STABLE);
            assert!(
                !line.contains(secret),
                "WAL 紀錄不得含明文秘密：{line}"
            );
            let decoded = String::from_utf8_lossy(&b64(row)).into_owned();
            assert!(
                !decoded.contains(secret),
                "WAL payload 解碼後不得含明文秘密：{decoded:?}"
            );
        }
        let mirror = String::from_utf8_lossy(&h.wal_mirror_bytes()).into_owned();
        assert!(!mirror.contains(secret), "mirror 不得含明文秘密：{mirror:?}");

        // 後續一般含敏感字樣命令驗證 META 絕不複製命令／輸出／prompt／秘密
        let id_plain = h.submit_ok("echo TOP_SECRET_BODY");
        wait_tx(&h, b"echo TOP_SECRET_BODY\n");
        h.inject_rx_reader_processed(b"echo TOP_SECRET_BODY\r\nTOP_SECRET_BODY\r\nroot@t:/# ");
        let res_plain = h.wait_done(&id_plain);
        assert_eq!(res_plain["status"], PyValue::from("done"));
        let metas = bc22_decision_meta_records_for_cmd(&h, &id_plain);
        assert_eq!(metas.len(), 1);
        bc22_assert_decision_meta(
            &metas[0],
            &id_plain,
            "exact_literal",
            false,
            true,
            &[],
            true,
            false,
            &["TOP_SECRET_BODY", "echo ", "root@t:/# ", secret],
        );
    }
}

/// 列 148：clear／profile／epoch 使快照 stale 時不記成功 META，後續有效命令可另記；
/// 另驗證列 12（stale 重評只記 1 筆最終 META）與列 144／145（Uncertain 0 筆 META）。
/// 每個 barrier 前都必須先透過 `Bc22DailyDecisionWatch` 觀察到 evaluator 實際產生成功提案（`matched=true`），
/// 並在寫入 stale 後於逾時前確認重評不再匹配（`matched=false`）且 running 階段為 0 筆 META。
fn bc22_daily_row_148_stale_barriers_and_single_meta() {
    // 148.01～148.03：clear / profile / epoch
    for barrier in ["clear", "profile", "epoch"] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let initial_prompt_rev = h.rx.snapshot_from(0).prompt_revision;
        h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");

        let (matched_rx, resume_tx) = bc22_daily_pause_on_decision(&h.rx, |snapshot| {
            snapshot.contains("cd /new") && snapshot.ends_with("root@t:/new# ")
        });

        let first_id = h.submit_with("cd /new", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"cd /new\n");
        h.inject_rx_reader_processed(b"cd /new\r\nroot@t:/new# ");
        let (matched, proposed) = matched_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("barrier={barrier}: 等待 heuristic 提案失敗: {e}"));
        assert!(
            matched,
            "barrier={barrier}: 注入 stale barrier 前必須先觀察到 evaluator 實際產生成功提案（matched=true）：{proposed:?}"
        );
        assert!(proposed.ends_with("root@t:/new# "));
        bc22_assert_zero_decision_meta(&h, &first_id, &format!("148 barrier={barrier} pre-stale"));

        let expected_prompt_rev = match barrier {
            "clear" => {
                h.rx.clear();
                initial_prompt_rev
            }
            "profile" => {
                h.rx.set_human_prompt_regex_for_test(r"(?m)^root@t:.*# ");
                let rev = h.rx.snapshot_from(0).prompt_revision;
                assert_eq!(
                    rev,
                    initial_prompt_rev + 1,
                    "148.02: profile barrier 應使 prompt_revision 精確遞增 1"
                );
                rev
            }
            "epoch" => {
                h.rx.activate_epoch_for_test(9);
                initial_prompt_rev
            }
            _ => unreachable!(),
        };
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test(),
            None,
            "barrier={barrier}: evidence 應已失效"
        );

        // 先放行已過期提案（不推進 FakeClock），確認 stale 重檢拒絕該提案並重評為 matched=false、仍 running 且 0 META
        let (recheck_rx, recheck_resume_tx) = bc22_daily_pause_on_decision(&h.rx, |_| true);
        resume_tx.send(()).expect("釋放已過期之提案");
        let (recheck_matched, recheck_snap) = recheck_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("barrier={barrier}: 等待 stale 後重評事件失敗: {e}"));
        assert!(
            !recheck_matched,
            "barrier={barrier}: stale barrier 後重評必須為 matched=false：{recheck_snap:?}"
        );
        assert_eq!(
            h.command_get(&first_id)["status"],
            PyValue::from("running"),
            "barrier={barrier}: stale 重檢後命令仍須為 running"
        );
        bc22_assert_zero_decision_meta(&h, &first_id, &format!("148 barrier={barrier} running"));

        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
        recheck_resume_tx.send(()).expect("釋放重評後逾時結算");
        let _first_res = h.wait_done(&first_id);
        h.rx.set_snapshot_wait_decision_hook_for_test(None);

        bc22_assert_zero_decision_meta(&h, &first_id, &format!("148 barrier={barrier} terminal"));
        assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);

        // 後續有效命令應可另寫 1 筆 META
        h.inject_rx_reader_processed(b"\r\n");
        let second_id = h.submit_with("printf AFTER", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf AFTER\n");
        let second_rx = b"printf AFTER\r\nAFTER\r\nroot@t:/new# ";
        h.inject_rx_reader_processed(second_rx);
        let second_res = h.wait_done(&second_id);
        assert_eq!(second_res["status"], PyValue::from("done"), "barrier={barrier}: {second_res:?}");
        assert_eq!(second_res["stdout"], PyValue::from("AFTER"), "barrier={barrier}: {second_res:?}");
        assert_eq!(second_res["partial"], PyValue::Bool(false), "barrier={barrier}: {second_res:?}");

        let metas = bc22_decision_meta_records_for_cmd(&h, &second_id);
        assert_eq!(
            metas.len(),
            1,
            "barrier={barrier}: 後續有效命令應寫精確 1 筆 META"
        );
        let fields = bc22_assert_decision_meta(
            &metas[0],
            &second_id,
            "regex_tail",
            true,
            false,
            &["regex_only"],
            true,
            false,
            &["printf AFTER", "AFTER", "root@t:/new# "],
        );
        assert_eq!(
            fields.prompt_revision, expected_prompt_rev,
            "barrier={barrier}: META prompt_revision 必須精確等於當下值 {expected_prompt_rev}"
        );
        if barrier == "epoch" {
            assert_eq!(fields.epoch, 9, "epoch barrier 後 META 應記錄新 epoch=9");
        }
        assert_eq!(
            bc22_reconstruct_rx_from_rows(
                &h.wal_all_rows(),
                "COM0",
                fields.wal_after_seq,
                fields.wal_through_seq
            ),
            second_rx
        );
    }

    // 148.04a：列 12 Speedport（第一個 S 提案實際 matched=true 後因新 RX 變 stale，第二個 S 採納後僅 1 筆最終 META）
    {
        let prompt = "root@Speedport Smart 4 Typ A:~# ";
        let profile = SHELL_PROFILE.replace(
            "(?m)^root@t:.*# ",
            r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
        );
        let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());
        let prompt_match = prompt.to_string();
        let (first_rx, resume_tx) = bc22_daily_pause_on_decision(&h.rx, move |snapshot| {
            snapshot.ends_with(&prompt_match) && !snapshot.contains("diagnostic")
        });

        let id = h.submit_ok("printf STALE_ONCE");
        wait_tx(&h, b"printf STALE_ONCE\n");
        let chunk1 = format!("printf STALE_ONCE\r\n{prompt}");
        let chunk2 = format!("diagnostic{prompt}");
        h.inject_rx_reader_processed(chunk1.as_bytes());
        let (first_matched, first_snap) = first_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("第一個 S 提案已由 evaluator 分類");
        assert!(
            first_matched,
            "148.04a: 注入新 RX 前必須先觀察到第一個 S 的成功提案（matched=true）：{first_snap:?}"
        );
        assert!(first_snap.ends_with(prompt));
        bc22_assert_zero_decision_meta(&h, &id, "148.04a pre-stale");
        h.inject_rx_reader_processed(chunk2.as_bytes());
        resume_tx.send(()).expect("釋放已過期之第一個 S 提案");
        let res = h.wait_done(&id);
        h.rx.set_snapshot_wait_decision_hook_for_test(None);

        assert_eq!(res["status"], PyValue::from("done"), "{res:?}");
        assert_eq!(
            res["stdout"],
            PyValue::from(format!("{prompt}diagnostic")),
            "{res:?}"
        );
        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(
            metas.len(),
            1,
            "列 12：重評後只允許 1 筆最終 META，不得為 stale 提案多寫：{metas:?}"
        );
        let fields = bc22_assert_decision_meta(
            &metas[0],
            &id,
            "exact_literal",
            false,
            true,
            &[],
            true,
            false,
            &[prompt, "diagnostic", "printf STALE_ONCE"],
        );
        let expected_rx = format!("{chunk1}{chunk2}");
        assert_eq!(
            bc22_reconstruct_rx_from_rows(
                &h.wal_all_rows(),
                "COM0",
                fields.wal_after_seq,
                fields.wal_through_seq
            ),
            expected_rx.as_bytes()
        );
    }

    // 148.04b：列 144（先觀察到 looks# 成功提案 matched=true，提交前新 RX 使尾行變 `looks# more` → stale 重評為 false → Uncertain，0 筆 META）
    {
        let profile = SHELL_PROFILE.replace(
            "(?m)^root@t:.*# ",
            r"(?m)^(?:root@t:/# |looks# )",
        );
        let h = ActorRig::new(&profile).ready();
        let (matched_rx, resume_tx) =
            bc22_daily_pause_on_decision(&h.rx, |snapshot| snapshot.ends_with("looks# "));
        let id = h.submit_with("printf R144", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf R144\n");
        h.inject_rx_reader_processed(b"printf R144\r\nlooks# ");
        let (matched, snap) = matched_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matched,
            "148.04b: 注入 `more` 前必須先觀察到 `looks# ` 的成功提案（matched=true）：{snap:?}"
        );
        bc22_assert_zero_decision_meta(&h, &id, "148.04b pre-stale");
        h.inject_rx_reader_processed(b"more");
        let (recheck_rx, recheck_resume_tx) =
            bc22_daily_pause_on_decision(&h.rx, |snapshot| snapshot.ends_with("looks# more"));
        resume_tx.send(()).unwrap();
        let (recheck_matched, recheck_snap) =
            recheck_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            !recheck_matched,
            "148.04b: `looks# more` 重評必須為 matched=false：{recheck_snap:?}"
        );
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &id, "148.04b running");
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
        recheck_resume_tx.send(()).unwrap();
        let res = h.wait_done(&id);
        h.rx.set_snapshot_wait_decision_hook_for_test(None);
        assert_eq!(res["status"], PyValue::from("error"), "{res:?}");
        assert_eq!(res["error_code"], PyValue::from("PROMPT_TIMEOUT"));
        bc22_assert_zero_decision_meta(&h, &id, "148.04b terminal");
    }

    // 148.04c：列 145（先觀察到 looks# 成功提案 matched=true，提交前出現 human guard → stale 重評為 false → Uncertain，0 筆 META）
    {
        let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", BC22_DAILY_RB);
        let h = ActorRig::new(&profile).ready();
        let (matched_rx, resume_tx) =
            bc22_daily_pause_on_decision(&h.rx, |snapshot| snapshot.ends_with("looks# "));
        let id = h.submit_with("printf R145", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf R145\n");
        h.inject_rx_reader_processed(b"\r\nlooks# ");
        let (matched, snap) = matched_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matched,
            "148.04c: 注入 human TX 前必須先觀察到 `looks# ` 的成功提案（matched=true）：{snap:?}"
        );
        bc22_assert_zero_decision_meta(&h, &id, "148.04c pre-stale");
        h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock);
        let (recheck_rx, recheck_resume_tx) =
            bc22_daily_pause_on_decision(&h.rx, |snapshot| snapshot.ends_with("looks# "));
        resume_tx.send(()).unwrap();
        let (recheck_matched, recheck_snap) =
            recheck_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            !recheck_matched,
            "148.04c: human guard 注入後重評必須為 matched=false：{recheck_snap:?}"
        );
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &id, "148.04c running");
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
        recheck_resume_tx.send(()).unwrap();
        let res = h.wait_done(&id);
        h.rx.set_snapshot_wait_decision_hook_for_test(None);
        assert_eq!(res["status"], PyValue::from("error"), "{res:?}");
        assert_eq!(res["error_code"], PyValue::from("PROMPT_TIMEOUT"));
        bc22_assert_zero_decision_meta(&h, &id, "148.04c terminal");
    }
}

/// 列 149：mirror 寫失敗、RX 前 WAL 寫失敗、RX 成功後僅 META 寫失敗——健康／loss 證據必須反映故障，
/// 不得假稱 raw log 完整，也不得重送命令或補救援 TX。
fn bc22_daily_row_149_wal_and_mirror_write_failures() {
    // 149.01：RX WAL 成功但 mirror 寫失敗
    {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with("cd /new", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"cd /new\n");
        h.fail_mirror_writes(PalError::io(28, "mirror full"));
        let raw_rx = b"cd /new\r\nroot@t:/new# ";
        h.inject_rx_reader_processed(raw_rx);
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"), "{res:?}");
        assert_eq!(res["stdout"], PyValue::from(""), "{res:?}");
        assert_eq!(res["partial"], PyValue::Bool(false), "{res:?}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"cd /new\n", "不得重送或補救援 TX");
        assert_eq!(state_of(&h), "READY");

        let metas = bc22_decision_meta_records_for_cmd(&h, &id);
        assert_eq!(metas.len(), 1, "空 payload META 仍應入 WAL");
        let fields = bc22_assert_decision_meta(
            &metas[0],
            &id,
            "regex_tail",
            true,
            false,
            &["prompt_changed"],
            true,
            false,
            &["cd /new", "root@t:/new# "],
        );
        assert_eq!(
            bc22_reconstruct_rx_from_rows(
                &h.wal_all_rows(),
                "COM0",
                fields.wal_after_seq,
                fields.wal_through_seq
            ),
            raw_rx
        );
        let health = h.wal_health();
        let health_dict = health.to_pydict();
        assert!(
            health.write_failures >= 1,
            "mirror 寫失敗必須反映在 write_failures：{health_dict:?}"
        );
        assert!(
            health
                .last_write_error
                .as_deref()
                .is_some_and(|e| e.contains("mirror full")),
            "last_write_error 應揭露 mirror 故障：{health_dict:?}"
        );
        let mirror = String::from_utf8_lossy(&h.wal_mirror_bytes()).into_owned();
        assert!(
            !mirror.contains("root@t:/new# "),
            "mirror 寫入已失敗，不得含本次 RX"
        );
    }

    // 149.02：WAL 於 RX 前即失敗（RX 與 META 皆寫失敗）
    {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with("cd /new", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"cd /new\n");
        h.fail_wal_writes(PalError::io(28, "wal disk full"));
        h.inject_rx_reader_processed(b"cd /new\r\nroot@t:/new# ");
        let res = h.wait_done(&id);
        assert_eq!(res["status"], PyValue::from("done"), "{res:?}");
        assert_eq!(res["stdout"], PyValue::from(""), "{res:?}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"cd /new\n", "WAL 失敗不得重送命令或救援");
        assert_eq!(state_of(&h), "READY");

        assert!(
            bc22_decision_meta_records_for_cmd(&h, &id).is_empty(),
            "WAL 寫入失敗時 WAL 內不得存在該命令的 META"
        );
        let health = h.wal_health();
        let health_dict = health.to_pydict();
        assert!(!health.healthy, "WAL 必須揭露不健康：{health_dict:?}");
        assert_eq!(health.unhealthy_reason, Some("write_failed"), "{health_dict:?}");
        assert!(
            health.write_failures >= 2,
            "RX 與 META 兩次 WAL 失敗皆應計入 write_failures：{health_dict:?}"
        );
        assert!(
            health
                .last_write_error
                .as_deref()
                .is_some_and(|e| e.contains("wal disk full")),
            "{health_dict:?}"
        );
    }

    // 149.03：RX WAL 成功後，僅 command_prompt_decision META 寫入失敗
    {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let tx_count = h.wal_tx_payloads().len();
        let (matched_tx, matched_rx) = bounded(1);
        let (resume_tx, resume_rx) = bounded(1);
        h.rx
            .set_snapshot_wait_match_hook_for_test(Some(Arc::new(move |snapshot| {
                if snapshot.text.contains("cd /new") && snapshot.text.ends_with("root@t:/new# ") {
                    let _ = matched_tx.send(());
                    let _ = resume_rx.recv();
                }
            })));
        let id = h.submit_with("cd /new", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"cd /new\n");
        let raw_rx = b"cd /new\r\nroot@t:/new# ";
        h.inject_rx_reader_processed(raw_rx);
        matched_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("RX 已入 WAL 並進入 match hook");
        h.fail_wal_writes(PalError::io(28, "meta disk full"));
        resume_tx.send(()).expect("釋放提交並觸發 META 寫入失敗");
        let res = h.wait_done(&id);
        h.rx.set_snapshot_wait_match_hook_for_test(None);

        assert_eq!(res["status"], PyValue::from("done"), "{res:?}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"cd /new\n", "META 寫失敗不得重送或救援");
        assert!(
            h.wal_all_rows()
                .iter()
                .any(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX") && b64(row) == raw_rx),
            "先寫入的 RX 應仍在 WAL"
        );
        assert!(
            bc22_decision_meta_records_for_cmd(&h, &id).is_empty(),
            "META 寫失敗時 WAL 內不得假稱已寫入"
        );
        let health = h.wal_health();
        let health_dict = health.to_pydict();
        assert!(!health.healthy, "META 寫失敗必須反映為 unhealthy：{health_dict:?}");
        assert_eq!(health.unhealthy_reason, Some("write_failed"), "{health_dict:?}");
        assert!(health.write_failures >= 1, "{health_dict:?}");
        assert!(
            health
                .last_write_error
                .as_deref()
                .is_some_and(|e| e.contains("meta disk full")),
            "{health_dict:?}"
        );
    }
}

/// 列 150：146 跨 WAL 輪替且現行檔需多頁讀取——META 範圍可跨歸檔與多頁重建，不把 `truncated=true` 當遺失。
fn bc22_daily_row_150_cross_rotation_and_paged_reconstruction() {
    let h = ActorRig::new_with_wal_rotate(SHELL_PROFILE, 1200).ready();
    let seq_before_cmd = h
        .wal_all_rows()
        .last()
        .and_then(|r| r.get("seq").and_then(PyValue::as_i64))
        .unwrap_or(0);
    let id = h.submit_with("cd /new", |request| request.timeout_s = 10.0);
    wait_tx(&h, b"cd /new\n");

    let body1 = "A".repeat(900);
    let rx1 = format!("cd /new\r\n{body1}\r\n");
    let rx2 = "PART2\r\n";
    let rx3 = "root@t:/new# ";
    h.inject_rx_reader_processed(rx1.as_bytes());
    h.clock.advance(Duration::from_secs(1));
    h.inject_rx_reader_processed(rx2.as_bytes());
    h.clock.advance(Duration::from_secs(1));
    h.inject_rx_reader_processed(rx3.as_bytes());

    let res = h.wait_done(&id);
    assert_eq!(res["status"], PyValue::from("done"), "{res:?}");
    assert_eq!(
        res["stdout"],
        PyValue::from(format!("{body1}\nPART2")),
        "{res:?}"
    );
    assert_eq!(res["partial"], PyValue::Bool(false), "{res:?}");
    assert_eq!(state_of(&h), "READY");

    let archives = h.wal_archive_paths();
    assert!(
        !archives.is_empty(),
        "小 rotate_bytes 下應至少產生 1 份 WAL 輪替歸檔"
    );

    // 收集所有歸檔紀錄，另對現行檔以 limit=1 分頁讀取並確認遇到 truncated=true 不視為遺失。
    let mut combined_rows: Vec<PyDict> = Vec::new();
    for archive in &archives {
        combined_rows.extend(h.wal_rows_at_path(archive));
    }

    let mut cursor: i128 = 0;
    let mut saw_truncated = false;
    let mut current_pages = 0usize;
    loop {
        let (page, truncated) = h
            .wal_tail_raw_with_meta(Some(cursor), Some("COM0"), 1)
            .expect("分頁讀取現行 WAL 應成功");
        current_pages += 1;
        if truncated {
            saw_truncated = true;
        }
        if let Some(last) = page.last() {
            let last_seq = last
                .get("seq")
                .and_then(PyValue::as_i64)
                .expect("WAL 紀錄應含 seq");
            cursor = i128::from(last_seq);
        }
        combined_rows.extend(page);
        if !truncated {
            break;
        }
        assert!(current_pages < 200, "分頁迴圈不得無窮進行");
    }
    assert!(
        saw_truncated && current_pages >= 2,
        "limit=1 分頁必須實際觀測到 truncated=true 並走完多頁（pages={current_pages}）"
    );

    // 跨歸檔＋現行檔確認本次命令 TX 只有 `cd /new\n`，無額外救援 TX。
    let mut tx_after: Vec<(i64, Vec<u8>)> = combined_rows
        .iter()
        .filter(|r| r.get("dir").and_then(PyValue::as_str) == Some("TX"))
        .filter_map(|r| {
            let seq = r.get("seq").and_then(PyValue::as_i64)?;
            (seq > seq_before_cmd).then(|| (seq, b64(r)))
        })
        .collect();
    tx_after.sort_by_key(|(s, _)| *s);
    tx_after.dedup_by_key(|(s, _)| *s);
    let tx_bytes: Vec<u8> = tx_after.into_iter().flat_map(|(_, b)| b).collect();
    assert_eq!(tx_bytes, b"cd /new\n", "跨輪替期間不得有額外救援 TX");

    let metas = bc22_decision_meta_records_in_rows(&combined_rows, &id);
    assert_eq!(metas.len(), 1, "跨輪替後仍只能有 1 筆 command_prompt_decision META");
    let fields = bc22_assert_decision_meta(
        &metas[0],
        &id,
        "regex_tail",
        true,
        false,
        &["prompt_changed"],
        true,
        false,
        &["cd /new", "PART2", "root@t:/new# "],
    );
    let available = h
        .wal_available_from_seq()
        .expect("現行 WAL 應有 available_from_seq");
    assert!(
        i128::from(fields.wal_after_seq) + 1 < available,
        "命令起始 wal_after_seq={} 應已輪替出現行檔（available_from_seq={available}）",
        fields.wal_after_seq
    );

    let expected_rx = format!("{rx1}{rx2}{rx3}");
    let reconstructed = bc22_reconstruct_rx_from_rows(
        &combined_rows,
        "COM0",
        fields.wal_after_seq,
        fields.wal_through_seq,
    );
    assert_eq!(
        reconstructed,
        expected_rx.as_bytes(),
        "跨歸檔＋多頁重建 (wal_after_seq, wal_through_seq] 必須完整還原 RX1+RX2+RX3（含遭裁切 prompt）"
    );
}

fn bc22_daily_dispatch(row: u16) {
    match row {
        1 => {
            bc22_daily_row_001_exact_vector();
            i294_r2_echo_line_start_prefix_prompt_completes_without_rescue();
        }
        2 => {
            bc22_daily_row_002_exact_vector();
            i294_r2_no_echo_line_start_prefix_prompt_completes_without_rescue();
        }
        3 => bc22_daily_row_003_human_contexts_preserve_pending(),
        4 => bc22_daily_row_004_closed_prefix_prompt_uses_recovery(),
        5 => bc22_daily_new_vector(row),
        6 => {
            bc22_daily_row_006_prompt_before_echo_without_tail_prompt();
            i294_human_prompt_before_agent_echo_does_not_complete();
        }
        7 | 8 => bc22_daily_new_vector(row),
        9 => bc22_daily_row_009_split_symbol_prompt_preserves_prefix_stdout(),
        10 => bc22_daily_row_010_unanchored_suffix_after_multiline_output(),
        11 => {
            bc22_daily_row_011_known_suffix_basic_vector();
            bc22_prefix_known_suffix_precedes_line_start();
        }
        12 => {
            bc22_daily_row_012_exact_vectors();
            bc22_prefix_stale_snapshot_rechecks_suffix_boundary();
        }
        13 => {
            i294_completion_snapshot_ignores_later_rx();
            bc22_daily_row_013_late_rx_does_not_backfill_terminal_stdout();
        }
        15 => {
            bc22_daily_row_015_017_arrow_tail_times_out(15);
            i262_arrow_output_segments_are_preserved();
        }
        16 => {
            bc22_daily_row_016_split_arrow_value_times_out();
            i262_unanchored_arrow_output_split_value_waits_for_prompt();
        }
        17 => {
            bc22_daily_row_015_017_arrow_tail_times_out(17);
            i262_unanchored_arrow_output_co_packed_waits_for_prompt();
        }
        18 => bc22_daily_row_018_greedy_arrow_prompt_shaped_value(),
        19 => {
            bc22_daily_row_019_exact_vectors();
            i262_arrow_output_segments_are_preserved();
            i262_unanchored_arrow_output_split_value_waits_for_prompt();
            i262_unanchored_arrow_output_co_packed_waits_for_prompt();
            bc22_prefix_greedy_arrow_value_split_and_co_packed();
        }
        20 => {
            bc22_daily_row_020_exact_vector();
            i271_prpl_prefix_prompt_allows_arrow_in_working_directory();
        }
        21 => bc22_daily_new_vector(row),
        22 => bc22_daily_row_022_greedy_cwd_arrow_known_evidence(),
        23 => {
            bc22_daily_row_023_router_arrow_exact_vectors();
            i294_r2_exact_spaced_and_compact_router_arrow_matrix();
        }
        24 => {
            bc22_daily_row_024_exact_vector();
            i294_r1_path_arrow_output_cannot_become_echo_prefix_evidence();
        }
        25 => bc22_daily_row_025_inline_stdout(),
        26 => bc22_daily_row_026_nul_inline_stdout(),
        27 => bc22_daily_new_vector(row),
        28 => bc22_identity_fragment_case(true),
        29 => bc22_identity_fragment_case(false),
        30 => {
            bc22_daily_row_030_exact_vector();
            bc22_prefix_unknown_tail_without_prompt_end_is_uncertain();
        }
        31 => bc22_daily_row_031_exact_trimmed_output(),
        32 => {
            bc22_daily_row_032_no_candidate_exact_vector();
            bc22_prefix_no_candidate_preserves_recovery();
        }
        34 => bc22_daily_row_034_stale_barriers_exact_result(),
        35 => bc22_daily_row_035_prompt_shaped_output_commits_first(),
        36 => bc22_daily_new_vector(row),
        37 => bc22_daily_row_037_new_command_after_ready_rejection(),
        38 => bc22_daily_new_vector(row),
        39 => {
            bc22_daily_new_vector(row);
            bc22_daily_row_039_clear_then_next_echo_relearns();
        }
        40 => {
            bc22_daily_row_040_new_command_after_revoked_proposal();
            bc22_daily_row_040_after_barrier_new_echo_completes();
        }
        41 => {
            bc22_daily_row_041_exact_vectors();
            i294_r1_timeout_candidate_matrix_preserves_no_candidate_recovery();
        }
        42 | 43 => bc22_daily_new_vector(row),
        44 => bc22_daily_row_044_trim_boundary_cases(),
        45 => {
            bc22_daily_row_045_exact_vector();
            i271_complete_echo_prefix_updates_changed_prompt_evidence();
        }
        46 => {
            bc22_daily_row_046_exact_sequences();
            i294_r2_clear_without_evidence_completes_then_reestablishes_from_echo();
            i294_r2_rejected_ready_evidence_recovers_no_echo_then_echo_sequence();
        }
        47 => {
            bc22_daily_row_047_exact_vectors();
            i294_r3_bare_echo_crosses_tx_boundary_after_each_evidence_barrier();
        }
        48 => {
            bc22_daily_row_048_exact_vectors();
            i294_r3_cross_boundary_prefix_yields_to_human_path();
            i294_r4_cross_tx_prefix_waits_for_real_human_effect_guard();
        }
        49 => {
            bc22_daily_row_049_exact_outcomes();
        }
        50 => {
            bc22_daily_row_050_exact_vector();
            i271_short_prompt_does_not_cut_inline_stdout();
        }
        51 => {
            i294_documented_repeated_echo_compatibility_drops_command_equal_stdout_line();
            bc22_daily_row_051_command_like_output_after_echo();
        }
        52 => {
            bc22_daily_row_052_exact_vectors();
            i294_human_reply_arriving_inside_submit_does_not_poison_next_no_echo_command();
            i294_incomplete_human_reply_still_makes_no_echo_command_partial();
        }
        53 => {
            i294_raw_half_line_does_not_anchor_agent_echo();
            i294_raw_half_line_does_not_poison_next_agent_echo();
            bc22_daily_row_053_exact_outcomes();
        }
        54 => {
            i294_shipped_prefix_prompts_handle_split_and_co_packed_rx();
            bc22_daily_row_054_exact_outcomes();
        }
        55 => {
            bc22_daily_row_055_exact_vectors();
            i294_unrelated_busybox_wrap_marker_does_not_join_plain_crlf_echo();
            i294_unrelated_readline_wrap_marker_does_not_join_plain_space_echo();
        }
        56 => {
            i294_fragmented_wrapped_echo_waits_for_complete_command();
            i294_busybox_wrap_after_command_space_keeps_actor_completion_anchored();
            bc22_daily_row_056_exact_vectors();
        }
        57 => bc22_daily_row_057_long_rx_snapshot(),
        58 => {
            i294_completion_before_deadline_still_completes();
            i294_r8_completion_decided_before_deadline_remains_done();
        }
        59 => i294_late_echo_and_prompt_after_deadline_do_not_complete(),
        60 => bc22_daily_row_060_absolute_deadline_no_candidate_vector(),
        61 => {
            i294_r7_deadline_settlement_includes_pre_deadline_human_tx();
            i294_r7_deadline_settlement_includes_pre_deadline_rx();
        }
        62 => {
            i294_r8_expired_before_first_wait_returns_timeout_partial();
            i294_r8_timeout_after_deadline_snapshot_keeps_partial_and_baseline_recovery();
            i294_r8_tx_submit_pending_at_settlement_suppresses_recovery();
        }
        63 => {
            i294_r9_silence_timeout_full_echo_with_human_tx_suppresses_recovery();
            i294_r9_silence_timeout_full_echo_with_pending_submit_suppresses_recovery();
            i294_r9_silence_timeout_without_echo_with_human_tx_suppresses_recovery();
            i294_r9_silence_timeout_without_echo_with_pending_submit_suppresses_recovery();
        }
        64 => {
            i294_r9_deadline_timeout_full_echo_with_human_tx_suppresses_recovery();
            i294_r9_deadline_timeout_full_echo_with_pending_submit_suppresses_recovery();
        }
        65 => {
            i294_r9_stale_no_echo_completion_rechecked_after_human_tx();
            i294_r9_stale_no_echo_completion_rechecked_after_pending_submit();
        }
        66 => {
            i294_r7_long_prompt_prefix_echo_completes_without_human_tx();
            i294_r7_long_prompt_prefix_echo_completes_with_human_tx();
        }
        67 => {
            i294_r10_submit_before_cutoff_observed_after_cutoff_before_snapshot_with_echo();
            i294_r10_submit_before_cutoff_observed_after_cutoff_before_snapshot_without_echo();
            i294_r10_snapshot_pending_then_submit_completes_before_settlement_with_echo();
            i294_r10_snapshot_pending_then_submit_completes_before_settlement_without_echo();
            i294_r10_submit_starts_after_cutoff_before_decision_with_echo();
            i294_r10_submit_starts_after_cutoff_before_decision_without_echo();
        }
        68 => i294_r10_no_human_decision_serializes_first_rescue_key_before_new_submit(),
        69 => {
            i294_r11_human_job_queued_before_command_submit_suppresses_rescue();
            i294_r11_human_tx_registered_before_timeout_decision_suppresses_rescue();
            i294_r11_fence_rejected_human_job_before_report_suppresses_rescue();
        }
        70 => {
            i294_r12_human_job_guarded_before_pump_take_suppresses_rescue();
            i294_r12_human_job_guarded_after_pump_take_suppresses_rescue();
        }
        71 => {
            i294_r13_actor_transition_effect_barrier_holds_unstarted_guard();
            i294_r13_transition_to_effect_barrier_guards_both_timeout_entries();
            i294_r13_actor_effect_barrier_covers_timeout_entries_and_echo_states();
        }
        72 => i294_r14_timeout_decision_is_not_starved_by_queued_actor_dispatches(),
        73 => {
            i294_r14_actor_guards_self_test_op_finished_human_replay();
            i294_r14_actor_guards_interactive_open_lazy_lease_replay();
            i294_r14_actor_guards_submit_execute_time_lease_replay();
        }
        74 => {
            i294_r15_pump_yields_timeout_decision_while_writer_queue_is_full();
            i294_r15_human_line_full_queue_timeout_entries_finish_before_writer_release();
        }
        75 => {
            i294_r20_empty_recovery_releases_timeout_rescue_guard_and_allows_later_human_submit();
            i294_r20_non_ctrl_c_first_key_releases_timeout_rescue_guard_at_enqueue();
        }
        76 => i294_deferred_human_prompt_between_queued_commands_does_not_complete_next(),
        77 => bc22_daily_background_with_human_prompt_before_tx(),
        78 => {
            i294_no_echo_without_pending_human_tx_uses_tail_prompt();
            i294_prompt_before_command_tx_is_outside_no_echo_window();
        }
        79 => i294_no_echo_with_pending_human_tx_returns_partial_without_recovery_tx(),
        80 => {
            i294_documented_repeated_echo_compatibility_drops_command_equal_stdout_line();
            i294_producer_stdout_matches_base_9af187ca_oracle();
        }
        81 => {
            i294_r16_epoch_human_counter_domain_matrix();
            i294_r16_unsettled_human_remains_pending_after_reconnect();
        }
        82 => i294_r17_human_prompt_must_follow_tx_boundary(),
        83 => {
            i294_r18_prompt_received_before_human_os_write_return_is_before_boundary();
            i294_r18_split_prompt_settles_only_after_complete_post_boundary_line();
            i294_r18_prompt_line_start_before_tx_boundary_does_not_settle();
            i294_r18_trimmed_line_start_does_not_settle();
        }
        84 => {
            i294_r18_cross_boundary_prompt_silence_timeout_has_no_rescue_tx();
            i294_r18_cross_boundary_prompt_operation_deadline_has_no_rescue_tx();
        }
        85 => i294_r18_late_old_writer_accepted_prompt_uses_active_epoch(),
        86 => {
            i294_r18_real_human_writer_handoff_result_matrix();
            i294_r18_real_writer_reconnect_unblocks_consecutive_no_echo_commands();
        }
        87 => {
            i294_r17_profile_switch_new_prompt_settles_old_human();
            i294_r17_profile_switch_rejects_old_regex_prompt_for_both_timeouts();
            i294_r17_reconnect_waits_for_old_guard_then_unblocks_commands();
        }
        88 => i294_r19_trimmed_window_head_never_counts_as_a_real_line_start(),
        89 => i294_r19_stale_pending_timeout_consumes_after_one_partial(),
        90 => {
            i294_r19_pending_timeout_keeps_new_human_submit_until_next_timeout();
            i294_r19_pending_timeout_keeps_inflight_human_writer();
        }
        91 => i294_r19_timeout_submit_interleavings_preserve_pending(),
        92 | 93 => bc22_daily_new_vector(row),
        94..=96 => bc22_daily_new_vector(row),
        97 => bc22_daily_row_097_relearn_evidence(),
        98 | 99 | 110 | 120 => bc22_daily_new_vector(row),
        100 => bc22_daily_cap_windows_com_p7_login_ready_no_echo_equivalent(),
        101 | 104 => bc22_daily_new_vector(row),
        102 | 103 | 105 | 106 => bc22_daily_new_vector(row),
        107 | 109 => bc22_daily_new_vector(row),
        108 => bc22_daily_row_108_relearn_evidence(),
        111 => bc22_daily_new_vector(row),
        112 | 113 | 115 => bc22_daily_new_vector(row),
        114 => bc22_daily_row_114_mode_change_then_next_echo_relearns(),
        116 => bc22_daily_row_116_recovery_without_regex_candidate(),
        117 | 118 | 119 => bc22_daily_new_vector(row),
        121 | 122 => bc22_daily_new_vector(row),
        123 => bc22_daily_row_123_prompt_shaped_output_is_preserved(),
        124 => bc22_daily_row_124_terminal_snapshot_is_immutable(),
        125 | 126 => bc22_daily_new_vector(row),
        127 => bc22_daily_row_127_arrow_output_requires_later_prompt(),
        128 | 132 | 133 => bc22_daily_new_vector(row),
        129 => bc22_daily_row_129_split_prpl_echo_and_prompt(),
        130 => bc22_daily_row_130_single_wrapped_echo_completes(),
        131 => bc22_daily_row_131_multiple_wrapped_echo_is_partial(),
        134 => bc22_daily_row_134_recover_ready_evidence_is_usable(),
        135 => bc22_daily_row_135_new_epoch_command_uses_only_current_rx(),
        136 => bc22_daily_row_136_profile_change_rejects_old_evidence(),
        137 => bc22_daily_row_137_old_profile_prompt_uses_recovery(),
        138 => bc22_daily_console_idle_does_not_create_human_signal(),
        139 | 141 => bc22_daily_human_prompt_timeout(row),
        140 => bc22_daily_row_140_human_prompt_then_own_echo(),
        14 => bc22_daily_row_014_known_prompt_prefix_without_final_suffix(),
        144 => bc22_daily_stale_rx_row_144(),
        142 | 143 => bc22_daily_background_row(row),
        145 => bc22_daily_stale_human_row_145(),
        146 => bc22_daily_row_146_raw_rx_and_meta_lookup(),
        147 => bc22_daily_row_147_nul_ansi_and_secret_raw_log(),
        148 => bc22_daily_row_148_stale_barriers_and_single_meta(),
        149 => bc22_daily_row_149_wal_and_mirror_write_failures(),
        150 => bc22_daily_row_150_cross_rotation_and_paged_reconstruction(),
        _ => panic!("未登記的 BC-22 daily row: {row}"),
    }
}

macro_rules! bc22_daily_rows {
    ($(($name:ident, $row:literal)),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                bc22_daily_dispatch($row);
            }
        )+
    };
}

bc22_daily_rows![
    (bc22_daily_row_001, 1), (bc22_daily_row_002, 2), (bc22_daily_row_003, 3),
    (bc22_daily_row_004, 4), (bc22_daily_row_005, 5), (bc22_daily_row_006, 6),
    (bc22_daily_row_007, 7), (bc22_daily_row_008, 8), (bc22_daily_row_009, 9),
    (bc22_daily_row_010, 10), (bc22_daily_row_011, 11), (bc22_daily_row_012, 12),
    (bc22_daily_row_013, 13), (bc22_daily_row_014, 14), (bc22_daily_row_015, 15),
    (bc22_daily_row_016, 16), (bc22_daily_row_017, 17), (bc22_daily_row_018, 18),
    (bc22_daily_row_019, 19), (bc22_daily_row_020, 20), (bc22_daily_row_021, 21),
    (bc22_daily_row_022, 22), (bc22_daily_row_023, 23), (bc22_daily_row_024, 24),
    (bc22_daily_row_025, 25), (bc22_daily_row_026, 26), (bc22_daily_row_027, 27),
    (bc22_daily_row_028, 28), (bc22_daily_row_029, 29), (bc22_daily_row_030, 30),
    (bc22_daily_row_031, 31), (bc22_daily_row_032, 32),
    (bc22_daily_row_034, 34), (bc22_daily_row_035, 35), (bc22_daily_row_036, 36),
    (bc22_daily_row_037, 37), (bc22_daily_row_038, 38), (bc22_daily_row_039, 39),
    (bc22_daily_row_040, 40), (bc22_daily_row_041, 41), (bc22_daily_row_042, 42),
    (bc22_daily_row_043, 43), (bc22_daily_row_044, 44), (bc22_daily_row_045, 45),
    (bc22_daily_row_046, 46), (bc22_daily_row_047, 47), (bc22_daily_row_048, 48),
    (bc22_daily_row_049, 49), (bc22_daily_row_050, 50), (bc22_daily_row_051, 51),
    (bc22_daily_row_052, 52), (bc22_daily_row_053, 53), (bc22_daily_row_054, 54),
    (bc22_daily_row_055, 55), (bc22_daily_row_056, 56), (bc22_daily_row_057, 57),
    (bc22_daily_row_058, 58), (bc22_daily_row_059, 59), (bc22_daily_row_060, 60),
    (bc22_daily_row_061, 61), (bc22_daily_row_062, 62), (bc22_daily_row_063, 63),
    (bc22_daily_row_064, 64), (bc22_daily_row_065, 65), (bc22_daily_row_066, 66),
    (bc22_daily_row_067, 67), (bc22_daily_row_068, 68), (bc22_daily_row_069, 69),
    (bc22_daily_row_070, 70), (bc22_daily_row_071, 71), (bc22_daily_row_072, 72),
    (bc22_daily_row_073, 73), (bc22_daily_row_074, 74), (bc22_daily_row_075, 75),
    (bc22_daily_row_076, 76), (bc22_daily_row_077, 77), (bc22_daily_row_078, 78),
    (bc22_daily_row_079, 79), (bc22_daily_row_080, 80), (bc22_daily_row_081, 81),
    (bc22_daily_row_082, 82), (bc22_daily_row_083, 83), (bc22_daily_row_084, 84),
    (bc22_daily_row_085, 85), (bc22_daily_row_086, 86), (bc22_daily_row_087, 87),
    (bc22_daily_row_088, 88), (bc22_daily_row_089, 89), (bc22_daily_row_090, 90),
    (bc22_daily_row_091, 91), (bc22_daily_row_092, 92), (bc22_daily_row_093, 93),
    (bc22_daily_row_094, 94), (bc22_daily_row_095, 95), (bc22_daily_row_096, 96),
    (bc22_daily_row_097, 97), (bc22_daily_row_098, 98), (bc22_daily_row_099, 99),
    (bc22_daily_row_100, 100), (bc22_daily_row_101, 101), (bc22_daily_row_102, 102),
    (bc22_daily_row_103, 103), (bc22_daily_row_104, 104), (bc22_daily_row_105, 105),
    (bc22_daily_row_106, 106), (bc22_daily_row_107, 107), (bc22_daily_row_108, 108),
    (bc22_daily_row_109, 109), (bc22_daily_row_110, 110), (bc22_daily_row_111, 111),
    (bc22_daily_row_112, 112), (bc22_daily_row_113, 113), (bc22_daily_row_114, 114),
    (bc22_daily_row_115, 115), (bc22_daily_row_116, 116), (bc22_daily_row_117, 117),
    (bc22_daily_row_118, 118), (bc22_daily_row_119, 119), (bc22_daily_row_120, 120),
    (bc22_daily_row_121, 121), (bc22_daily_row_122, 122), (bc22_daily_row_123, 123),
    (bc22_daily_row_124, 124), (bc22_daily_row_125, 125), (bc22_daily_row_126, 126),
    (bc22_daily_row_127, 127), (bc22_daily_row_128, 128), (bc22_daily_row_129, 129),
    (bc22_daily_row_130, 130), (bc22_daily_row_131, 131), (bc22_daily_row_132, 132),
    (bc22_daily_row_133, 133), (bc22_daily_row_134, 134), (bc22_daily_row_135, 135),
    (bc22_daily_row_136, 136), (bc22_daily_row_137, 137), (bc22_daily_row_138, 138),
    (bc22_daily_row_139, 139), (bc22_daily_row_140, 140), (bc22_daily_row_141, 141),
    (bc22_daily_row_142, 142), (bc22_daily_row_143, 143), (bc22_daily_row_144, 144),
    (bc22_daily_row_145, 145),
    (bc22_daily_row_146, 146), (bc22_daily_row_147, 147), (bc22_daily_row_148, 148),
    (bc22_daily_row_149, 149), (bc22_daily_row_150, 150),
];

#[test]
fn i271_speedport_prompt_text_and_diagnostic_precede_true_prompt() {
    let prompt = "root@Speedport Smart 4 Typ A:~# ";
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
    );
    let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());
    let command = "printf SPEEDPORT_DIAGNOSTIC";
    let id = h.submit_ok(command);
    wait_tx(&h, format!("{command}\n").as_bytes());

    let prompt_at_start = prompt.to_string();
    let (evaluated_rx, resume_tx) = pause_on_snapshot_evaluated(&h.rx, move |snapshot| {
        snapshot.text.contains(command) && snapshot.text.ends_with(&prompt_at_start)
    });
    h.inject_rx_reader_processed(format!("{command}\r\n{prompt}").as_bytes());
    let first = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("ActorRig evaluator 已檢查分段到達的第一個 prompt 字面");
    assert!(first.contains(command) && first.ends_with(prompt), "{first:?}");

    h.inject_rx_reader_processed(b"diagnostic");
    h.inject_rx_reader_processed(prompt.as_bytes());
    resume_tx
        .send(())
        .expect("釋放第一個 prompt snapshot，讓 evaluator 重查完整 RX");

    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(
        result["stdout"],
        PyValue::from(format!("{prompt}diagnostic")),
        "完整 prompt suffix 必須先裁切，保留前面的 prompt 字面與診斷輸出：{result:?}"
    );
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
}

#[test]
fn i271_prpl_prefix_prompt_allows_arrow_in_working_directory() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@prplOS:/# ");
    let command = "printf CWD_ARROW";
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, format!("{command}\n").as_bytes());

    h.inject_rx_processed(format!("{command}\r\nroot@prplOS:/tmp/a=>b# ").as_bytes());
    advance_until(
        &h,
        Duration::from_millis(10),
        "prpl prefix prompt with => working directory",
        |rig| is_done(rig, &id),
    );
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
        &[command, "root@prplOS:/tmp/a=>b# "],
        "i271_prpl_prefix_prompt_allows_arrow_in_working_directory",
    );
    assert_eq!(
        result["status"],
        PyValue::from("done"),
        "root@prplOS prefix 已命中，prompt 自身的 =>b 不應被當成 #262 輸出：{result:?}; snapshot={:?}",
        h.rx.snapshot_from(0).text
    );
    assert_eq!(result["stdout"], PyValue::from(""), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
}

/// 列 37／40 的斷言範圍：把「舊保護」與「情況表的新情況」拆成可獨立執行的節點。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum I294R1Asserts {
    /// 既有凍結測試：舊保護，加上設計 r2f2d4 §3.9 A 表改後的後續命令預期。
    Frozen,
    /// 只驗證舊保護（被拒／被撤銷的字面不得成為 evidence、零救援 TX）；
    /// 不對後續命令是否完成下斷言，因此在 `f611abed` 與新產品碼上都應通過。
    ProtectionOnly,
    /// 只驗證情況表列的新情況：後續新命令的精確結果 tuple。
    NewCommandOnly,
}

fn i294_r1_run_ready_evidence_case(response: &str, fragmented: bool, asserts: I294R1Asserts) {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
    );
    let h = ActorRig::new(&profile);
    h.dev.on_tx_reply(b"\n", b"root@t:/# ");
    let h = h.attach();
    let probe_wait = format!(
        "READY probe TX 已送出: response={response}, fragmented={fragmented}"
    );
    h.wait_for(&probe_wait, |rig| {
        rig.wal_tx_payloads()
            .iter()
            .any(|payload| payload.starts_with(b"echo __READY__"))
    });
    let probe = h
        .wal_tx_payloads()
        .into_iter()
        .find(|payload| payload.starts_with(b"echo __READY__"))
        .expect("READY probe payload");
    let probe_text = String::from_utf8(probe).expect("READY probe UTF-8");
    let nonce = probe_text
        .split("__READY__")
        .nth(1)
        .expect("READY probe nonce")
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect::<String>();
    let (rx, rejected_literal) = match response {
        "probe-echo" => (
            format!("echo __READY__{nonce}\r\nAsyncPath# "),
            "AsyncPath# ",
        ),
        "old-prompt" => (
            format!("\r\necho __READY__{nonce}\r\nroot@t:/# "),
            "root@t:/# ",
        ),
        "async-output" => (
            format!("\r\n__READY__{nonce}\r\nAsyncPath# "),
            "AsyncPath# ",
        ),
        other => panic!("未知 READY evidence case: {other}"),
    };
    let bytes = rx.as_bytes();
    if fragmented {
        let split = bytes.len() / 2;
        h.inject_rx_reader_processed(&bytes[..split]);
        h.inject_rx_reader_processed(&bytes[split..]);
    } else {
        h.inject_rx_reader_processed(bytes);
    }
    let ready_wait = format!("READY: response={response}, fragmented={fragmented}");
    h.wait_for(&ready_wait, |rig| {
        rig.get_state()["state"].as_str() == Some("READY")
    });
    let label = format!("response={response}, fragmented={fragmented}, asserts={asserts:?}");
    if asserts != I294R1Asserts::NewCommandOnly {
        assert_ne!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some(rejected_literal),
            "READY 反例不得登錄被拒字面: {label}"
        );
    }
    // 列 37 的初始條件（E=∅）；同時也是舊保護的一部分。
    assert!(
        h.rx.prompt_evidence_literal_for_test().is_none(),
        "READY 反例不得留下任何 evidence: {label}"
    );
    h.inject_rx_reader_processed(b"\r\n");

    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let matched_rejected = rejected_literal.to_string();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(move |snapshot| {
            snapshot.contains("printf EVIDENCE") && snapshot.ends_with(&matched_rejected)
        }),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    let id = h.submit_with("printf EVIDENCE", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf EVIDENCE\n");
    let follow_up_rx = format!("printf EVIDENCE\r\n{rejected_literal}");
    h.inject_rx_reader_processed(follow_up_rx.as_bytes());
    let (matched, evaluated) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("後續命令的 EVIDENCE snapshot 已由完成 predicate 分類");
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r1_run_ready_evidence_case pre-commit ({label})"));
    if !matched {
        // 候選被否決時推進到期限，讓命令走到終態；完成與否由下方依模式斷言。
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
    }
    resume_tx
        .send(())
        .expect("釋放已分類的 EVIDENCE snapshot");
    let result = h.wait_done(&id);
    if matched {
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
            &["printf EVIDENCE", rejected_literal],
            &format!("i294_r1_run_ready_evidence_case terminal ({label})"),
        );
    } else {
        bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r1_run_ready_evidence_case timeout ({label})"));
    }
    assert!(
        evaluated.contains("printf EVIDENCE") && evaluated.ends_with(rejected_literal),
        "{label}: {evaluated:?}"
    );

    if asserts != I294R1Asserts::ProtectionOnly {
        // 設計 r2f2d4 §3.9 A 表（列 37）：READY 曾拒絕某字面不構成後續新命令的黑名單；
        // 後續命令當筆完成，改前為 running→error／PROMPT_TIMEOUT／partial／NONE。
        assert!(
            matched,
            "READY 拒絕來源後的新命令應由當筆 echo 與尾 prompt 完成: {label}: {result:?}"
        );
        assert_eq!(result["status"], PyValue::from("done"), "{label}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from(""), "{label}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "{label}: {result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "{label}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{label}: {result:?}");
    }
    if asserts != I294R1Asserts::NewCommandOnly {
        h.advance(Duration::from_millis(200));
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf EVIDENCE\n",
            "錯誤 READY evidence 不得觸發救援 TX: {label}"
        );
        assert_ne!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some(rejected_literal),
            "後續不具互證前綴的命令不得反向學入被拒字面: {label}"
        );
    }
    if asserts == I294R1Asserts::NewCommandOnly {
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf EVIDENCE\n",
            "列 37 救援 TX=0 bytes: {label}"
        );
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test(),
            None,
            "列 37 E=∅→∅: {label}"
        );
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(
            actual_rx,
            follow_up_rx.as_bytes(),
            "列 37 RX WAL 逐 byte 保留: {label}"
        );
        assert_eq!(state_of(&h), "READY", "{label}");
    }
}

/// 列 37 的新情況：三種 READY 拒絕來源 × 合包／分包，後續新命令的精確結果。
fn bc22_daily_row_037_new_command_after_ready_rejection() {
    for response in ["probe-echo", "old-prompt", "async-output"] {
        for fragmented in [false, true] {
            i294_r1_run_ready_evidence_case(response, fragmented, I294R1Asserts::NewCommandOnly);
        }
    }
}

/// 列 37 的舊保護獨立節點：READY 拒絕的字面不成為 evidence、後續命令不反向學入、零救援 TX。
/// 不對後續命令是否完成下斷言（該預期由 `bc22_daily_row_037` 負責）。
#[test]
fn bc22_daily_row_037_ready_rejection_protection() {
    for response in ["probe-echo", "old-prompt", "async-output"] {
        for fragmented in [false, true] {
            i294_r1_run_ready_evidence_case(response, fragmented, I294R1Asserts::ProtectionOnly);
        }
    }
}

fn i294_r2_run_liveness_sequence(h: &ActorRig, label: &str) {
    assert!(
        h.rx.snapshot_from(0).prompt_evidence.is_none(),
        "{label}: 測試必須從沒有 prompt evidence 的狀態開始"
    );
    let tx_count = h.wal_tx_payloads().len();
    let cases = [
        (
            "printf R2_NO_ECHO",
            "NO ECHO\r\nroot@t:/# ",
            "NO ECHO",
        ),
        (
            "printf R2_ECHO_ONE",
            "printf R2_ECHO_ONE\r\nECHO ONE\r\nroot@t:/# ",
            "ECHO ONE",
        ),
        (
            "printf R2_ECHO_TWO",
            "printf R2_ECHO_TWO\r\nECHO TWO\r\nroot@t:/# ",
            "ECHO TWO",
        ),
    ];
    for (index, (command, raw, stdout)) in cases.into_iter().enumerate() {
        let matched_stdout = stdout.to_string();
        let (matched_rx, resume_tx) = pause_on_snapshot_match(&h.rx, move |snapshot| {
            snapshot.text.contains(&matched_stdout)
                && snapshot.text.ends_with("root@t:/# ")
        });
        let id = h.submit_with(command, |request| request.timeout_s = 0.2);
        wait_tx(h, format!("{command}\n").as_bytes());
        h.inject_rx_reader_processed(raw.as_bytes());
        let matched = matched_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("{label}: command {index} completion snapshot 未被接受"));
        assert!(matched.contains(stdout), "{label}: {matched:?}");
        assert!(matched.ends_with("root@t:/# "), "{label}: {matched:?}");
        bc22_assert_zero_decision_meta(h, &id, &format!("i294_r2_run_liveness_sequence pre-commit ({label} #{index})"));
        resume_tx
            .send(())
            .expect("釋放已接受的 liveness completion snapshot");
        h.wait_for("liveness 命令已結算", |rig| is_done(rig, &id));
        let result = h.wait_done(&id);
        let expected_meta = match index {
            0 => Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false),
            1 => Bc22ExpectedMeta::mutual_echo_proven(),
            _ => Bc22ExpectedMeta::exact_literal_proven(),
        };
        bc22_assert_cmd_decision_meta(
            h,
            &id,
            Some(expected_meta),
            &[stdout, "root@t:/# "],
            &format!("i294_r2_run_liveness_sequence terminal ({label} #{index})"),
        );
        h.advance(Duration::from_millis(200));
        h.rx.set_snapshot_wait_match_hook_for_test(None);
        assert_eq!(result["status"], PyValue::from("done"), "{label}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from(stdout), "{label}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "{label}: {result:?}");
        if index == 0 {
            assert!(
                h.rx.snapshot_from(0).prompt_evidence.is_none(),
                "{label}: 無 echo 的相容完成不得自行學習 prompt evidence"
            );
        } else {
            assert!(
                h.rx.snapshot_from(0).prompt_evidence.is_some(),
                "{label}: 完整 echo 前綴與尾端同行 prompt 應重建 evidence"
            );
        }
    }
    assert_eq!(
        wal_tx_bytes_since(h, tx_count),
        b"printf R2_NO_ECHO\nprintf R2_ECHO_ONE\nprintf R2_ECHO_TWO\n",
        "{label}: liveness 恢復不得增加救援或重送 TX"
    );
}

#[test]
fn i294_r2_clear_without_evidence_completes_then_reestablishes_from_echo() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.rx.clear();
    i294_r2_run_liveness_sequence(&h, "clear");
}

#[test]
fn i294_r2_rejected_ready_evidence_recovers_no_echo_then_echo_sequence() {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
    );
    let h = ActorRig::new(&profile);
    h.dev.on_tx_reply(b"\n", b"root@t:/# ");
    let h = h.attach();
    h.wait_for("混合來源 READY probe TX", |rig| {
        rig.wal_tx_payloads()
            .iter()
            .any(|payload| payload.starts_with(b"echo __READY__"))
    });
    let probe = h
        .wal_tx_payloads()
        .into_iter()
        .find(|payload| payload.starts_with(b"echo __READY__"))
        .expect("mixed READY probe");
    let probe = String::from_utf8(probe).expect("READY probe UTF-8");
    let nonce = probe
        .split("__READY__")
        .nth(1)
        .expect("READY nonce")
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect::<String>();
    h.inject_rx_reader_processed(
        format!("\r\n__READY__{nonce}\r\nAsyncPath# ").as_bytes(),
    );
    h.wait_for("混合來源仍可完成登入", |rig| {
        rig.get_state()["state"].as_str() == Some("READY")
    });
    assert!(
        h.rx.snapshot_from(0).prompt_evidence.is_none(),
        "probe 後不同 prompt 必須拒絕 READY evidence"
    );
    i294_r2_run_liveness_sequence(&h, "READY rejected");
}

fn i294_r2_run_router_arrow_matrix(prompt_regex: &str, prompt: &str) {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", prompt_regex);
    let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());
    let tx_count = h.wal_tx_payloads().len();
    let matched_prompt = prompt.to_string();

    let ready_prompt = matched_prompt.clone();
    let (matched_rx, resume_tx) = pause_on_snapshot_match(&h.rx, move |snapshot| {
        snapshot.text.contains("printf R2_READY")
            && snapshot.text.contains("READY")
            && snapshot.text.ends_with(&ready_prompt)
    });
    let ready = h.submit_with("printf R2_READY", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf R2_READY\n");
    h.inject_rx_reader_processed(
        format!("printf R2_READY\r\nREADY{prompt}").as_bytes(),
    );
    let matched = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("READY arrow 本次命令的完成 snapshot");
    assert!(matched.contains("printf R2_READY") && matched.ends_with(prompt), "{matched:?}");
    bc22_assert_zero_decision_meta(&h, &ready, "i294_r2_run_router_arrow_matrix ready pre-commit");
    resume_tx.send(()).expect("釋放 READY arrow completion snapshot");
    h.wait_for("READY arrow 命令已結算", |rig| is_done(rig, &ready));
    let result = h.wait_done(&ready);
    bc22_assert_cmd_decision_meta(
        &h,
        &ready,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["printf R2_READY", "READY", prompt],
        "i294_r2_run_router_arrow_matrix ready terminal",
    );
    h.advance(Duration::from_millis(200));
    h.rx.set_snapshot_wait_match_hook_for_test(None);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("READY"), "{result:?}");

    h.rx.clear();
    h.inject_rx_reader_processed(b"\r\n");
    let echo_prompt = matched_prompt.clone();
    let (matched_rx, resume_tx) = pause_on_snapshot_match(&h.rx, move |snapshot| {
        snapshot.text.contains("printf R2_ECHO")
            && snapshot.text.contains("ECHO")
            && snapshot.text.ends_with(&echo_prompt)
    });
    let echo = h.submit_with("printf R2_ECHO", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf R2_ECHO\n");
    h.inject_rx_reader_processed(
        format!("{prompt}printf R2_ECHO\r\nECHO\r\n{prompt}").as_bytes(),
    );
    let matched = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("echo arrow 本次命令的完成 snapshot");
    assert!(matched.contains("printf R2_ECHO") && matched.ends_with(prompt), "{matched:?}");
    bc22_assert_zero_decision_meta(&h, &echo, "i294_r2_run_router_arrow_matrix echo pre-commit");
    resume_tx.send(()).expect("釋放 echo arrow completion snapshot");
    h.wait_for("echo arrow 命令已結算", |rig| is_done(rig, &echo));
    let result = h.wait_done(&echo);
    bc22_assert_cmd_decision_meta(
        &h,
        &echo,
        Some(Bc22ExpectedMeta::mutual_echo_proven()),
        &["printf R2_ECHO", "ECHO", prompt],
        "i294_r2_run_router_arrow_matrix echo terminal",
    );
    h.advance(Duration::from_millis(200));
    h.rx.set_snapshot_wait_match_hook_for_test(None);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("ECHO"), "{result:?}");

    let no_echo_prompt = matched_prompt.clone();
    let (matched_rx, resume_tx) = pause_on_snapshot_match(&h.rx, move |snapshot| {
        snapshot.text.contains("NO ECHO") && snapshot.text.ends_with(&no_echo_prompt)
    });
    let no_echo = h.submit_with("printf R2_NO_ECHO", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf R2_NO_ECHO\n");
    h.inject_rx_reader_processed(format!("NO ECHO\r\n{prompt}").as_bytes());
    let matched = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("no-echo arrow 本次命令的完成 snapshot");
    assert!(matched.contains("NO ECHO") && matched.ends_with(prompt), "{matched:?}");
    bc22_assert_zero_decision_meta(&h, &no_echo, "i294_r2_run_router_arrow_matrix no_echo pre-commit");
    resume_tx.send(()).expect("釋放 no-echo arrow completion snapshot");
    h.wait_for("no-echo arrow 命令已結算", |rig| is_done(rig, &no_echo));
    let result = h.wait_done(&no_echo);
    bc22_assert_cmd_decision_meta(
        &h,
        &no_echo,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["NO ECHO", prompt],
        "i294_r2_run_router_arrow_matrix no_echo terminal",
    );
    h.advance(Duration::from_millis(200));
    h.rx.set_snapshot_wait_match_hook_for_test(None);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("NO ECHO"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf R2_READY\nprintf R2_ECHO\nprintf R2_NO_ECHO\n"
    );
}

#[test]
fn i294_r2_exact_spaced_and_compact_router_arrow_matrix() {
    i294_r2_run_router_arrow_matrix(r"(?m)^router =>[ \t]*$", "router => ");
    i294_r2_run_router_arrow_matrix(r"(?m)^router=>[ \t]*$", "router=> ");
}

#[test]
fn i294_r2_path_arrow_output_never_completes_or_becomes_evidence() {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^.*=>[ \t]*$",
    );
    let h = ActorRig::new(&profile).ready_with_prompt(b"router => ");
    h.rx.clear();
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf R2_PATH", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf R2_PATH\n");
    let (checks, end) = h.rx.snapshot_wait_progress_for_test();
    let (evaluated_rx, resume_evaluation_tx) =
        pause_on_snapshot_accepted(&h.rx, |snapshot| {
            snapshot.text.contains("printf R2_PATH") && snapshot.text.ends_with("Path => ")
        });
    h.inject_rx_reader_processed(b"printf R2_PATH\r\nPath => ");
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已判定本次 Path => snapshot 不匹配");
    assert!(evaluated.contains("printf R2_PATH") && evaluated.ends_with("Path => "));
    resume_evaluation_tx
        .send(())
        .expect("釋放已判定的 Path => 負例 snapshot");
    assert!(
        h.rx
            .wait_for_snapshot_wait_progress_for_test(checks, end, Duration::from_secs(5)),
        "Path => 負例 snapshot 已完成 evaluator 檢查"
    );
    let (checks_after_evaluation, end_after_evaluation) = h.rx.snapshot_wait_progress_for_test();
    h.clock.advance(Duration::from_millis(51));
    assert!(
        h.rx
            .wait_for_snapshot_wait_progress_for_test(
                checks_after_evaluation,
                end_after_evaluation,
                Duration::from_secs(5),
            ),
        "Path => 片段後 evaluator 應已跨過 poll 間隔"
    );
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "Path => 命令輸出不得提前完成"
    );
    advance_until(&h, Duration::from_millis(200), "Path => ambiguity timeout", |h| {
        is_done(h, &id)
    });
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert!(
        h.rx.snapshot_from(0).prompt_evidence.is_none(),
        "Path => 命令輸出不得成為 prompt evidence"
    );
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf R2_PATH\n");
}

fn i294_r3_advance_until_done(h: &ActorRig, id: &str, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let result = h.command_get(id);
        if result
            .get("done_at")
            .is_some_and(|value| !value.is_null())
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "推進逾時：{what}：{result:?}"
        );
        h.clock.advance(Duration::from_millis(200));
        h.send_control(ControlEvent::Tick);
        std::thread::sleep(Duration::from_millis(3));
    }
}

fn i294_r3_no_evidence_rig(kind: &str) -> ActorRig {
    if kind == "READY rejected" {
        let profile = SHELL_PROFILE.replace(
            "(?m)^root@t:.*# ",
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
        );
        let h = ActorRig::new(&profile);
        h.dev.on_tx_reply(b"\n", b"root@t:/# ");
        let h = h.attach();
        h.wait_for("R3 混合來源 READY probe TX", |rig| {
            rig.wal_tx_payloads()
                .iter()
                .any(|payload| payload.starts_with(b"echo __READY__"))
        });
        let probe = h
            .wal_tx_payloads()
            .into_iter()
            .find(|payload| payload.starts_with(b"echo __READY__"))
            .expect("R3 mixed READY probe");
        let probe = String::from_utf8(probe).expect("R3 READY probe UTF-8");
        let nonce = probe
            .split("__READY__")
            .nth(1)
            .expect("R3 READY nonce")
            .chars()
            .take_while(char::is_ascii_hexdigit)
            .collect::<String>();
        h.inject_rx_reader_processed(
            format!("\r\n__READY__{nonce}\r\nAsyncPath# ").as_bytes(),
        );
        h.wait_for("R3 混合來源仍可完成登入", |rig| {
            rig.get_state()["state"].as_str() == Some("READY")
        });
        return h;
    }

    let h = ActorRig::new(SHELL_PROFILE).ready();
    match kind {
        "clear" => h.rx.clear(),
        "profile" => h
            .rx
            .set_human_prompt_regex_for_test(r"(?m)^root@t:[^\r\n]*# [ \t]*"),
        "takeover" => h.rx.activate_epoch_for_test(9),
        other => panic!("未知 R3 evidence barrier: {other}"),
    }
    h
}

#[test]
fn i294_r3_bare_echo_crosses_tx_boundary_after_each_evidence_barrier() {
    for kind in ["clear", "READY rejected", "profile", "takeover"] {
        let h = i294_r3_no_evidence_rig(kind);
        assert!(
            h.rx.prompt_evidence_literal_for_test().is_none(),
            "{kind}: barrier 釋放前必須沒有 evidence"
        );
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        let tx_count = h.wal_tx_payloads().len();
        let mut expected_tx = Vec::new();
        for index in 0..3 {
            let command = format!("printf R3_BARE_{index}");
            let stdout = format!("BARE {index}");
            expected_tx.extend_from_slice(format!("{command}\n").as_bytes());
            let (matched_tx, matched_rx) = crossbeam_channel::bounded(1);
            let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
            let matched_command = command.clone();
            let matched_stdout = stdout.clone();
            h.rx
                .set_snapshot_wait_match_hook_for_test(Some(Arc::new(move |snapshot| {
                    if snapshot.text.contains(matched_command.as_str())
                        && snapshot.text.contains(matched_stdout.as_str())
                    {
                        matched_tx
                            .send(snapshot.clone())
                            .expect("R3 測試等待本次命令的完成 snapshot");
                        resume_rx
                            .recv()
                            .expect("R3 測試釋放本次命令的完成判定");
                    }
                })));
            let id = h.submit_with(&command, |request| request.timeout_s = 0.2);
            wait_tx(&h, format!("{command}\n").as_bytes());
            h.inject_rx_processed(
                format!("{command}\r\n{stdout}\r\nroot@t:/# ").as_bytes(),
            );
            let accepted = matched_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| panic!("{kind}: bare echo {index} 的完成 snapshot 未被接受"));
            assert!(accepted.text.contains(&command), "{kind}: {accepted:?}");
            assert!(accepted.text.contains(&stdout), "{kind}: {accepted:?}");
            bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r3_bare_echo pre-commit ({kind} #{index})"));
            resume_tx
                .send(())
                .expect("R3 測試應釋放已接受的完成 snapshot");
            h.wait_for("R3 bare echo 命令已結算", |rig| is_done(rig, &id));
            let result = h.wait_done(&id);
            let expected_meta = if index == 0 {
                Bc22ExpectedMeta::mutual_echo_proven()
            } else {
                Bc22ExpectedMeta::exact_literal_proven()
            };
            bc22_assert_cmd_decision_meta(
                &h,
                &id,
                Some(expected_meta),
                &[command.as_str(), stdout.as_str(), "root@t:/# "],
                &format!("i294_r3_bare_echo terminal ({kind} #{index})"),
            );
            h.advance(Duration::from_millis(200));
            h.rx.set_snapshot_wait_match_hook_for_test(None);
            assert_eq!(result["status"], PyValue::from("done"), "{kind}: {result:?}");
            assert_eq!(
                result["stdout"],
                PyValue::from(stdout),
                "{kind}: bare echo {index}: {result:?}"
            );
            assert_eq!(result["partial"], PyValue::Bool(false), "{kind}: {result:?}");
            assert_eq!(
                h.rx.prompt_evidence_literal_for_test().as_deref(),
                Some("root@t:/# "),
                "{kind}: 第一筆互證後應保持同一 evidence"
            );
        }
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            expected_tx,
            "{kind}: bare echo liveness 不得重送或送救援 TX"
        );
    }
}

#[test]
fn i294_r3_cross_boundary_prefix_yields_to_human_path() {
    for kind in ["clear", "READY rejected", "profile", "takeover"] {
        let h = i294_r3_no_evidence_rig(kind);
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with("printf R3_HUMAN_PREFIX", |request| {
            request.timeout_s = 0.2
        });
        wait_tx(&h, b"printf R3_HUMAN_PREFIX\n");
        h.rx
            .record_human_tx_for_test(b"echo R3_HUMAN\n", &*h.clock);
        let rx_revision_before = h.rx.snapshot_from(0).revision;
        let (evaluated_rx, resume_evaluation_tx) =
            pause_on_snapshot_accepted(&h.rx, move |snapshot| {
                snapshot.revision > rx_revision_before
                    && snapshot.text.contains("HUMAN PREFIX")
                    && snapshot.text.ends_with("root@t:/# ")
            });
        h.inject_rx_reader_processed(
            b"printf R3_HUMAN_PREFIX\r\nHUMAN PREFIX\r\nroot@t:/# ",
        );
        let evaluated = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| {
                panic!(
                    "evaluator 已判定 human prefix 不匹配本次 completion: window={:?}, progress={:?}",
                    h.rx.snapshot_from(0).text,
                    h.rx.snapshot_wait_progress_for_test()
                )
            });
        assert!(evaluated.contains("printf R3_HUMAN_PREFIX") && evaluated.ends_with("root@t:/# "));
        resume_evaluation_tx
            .send(())
            .expect("釋放已判定的 human prefix snapshot");
        assert_eq!(
            h.command_get(&id)["status"],
            PyValue::from("running"),
            "{kind}: TX 前前綴不得繞過 human 訊號"
        );
        bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r3_cross_boundary_prefix running ({kind})"));
        advance_until(
            &h,
            Duration::from_millis(200),
            &format!("{kind}: human prefix timeout"),
            |rig| is_done(rig, &id),
        );
        let result = h.wait_done(&id);
        bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r3_cross_boundary_prefix terminal ({kind})"));
        assert_eq!(result["status"], PyValue::from("error"), "{kind}: {result:?}");
        assert_eq!(
            result["stdout"],
            PyValue::from("HUMAN PREFIX\nroot@t:/# "),
            "{kind}: pending human guard 的 timeout stdout 必須精確保留"
        );
        assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{kind}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(true), "{kind}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{kind}: {result:?}");
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf R3_HUMAN_PREFIX\n",
            "{kind}: human 路徑不得送救援或重送 TX"
        );
        assert!(
            h.rx.prompt_evidence_literal_for_test().is_none(),
            "{kind}: human 路徑不得由跨 TX 前綴學習 evidence"
        );
    }
}

#[test]
fn i294_r3_contiguous_prompt_prefix_must_not_replace_evidence_with_suffix() {
    for human_tx_seen in [false, true] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# ")
        );
        let tx_count = h.wal_tx_payloads().len();
        let command = "printf R3_CONTIGUOUS";
        let id = h.submit_with(command, |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf R3_CONTIGUOUS\n");
        if human_tx_seen {
            h.rx
                .record_human_tx_for_test(b"echo R3_HUMAN\n", &*h.clock);
        }
        let (evaluated_rx, resume_evaluation_tx) =
            pause_on_snapshot_accepted(&h.rx, |snapshot| {
                snapshot.text.contains("printf R3_CONTIGUOUS")
                    && snapshot.text.contains("OUT")
                    && snapshot.text.ends_with("root@t:/new# ")
            });
        h.inject_rx_reader_processed(
            b"root@t:/# root@t:/new# printf R3_CONTIGUOUS\r\nOUT\r\nroot@t:/new# ",
        );
        let evaluated = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("連續 prompt snapshot 已通過 evaluator 一致性檢查");
        assert!(evaluated.contains("printf R3_CONTIGUOUS") && evaluated.ends_with("root@t:/new# "));
        resume_evaluation_tx
            .send(())
            .expect("釋放已判定的連續 prompt snapshot");
        if human_tx_seen {
            assert_eq!(
                h.command_get(&id)["status"],
                PyValue::from("running"),
                "連續 prompt 的完整前綴不同於尾端，不得用 suffix 互證：human={human_tx_seen}"
            );
            bc22_assert_zero_decision_meta(&h, &id, "i294_r3_contiguous_prompt running");
            i294_r3_advance_until_done(&h, &id, "R3 contiguous prompt timeout");
        }
        let result = h.wait_done(&id);
        if human_tx_seen {
            bc22_assert_zero_decision_meta(&h, &id, "i294_r3_contiguous_prompt timeout");
            assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
            assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
            assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
        } else {
            // 設計 r2f2d4 §3.9 A 表（列 42）：無 human 時前綴與尾 prompt 不同只禁止互證學習，
            // 不禁止當筆完成。
            bc22_assert_cmd_decision_meta(
                &h,
                &id,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
                &["printf R3_CONTIGUOUS", "OUT", "root@t:/new# "],
                "i294_r3_contiguous_prompt terminal",
            );
            assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
            assert_eq!(result["stdout"], PyValue::from("OUT"), "{result:?}");
            assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
            assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
            assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
        }
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test().as_deref(),
            Some("root@t:/# "),
            "完整前綴不互證時不得學習後段 suffix"
        );
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf R3_CONTIGUOUS\n",
            "互證失敗不得增加救援或重送 TX"
        );
    }
}

fn i294_r3_assert_barrier_does_not_revive_evidence(
    kind: &str,
    human_tx_seen: bool,
) -> (PyDict, Vec<u8>, String, PyValue) {
    use sw_core::tx_writer::TxClass;

    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@(?:t|new):/#[ \t]*$",
    );
    let h = ActorRig::new(&profile).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let (first_recovery_wait_tx, first_recovery_wait_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_regex_wait_enter_hook_for_test(Some(Arc::new(move || {
            first_recovery_wait_tx
                .send(())
                .expect("R3 first recovery prompt waiter 已建立");
        })));
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_prompt_evidence_before_write_hook_for_test(Some(Arc::new(move |snapshot| {
            entered_tx
                .send(snapshot.clone())
                .expect("R3 prompt evidence barrier snapshot");
            release_rx.recv().expect("R3 release evidence barrier");
        })));

    h.inject_rx_reader_processed(b"\r\n");
    let first_tx_count = h.wal_tx_payloads().len();
    let (first_timeout_tx, first_timeout_rx) = crossbeam_channel::bounded(1);
    let (first_recovery_tx, first_recovery_rx) = crossbeam_channel::bounded(1);
    h.tx_handle()
        .set_enqueue_hook_for_test(Some(Arc::new(move |class, _| {
            if class == TxClass::SystemRecoverKey {
                first_recovery_tx
                    .send(())
                    .expect("R3 first command recovery key was enqueued");
            }
        })));
    h.rx
        .set_timeout_rescue_attempt_hook_for_test(Some(Arc::new(move || {
            first_timeout_tx
                .send(())
                .expect("R3 stale evidence first command timeout began");
        })));
    let first = h.submit_with("cd /new", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"cd /new\n");
    h.inject_rx_reader_processed(b"root@new:/# cd /new\r\nroot@new:/# ");
    let stale = entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R3 evaluator 已辨識新 prompt evidence");
    assert!(
        stale.text.contains("cd /new") && stale.text.ends_with("root@new:/# "),
        "R3 prompt evidence hook 必須屬於本次命令 snapshot：{:?}",
        stale.text
    );
    assert!(stale.prompt_evidence.is_some(), "R3 READY 應先提供舊 evidence");
    bc22_assert_zero_decision_meta(&h, &first, &format!("i294_r3_assert_barrier first pre-barrier ({kind})"));
    match kind {
        "clear" => h.rx.clear(),
        "profile" => h
            .rx
            .set_human_prompt_regex_for_test(r"(?m)^other@host:.*# "),
        "takeover" => h.rx.activate_epoch_for_test(9),
        other => panic!("未知 R3 evidence barrier: {other}"),
    }
    h.advance(Duration::from_millis(201));
    release_tx.send(()).expect("R3 release evidence writeback");
    first_timeout_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R3 stale evidence first command reached timeout decision");
    if kind == "takeover" {
        // 編排者裁決 NR-7：takeover 之後，期限 snapshot 仍有候選（`root@new:/# cd /new` 與尾 prompt）
        // 而舊判定不能提交時，結果為 U、零救援。下列精確值是 `f611abed`（加 test-fakes patch）在同一
        // 刺激上的實跑結果（h1d/logs/f611-diag-r3-takeover.txt）。commit 1 曾把當時產品「送 Ctrl-C」的
        // 行為寫成這裡的預期，已改回。
        let first_result = h.wait_done(&first);
        assert_eq!(first_result["status"], PyValue::from("error"), "{kind}: {first_result:?}");
        assert_eq!(
            first_result["stdout"],
            PyValue::from("root@new:/# "),
            "{kind}: {first_result:?}"
        );
        assert_eq!(first_result["partial"], PyValue::Bool(true), "{kind}: {first_result:?}");
        assert_eq!(
            first_result["error_code"],
            PyValue::from("PROMPT_TIMEOUT"),
            "{kind}: {first_result:?}"
        );
        assert_eq!(
            first_result["recovery_action"],
            PyValue::from("NONE"),
            "{kind}: {first_result:?}"
        );
        assert_eq!(
            wal_tx_bytes_since(&h, first_tx_count),
            b"cd /new\n",
            "{kind}: takeover 之後第一筆不得送救援鍵"
        );
        assert!(
            first_recovery_rx.try_recv().is_err(),
            "{kind}: takeover 之後第一筆不得把救援鍵排入 writer"
        );
        assert_eq!(state_of(&h), "READY", "{kind}: 第一筆 U 之後 session 維持 READY");
        h.tx_handle().set_enqueue_hook_for_test(None);
        h.rx.set_regex_wait_enter_hook_for_test(None);
    } else {
        let first_recovery_enqueued = first_recovery_rx.recv_timeout(Duration::from_secs(5));
        assert!(
            first_recovery_enqueued.is_ok(),
            "R3 first recovery enqueue missing: barrier={kind}, command={:?}, state={:?}, tx={:?}",
            h.command_get(&first),
            state_of(&h),
            wal_tx_bytes_since(&h, first_tx_count),
        );
        h.wait_for("R3 first command recovery TX", |rig| {
            wal_tx_bytes_since(rig, first_tx_count) == b"cd /new\n\x03"
        });
        h.tx_handle().set_enqueue_hook_for_test(None);
        first_recovery_wait_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("R3 first recovery prompt waiter 已進入明確等待");
        let _ = h.wait_done(&first);
    }
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "{kind}: barrier 後被攔截的 root@new:/# 不得寫回 evidence"
    );
    bc22_assert_zero_decision_meta(&h, &first, &format!("i294_r3_assert_barrier first terminal ({kind})"));

    let tx_count = h.wal_tx_payloads().len();
    let (timeout_tx, timeout_rx) = crossbeam_channel::bounded(1);
    let (recovery_tx, recovery_rx) = crossbeam_channel::bounded(1);
    let (recovery_wait_tx, recovery_wait_rx) = crossbeam_channel::bounded(1);
    if !human_tx_seen {
        // 第一命令已消耗 fake Ctrl-C reply；第二次 recovery 由具名 waiter 事件後明確注入。
        h.dev.clear_replies();
        h.rx
            .set_regex_wait_enter_hook_for_test(Some(Arc::new(move || {
                recovery_wait_tx
                    .send(())
                    .expect("R3 recovery prompt regex waiter 已建立 deadline");
            })));
        h.tx_handle()
            .set_enqueue_hook_for_test(Some(Arc::new(move |class, _| {
                if class == TxClass::SystemRecoverKey {
                    recovery_tx
                        .send(())
                        .expect("R3 follow-up recovery key was enqueued");
                }
            })));
    }
    if human_tx_seen {
        h.rx
            .set_human_timeout_decision_hook_for_test(Some(Arc::new(move || {
                timeout_tx
                    .send(())
                    .expect("R3 human timeout decision observed");
            })));
    } else {
        h.rx
            .set_timeout_rescue_attempt_hook_for_test(Some(Arc::new(move || {
                timeout_tx
                    .send(())
                    .expect("R3 no-human timeout decision observed");
            })));
    }
    let second = h.submit_with("printf R3_STALE", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf R3_STALE\n");
    if human_tx_seen {
        h.rx
            .record_human_tx_for_test(b"echo R3_HUMAN\n", &*h.clock);
    }
    let (evaluated_rx, resume_evaluation_tx) =
        pause_on_snapshot_accepted(&h.rx, |snapshot| {
            snapshot.text.contains("printf R3_STALE")
                && snapshot.text.contains("STAL E")
                && snapshot.text.ends_with("root@new:/# ")
        });
    h.inject_rx_reader_processed(b"printf R3_STALE\r\nSTAL Eroot@new:/# ");
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已判定 stale evidence 後續 snapshot 不匹配");
    assert!(evaluated.contains("printf R3_STALE") && evaluated.ends_with("root@new:/# "));
    resume_evaluation_tx
        .send(())
        .expect("釋放已判定的 stale evidence snapshot");
    assert_eq!(
        h.command_get(&second)["status"],
        PyValue::from("running"),
        "{kind}: stale root@new:/# 不得完成後續命令：human={human_tx_seen}"
    );
    bc22_assert_zero_decision_meta(&h, &second, &format!("i294_r3_assert_barrier second running ({kind})"));
    h.clock.advance(Duration::from_millis(201));
    timeout_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R3 stale evidence follow-up reached named timeout decision");
    if !human_tx_seen {
        recovery_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("R3 follow-up recovery key enqueue event");
        h.wait_for("R3 follow-up recovery TX", |rig| {
            wal_tx_bytes_since(rig, tx_count) == b"printf R3_STALE\n\x03"
        });
        recovery_wait_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("R3 follow-up recovery prompt waiter 已建立 timeout deadline");
        h.tx_handle().set_enqueue_hook_for_test(None);
        if kind == "takeover" {
            h.inject_rx_reader_processed(b"^C\r\nroot@t:/# ");
        } else {
            h.advance(Duration::from_millis(201));
        }
    }
    let result = h.wait_done(&second);
    bc22_assert_zero_decision_meta(&h, &second, &format!("i294_r3_assert_barrier second terminal ({kind})"));
    assert!(
        h.rx.prompt_evidence_literal_for_test().is_none(),
        "{kind}: 後續歧義不得重新學習 root@new:/#"
    );
    let tx = wal_tx_bytes_since(&h, tx_count);
    if human_tx_seen {
        assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
        assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
        assert_eq!(
            tx,
            b"printf R3_STALE\n"
        );
    } else {
        match result["status"].as_str() {
            Some("done") => {
                assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
                assert_eq!(
                    tx,
                    b"printf R3_STALE\n\x03"
                );
            }
            Some("error") => {
                assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
                assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
                assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
                assert!(
                    tx.strip_prefix(b"printf R3_STALE\n").is_some_and(|rescue| {
                        rescue
                            .iter()
                            .all(|byte| matches!(*byte, b'\x03' | b'\x04' | b'\n'))
                    }),
                    "{kind}: timeout 只可沿既有 recovery 傳救援鍵，不得重送命令：{tx:?}"
                );
            }
            other => panic!("stale evidence 後續命令得到非預期狀態：{other:?}: {result:?}"),
        }
    }
    let state = state_of(&h);
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: second,
        from_chunk: 0,
        limit: 10,
    });
    let tail_error = tail.get("error_code").cloned().unwrap_or(PyValue::Null);
    (result, tx, state, tail_error)
}

#[test]
fn i294_r3_barriers_never_revive_stale_evidence_with_human_or_without_human() {
    for kind in ["clear", "profile", "takeover"] {
        for human_tx_seen in [false, true] {
            let _ = i294_r3_assert_barrier_does_not_revive_evidence(kind, human_tx_seen);
        }
    }
}

fn bc22_daily_row_049_exact_outcomes() {
    for kind in ["clear", "profile", "takeover"] {
        for human_tx_seen in [false, true] {
            let (result, tx, state, tail_error) =
                i294_r3_assert_barrier_does_not_revive_evidence(kind, human_tx_seen);
            let (status, stdout, error_code, recovery, expected_tx, expected_state) =
                match (kind, human_tx_seen) {
                    ("clear", false) | ("profile", false) => (
                        "error",
                        "",
                        Some("PROMPT_TIMEOUT"),
                        "NONE",
                        b"printf R3_STALE\n\x03".as_slice(),
                        "ATTACHED",
                    ),
                    ("clear", true) | ("profile", true) | ("takeover", true) => (
                        "error",
                        "printf R3_STALE\nSTAL Eroot@new:/# ",
                        Some("PROMPT_TIMEOUT"),
                        "NONE",
                        b"printf R3_STALE\n".as_slice(),
                        "READY",
                    ),
                    ("takeover", false) => (
                        "done",
                        "STAL Eroot@new:/# ^C",
                        None,
                        "CTRL_C",
                        b"printf R3_STALE\n\x03".as_slice(),
                        "READY",
                    ),
                    _ => unreachable!(),
                };
            assert_eq!(result["status"], PyValue::from(status), "{kind}: {result:?}");
            assert_eq!(result["stdout"], PyValue::from(stdout), "{kind}: {result:?}");
            assert_eq!(result["partial"], PyValue::Bool(true), "{kind}: {result:?}");
            assert_eq!(
                result["error_code"],
                error_code.map_or(PyValue::Null, PyValue::from),
                "{kind}: {result:?}"
            );
            assert_eq!(result["recovery_action"], PyValue::from(recovery), "{kind}: {result:?}");
            assert_eq!(tx, expected_tx, "{kind}/human={human_tx_seen}: TX");
            assert_eq!(state, expected_state, "{kind}/human={human_tx_seen}");
            if kind == "takeover" && !human_tx_seen {
                assert_eq!(tail_error, PyValue::from("PROMPT_TIMEOUT_RECOVERED"));
            }
        }
    }
}

#[test]
fn i294_r3_long_prefix_with_different_tail_never_completes_or_learns() {
    for human_tx_seen in [false, true] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.rx.clear();
        let prefix = format!("root@t:/{}# ", "x".repeat(2_000));
        h.inject_rx_reader_processed(format!("\r\n{prefix}").as_bytes());
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with("printf R3_LONG", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf R3_LONG\n");
        if human_tx_seen {
            h.rx
                .record_human_tx_for_test(b"echo R3_HUMAN\n", &*h.clock);
        }
        let (evaluated_rx, resume_evaluation_tx) =
            pause_on_snapshot_accepted(&h.rx, |snapshot| {
                snapshot.text.contains("printf R3_LONG")
                    && snapshot.text.contains("OUT")
                    && snapshot.text.ends_with("root@t:/different# ")
            });
        h.inject_rx_reader_processed(b"printf R3_LONG\r\nOUT\r\nroot@t:/different# ");
        let evaluated = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("長前綴 snapshot 已通過 evaluator 一致性檢查");
        assert!(evaluated.contains("printf R3_LONG") && evaluated.ends_with("root@t:/different# "));
        resume_evaluation_tx
            .send(())
            .expect("釋放已判定的長前綴 snapshot");
        if human_tx_seen {
            assert_eq!(
                h.command_get(&id)["status"],
                PyValue::from("running"),
                "長前綴與不同尾端不得互證：human={human_tx_seen}"
            );
            bc22_assert_zero_decision_meta(&h, &id, "i294_r3_long_prefix running");
            i294_r3_advance_until_done(&h, &id, "R3 long prefix timeout");
        }
        let result = h.wait_done(&id);
        if human_tx_seen {
            bc22_assert_zero_decision_meta(&h, &id, "i294_r3_long_prefix timeout");
            assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
            assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
            assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
        } else {
            // 設計 r2f2d4 §3.9 A 表（列 43）：無 human 時長前綴與不同尾端仍當筆完成，但不學 evidence。
            bc22_assert_cmd_decision_meta(
                &h,
                &id,
                Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
                &["printf R3_LONG", "OUT", "root@t:/different# "],
                "i294_r3_long_prefix terminal",
            );
            assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
            assert_eq!(result["stdout"], PyValue::from("OUT"), "{result:?}");
            assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
            assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
            assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
        }
        assert!(
            h.rx.prompt_evidence_literal_for_test().is_none(),
            "長前綴與不同尾端不得學成 evidence"
        );
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf R3_LONG\n"
        );
    }
}

#[test]
fn i294_r3_trimmed_echo_prefix_line_start_never_mutually_confirms() {
    for human_tx_seen in [false, true] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.rx.clear();
        let prefix = format!("root@t:/{}# ", "x".repeat(131_060));
        h.inject_rx_reader_processed(format!("\r\n{prefix}").as_bytes());
        let id = h.submit_with("printf R3_TRIM", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf R3_TRIM\n");
        if human_tx_seen {
            h.rx
                .record_human_tx_for_test(b"echo R3_HUMAN\n", &*h.clock);
        }
        let rx_revision_before = h.rx.snapshot_from(0).revision;
        let (evaluated_rx, resume_evaluation_tx) =
            pause_on_snapshot_accepted(&h.rx, move |snapshot| {
                snapshot.revision > rx_revision_before
                    && snapshot.text.contains("OUT")
                    && snapshot.text.ends_with("root@t:/different# ")
            });
        h.inject_rx_reader_processed(b"printf R3_TRIM\r\nOUT\r\nroot@t:/different# ");
        let evaluated = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| {
                panic!(
                    "evaluator 已判定 trimmed prefix 負例 snapshot 不匹配: window={:?}, progress={:?}",
                    h.rx.snapshot_from(0).text,
                    h.rx.snapshot_wait_progress_for_test()
                )
            });
        assert!(evaluated.contains("OUT") && evaluated.ends_with("root@t:/different# "));
        resume_evaluation_tx
            .send(())
            .expect("釋放已判定的 trimmed prefix snapshot");
        assert!(
            h.rx.snapshot_from(0).trimmed_before_from,
            "R3 測試必須確實修剪跨 TX 前綴所在行首"
        );
        if human_tx_seen {
            assert_eq!(
                h.command_get(&id)["status"],
                PyValue::from("running"),
                "human TX 後不得由甲剝除或以乙互證"
            );
            bc22_assert_zero_decision_meta(&h, &id, "i294_r3_trimmed_echo_prefix running");
            i294_r3_advance_until_done(&h, &id, "R3 trimmed prefix timeout");
        }
        let result = h.wait_done(&id);
        if human_tx_seen {
            bc22_assert_zero_decision_meta(&h, &id, "i294_r3_trimmed_echo_prefix timeout");
            assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
            assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
            assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
        } else {
            bc22_assert_cmd_decision_meta(
                &h,
                &id,
                Some(Bc22ExpectedMeta::regex_tail(
                    &["regex_only", "tx_boundary_echo_assumed"],
                    true,
                    false,
                )),
                &["printf R3_TRIM", "OUT", "root@t:/different# "],
                "i294_r3_trimmed_echo_prefix terminal",
            );
            assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
            assert_eq!(result["stdout"], PyValue::from("OUT"), "{result:?}");
            assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
            assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
            assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
        }
        assert!(h.rx.prompt_evidence_literal_for_test().is_none());
    }
}

#[test]
fn i294_r4_cross_tx_prefix_waits_for_real_human_effect_guard() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-r4-real-human-effect");
    h.rx.clear();
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");

    let human_starts = h.rx.human_submit_start_count_for_test();
    let human_generation = h.rx.human_tx_state().generation;
    let (pump_paused_tx, pump_paused_rx) = crossbeam_channel::bounded(1);
    let (release_pump_tx, release_pump_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_human_pump_before_take_hook_for_test(Some(Arc::new(move || {
            pump_paused_tx
                .send(())
                .expect("R4 human job 到達 writer 前屏障");
            release_pump_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("R4 測試釋放 human pump");
        })));
    console.push_input(b"echo R4_HUMAN\n");
    pump_paused_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("真實 HumanTx effect 已建立 guard");
    assert_eq!(h.rx.human_in_flight_for_test(), 1);
    assert_eq!(
        h.rx.human_submit_start_count_for_test(),
        human_starts,
        "HumanTx 尚未成功入 writer，不得增加 submit 計數"
    );
    assert_eq!(
        h.rx.human_tx_state().generation,
        human_generation,
        "HumanTx 尚未登錄，不得推進 TX generation"
    );
    assert!(
        !h.rx.snapshot_from(0).tx_submit_pending,
        "writer 前屏障只覆蓋 HumanTx guard 與 pump channel"
    );

    let command = "printf R4_GUARDED";
    let (wait_started_tx, wait_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            wait_started_tx
                .send(())
                .expect("R4 command completion waiter 已開始");
        })));
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, format!("{command}\n").as_bytes());
    wait_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R4 command 已進入 completion wait");

    let (checks, _) = h.rx.snapshot_wait_progress_for_test();
    h.inject_rx_reader_processed(
        format!("{command}\r\nGUARDED\r\nroot@t:/# ").as_bytes(),
    );
    let evaluated = h.rx.wait_for_snapshot_wait_progress_for_test(
        checks,
        h.rx.snapshot_len(),
        Duration::from_secs(5),
    );
    let (evaluated_rx, resume_evaluation_tx) = pause_on_snapshot_accepted(&h.rx, move |snapshot| {
        snapshot.text.contains(command)
            && snapshot.text.contains("GUARDED")
            && snapshot.text.ends_with("root@t:/# ")
    });
    let evaluated_snapshot = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R4 completion snapshot 已通過一致性檢查");
    assert!(
        evaluated_snapshot.contains(command) && evaluated_snapshot.ends_with("root@t:/# "),
        "{evaluated_snapshot:?}"
    );
    let snapshot = h.rx.snapshot_from(0);
    assert!(
        evaluated,
        "跨 TX bare echo 必須在 human guard 仍在途時重新評估: in_flight={}, submit_pending={}, revision={}",
        snapshot.human_in_flight,
        snapshot.tx_submit_pending,
        snapshot.revision,
    );
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "human guard 在途時不得以跨 TX 前綴完成 agent 命令"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i294_r4_cross_tx_prefix first running");
    assert!(
        h.rx.prompt_evidence_literal_for_test().is_none(),
        "human guard 在途的跨 TX 前綴不得寫回 evidence"
    );

    h.advance(Duration::from_millis(201));
    resume_evaluation_tx
        .send(())
        .expect("釋放已接受的 R4 human snapshot");
    let first = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r4_cross_tx_prefix first terminal");
    assert_eq!(first["status"], PyValue::from("error"), "{first:?}");
    assert_eq!(
        first["stdout"],
        PyValue::from("GUARDED\nroot@t:/# "),
        "human effect guard timeout stdout 必須逐字元相等"
    );
    assert_eq!(first["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{first:?}");
    assert_eq!(first["partial"], PyValue::Bool(true), "{first:?}");
    assert_eq!(first["recovery_action"], PyValue::from("NONE"), "{first:?}");
    assert!(h.rx.prompt_evidence_literal_for_test().is_none());

    release_pump_tx.send(()).expect("釋放真實 HumanTx job");
    h.wait_for("R4 HumanTx writer report 與 guard 結算", |rig| {
        rig.rx.human_in_flight_for_test() == 0
            && rig.rx.human_tx_state().generation > human_generation
    });
    wait_tx(&h, b"echo R4_HUMAN\n");
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    h.wait_for("R4 human pending 已由 TX 後 prompt 結案", |rig| {
        !rig.rx.human_tx_state().pending_human
    });

    let next = h.submit_ok("printf R4_AFTER");
    wait_tx(&h, b"printf R4_AFTER\n");
    h.inject_rx_processed(
        b"printf R4_AFTER\r\nAFTER\r\nroot@t:/# ",
    );
    let next_result = h.wait_done(&next);
    bc22_assert_cmd_decision_meta(
        &h,
        &next,
        Some(Bc22ExpectedMeta::mutual_echo_proven()),
        &["printf R4_AFTER", "AFTER", "root@t:/# "],
        "i294_r4_cross_tx_prefix next terminal",
    );
    assert_eq!(next_result["status"], PyValue::from("done"), "{next_result:?}");
    assert_eq!(next_result["stdout"], PyValue::from("AFTER"));
    assert_eq!(next_result["partial"], PyValue::Bool(false));
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# ")
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf R4_GUARDED\necho R4_HUMAN\nprintf R4_AFTER\n",
        "guard 釋放後 liveness 恢復不得增加或重送 TX"
    );
}

#[test]
fn i294_r1_ready_evidence_rejects_probe_echo_old_prompt_and_async_output() {
    for response in ["probe-echo", "old-prompt", "async-output"] {
        for fragmented in [false, true] {
            i294_r1_run_ready_evidence_case(response, fragmented, I294R1Asserts::Frozen);
        }
    }
}

#[test]
fn i294_r1_no_echo_known_prompt_requires_true_last_line_start() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf INLINE", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf INLINE\n");

    h.inject_rx_processed(b"abc");
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "無 echo 的 stdout 片段不能完成"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i294_r1_no_echo_known_prompt inline running");
    // 設計 r2f2d4 §3.9 A 表（列 27）：無 human、無 echo，但尾端是相等的完整已知 prompt 字面時，
    // 精確裁切並當筆完成；等待的是正式匹配事件，不再等到 PROMPT_TIMEOUT。
    let (matched_rx, resume_matched_tx) =
        pause_on_snapshot_match(&h.rx, |snapshot| snapshot.text.ends_with("root@t:/# "));
    h.inject_rx_reader_processed(b"root@t:/# ");
    let matched = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("no-echo inline prompt snapshot 已由 evaluator 正式匹配");
    assert_eq!(matched, "abcroot@t:/# ");
    bc22_assert_zero_decision_meta(&h, &id, "i294_r1_no_echo_known_prompt inline pre-commit");
    resume_matched_tx
        .send(())
        .expect("釋放已匹配的 no-echo inline prompt snapshot");
    h.rx.set_snapshot_wait_match_hook_for_test(None);
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["abc", "root@t:/# "],
        "i294_r1_no_echo_known_prompt inline terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("abc"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf INLINE\n");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test().as_deref(),
        Some("root@t:/# "),
        "精確 suffix 完成不改變既有 evidence"
    );

    let line_start = h.submit_ok("printf LINE");
    wait_tx(&h, b"printf LINE\n");
    h.inject_rx_processed(b"line output\r\nroot");
    assert_eq!(h.command_get(&line_start)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &line_start, "i294_r1_no_echo_known_prompt line_start running");
    h.inject_rx_processed(b"@t:/# ");
    let result = h.wait_done(&line_start);
    bc22_assert_cmd_decision_meta(
        &h,
        &line_start,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["line output", "root@t:/# "],
        "i294_r1_no_echo_known_prompt line_start terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("line output"));
    assert_eq!(result["partial"], PyValue::Bool(false));
}

#[test]
fn i294_r2_no_echo_line_start_prefix_prompt_completes_without_rescue() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@prplOS:/# ");
    h.dev
        .on_tx_reply(b"\x03", b"^C\r\nroot@prplOS:/# ");
    h.rx.clear();

    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf P7_COM_OK", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf P7_COM_OK\n");
    let (checks, end) = h.rx.snapshot_wait_progress_for_test();
    h.inject_rx_reader_processed(b"\r\nP7_COM_OK\r\nroot@prplOS");
    h.clock.advance(Duration::from_millis(51));
    assert!(
        h.rx.wait_for_snapshot_wait_progress_for_test(checks, end, Duration::from_secs(5)),
        "完整匹配到裸 identity 的 no-echo snapshot 已由 evaluator 檢查"
    );
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "無尾端特徵的裸 identity prefix 不得提前完成"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i294_r2_no_echo_line_start_prefix running");
    // 完成由補齊的 prompt 尾端觸發；等正式匹配事件，不在提交前以實時節奏推進 FakeClock。
    let (matched_rx, resume_matched_tx) =
        pause_on_snapshot_match(&h.rx, |snapshot| snapshot.text.ends_with("root@prplOS:/# "));
    h.inject_rx_reader_processed(b":/# ");
    let matched = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("補齊尾端特徵的 no-echo prompt 已由 evaluator 正式匹配");
    assert!(matched.ends_with("root@prplOS:/# "), "{matched:?}");
    bc22_assert_zero_decision_meta(&h, &id, "i294_r2_no_echo_line_start_prefix pre-commit");
    resume_matched_tx
        .send(())
        .expect("釋放已匹配的 no-echo prefix prompt snapshot");
    h.rx.set_snapshot_wait_match_hook_for_test(None);

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
        &["P7_COM_OK", "root@prplOS:/# "],
        "i294_r2_no_echo_line_start_prefix terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("P7_COM_OK"));
    assert_eq!(result["partial"], PyValue::Bool(false));
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf P7_COM_OK\n",
        "完成候選不得送出 timeout rescue"
    );
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));
}

#[test]
fn i294_r2_echo_line_start_prefix_prompt_completes_without_rescue() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", "root@prplOS");
    let h = ActorRig::new(&profile).ready_with_prompt(b"root@prplOS:/# ");
    h.rx.clear();

    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf P7_COM_OK", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf P7_COM_OK\n");
    let (checks, end) = h.rx.snapshot_wait_progress_for_test();
    h.inject_rx_reader_processed(b"printf P7_COM_OK\r\nP7_COM_OK\r\nroot@prplOS");
    h.clock.advance(Duration::from_millis(51));
    assert!(
        h.rx.wait_for_snapshot_wait_progress_for_test(checks, end, Duration::from_secs(5)),
        "完整匹配到裸 identity 的 echo snapshot 已由 evaluator 檢查"
    );
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "echo 後的裸 identity prefix 缺少尾端特徵時不得提前完成"
    );
    // 編排者裁決 NR-2：只改同步。完成由補齊的 prompt 尾端觸發；等正式匹配事件，不在提交前以實時
    // 節奏推進 FakeClock（那會在線性化之前把 0.2 s 期限推過）。刺激與斷言值不變。
    let (matched_rx, resume_matched_tx) =
        pause_on_snapshot_match(&h.rx, |snapshot| snapshot.text.ends_with("root@prplOS:/# "));
    h.inject_rx_reader_processed(b":/# ");
    matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("補齊尾端特徵的 echo prefix prompt 已由 evaluator 正式匹配");
    resume_matched_tx
        .send(())
        .expect("釋放已匹配的 echo prefix prompt snapshot");
    h.rx.set_snapshot_wait_match_hook_for_test(None);

    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("P7_COM_OK"));
    assert_eq!(result["partial"], PyValue::Bool(false));
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf P7_COM_OK\n",
        "完成候選不得送出 timeout rescue"
    );
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));
}

#[test]
fn i294_r1_timeout_candidate_matrix_preserves_no_candidate_recovery() {
    use sw_core::tx_writer::TxClass;

    for silence_entry in [false, true] {
        for echo_found in [false, true] {
            let label = format!("candidate/no-candidate silence={silence_entry} echo={echo_found}");
            let h = ActorRig::new(SHELL_PROFILE).ready();
            let tx_count = h.wal_tx_payloads().len();
            let (recovery_wait_tx, recovery_wait_rx) = crossbeam_channel::bounded(1);
            h.rx
                .set_regex_wait_enter_hook_for_test(Some(Arc::new(move || {
                    recovery_wait_tx
                        .send(())
                        .expect("row 41 recovery prompt waiter 已建立");
                })));
            let command = format!("printf R1_{silence_entry}_{echo_found}");
            let id = h.submit_with(&command, |request| {
                request.timeout_s = 0.2;
                if silence_entry {
                    request.expected_duration_s = Some(1.0);
                }
            });
            wait_tx(&h, format!("{command}\n").as_bytes());
            let mut raw = if echo_found {
                format!("{command}\r\nno candidate\r\n").into_bytes()
            } else {
                b"no candidate\r\n".to_vec()
            };
            let (evaluated_rx, resume_evaluation_tx) =
                bc22_daily_wait_for_snapshot_classification(&h, "no candidate");
            h.inject_rx_reader_processed(&raw);
            let (matched, evaluated) = evaluated_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("無候選輸出 snapshot 已分類");
            assert!(!matched, "無候選輸出不可完成：{evaluated:?}");
            assert!(evaluated.contains("no candidate"), "{label}: {evaluated:?}");
            bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r1_timeout_candidate no-cand running ({label})"));
            let (attempt_tx, attempt_rx) = crossbeam_channel::bounded(1);
            h.rx
                .set_timeout_rescue_attempt_hook_for_test(Some(Arc::new(move || {
                    attempt_tx.send(()).expect("row 41 no-candidate timeout 已開始判讀");
                })));
            let (recovery_tx, recovery_rx) = crossbeam_channel::bounded(1);
            h.tx_handle()
                .set_enqueue_hook_for_test(Some(Arc::new(move |class, _| {
                    if class == TxClass::SystemRecoverKey {
                        recovery_tx.send(()).expect("row 41 recovery key 已排入 writer");
                    }
                })));
            h.advance(Duration::from_millis(if silence_entry { 1_001 } else { 201 }));
            resume_evaluation_tx
                .send(())
                .expect("釋放已接受的無候選 snapshot");
            attempt_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("row 41 timeout 已進入 no-candidate 判讀");
            recovery_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("row 41 recovery key enqueue event");
            h.wait_for(&format!("{label} recovery TX"), |rig| {
                wal_tx_bytes_since(rig, tx_count)
                    == [format!("{command}\n").as_bytes(), b"\x03"].concat()
            });
            h.tx_handle().set_enqueue_hook_for_test(None);
            recovery_wait_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("row 41 recovery prompt waiter 已進入明確等待");
            h.inject_rx_reader_processed(b"^C\r\nroot@t:/# ");
            let result = h.wait_done(&id);
            bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r1_timeout_candidate no-cand terminal ({label})"));
            assert_eq!(result["status"], PyValue::from("done"), "{label}: {result:?}");
            assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{label}: {result:?}");
            assert_eq!(result["partial"], PyValue::Bool(true), "{label}: {result:?}");
            let expected_tx = format!("{command}\n").into_bytes();
            raw = expected_tx;
            raw.push(0x03);
            assert_eq!(
                wal_tx_bytes_since(&h, tx_count),
                raw,
                "{label}: 無候選必須保留基線救援 TX"
            );
        }
    }

    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
    );
    for silence_entry in [false, true] {
        let h = ActorRig::new(&profile).ready();
        let tx_count = h.wal_tx_payloads().len();
        let command = format!("printf R1_CANDIDATE_{silence_entry}");
        let id = h.submit_with(&command, |request| {
            request.timeout_s = 0.2;
            if silence_entry {
                request.expected_duration_s = Some(1.0);
            }
        });
        wait_tx(&h, format!("{command}\n").as_bytes());
        // 設計 r2f2d4 §3.9 A 表（列 41）：整行尾 prompt 候選改為當筆完成並整行裁掉；
        // silence 與 absolute 兩種期限設定都不得等到 timeout，因此這裡不推進 FakeClock。
        let evidence_before = h.rx.prompt_evidence_literal_for_test();
        let (evaluated_rx, resume_evaluation_tx) =
            bc22_daily_wait_for_snapshot_classification(&h, "candidate root@new:/# ");
        h.inject_rx_reader_processed(format!("{command}\r\ncandidate root@new:/# ").as_bytes());
        let (matched, evaluated) = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("尾 prompt 候選 snapshot 已分類");
        bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r1_timeout_candidate cand pre-commit (silence={silence_entry})"));
        if !matched {
            // 候選被否決時讓命令走到終態再報告，避免 waiter 停在掛鉤裡。
            h.advance(Duration::from_millis(if silence_entry { 1_001 } else { 201 }));
        }
        resume_evaluation_tx
            .send(())
            .expect("釋放已分類的尾 prompt 候選 snapshot");
        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
            &[command.as_str(), "candidate root@new:/# "],
            &format!("i294_r1_timeout_candidate cand terminal (silence={silence_entry})"),
        );
        assert!(
            matched,
            "尾 prompt 候選應在期限前當筆完成：silence={silence_entry}, {evaluated:?}, {result:?}"
        );
        assert!(evaluated.ends_with("candidate root@new:/# "), "{evaluated:?}");
        assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
        assert_eq!(result["stdout"], PyValue::from(""), "{result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
        assert_eq!(
            h.rx.prompt_evidence_literal_for_test(),
            evidence_before,
            "heuristic 完成不得更新 prompt evidence"
        );
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            format!("{command}\n").as_bytes(),
            "尾 prompt 候選完成不送救援 TX"
        );
    }
}

fn i294_r1_prompt_evidence_barrier(kind: &str, asserts: I294R1Asserts) {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^root@(?:t|new):/#[ \t]*$",
    );
    let h = ActorRig::new(&profile).ready();
    h.dev
        .on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_prompt_evidence_before_write_hook_for_test(Some(Arc::new(move |snapshot| {
            entered_tx
                .send(snapshot.clone())
                .expect("prompt evidence barrier snapshot");
            release_rx.recv().expect("release prompt evidence barrier");
        })));

    h.inject_rx_reader_processed(b"\r\n");
    let id = h.submit_with("cd /new", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"cd /new\n");
    h.inject_rx_reader_processed(b"root@new:/# cd /new\r\nroot@new:/# ");
    let stale = entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已辨識新 prompt evidence");
    assert!(
        stale.text.contains("cd /new") && stale.text.ends_with("root@new:/# "),
        "prompt evidence hook 必須屬於本次命令 snapshot：{:?}",
        stale.text
    );
    assert!(stale.prompt_evidence.is_some(), "READY 應已提供舊 evidence");
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r1_prompt_evidence_barrier first pre-barrier ({kind})"));
    match kind {
        "clear" => h.rx.clear(),
        "profile" => h
            .rx
            .set_human_prompt_regex_for_test(r"(?m)^other@host:.*# "),
        "takeover" => h.rx.activate_epoch_for_test(9),
        other => panic!("未知 prompt evidence barrier: {other}"),
    }
    // 第一筆逾時後若走救援，peer 對 Ctrl-C 的回覆必須在 recovery prompt 等待的 FakeClock 期限內被
    // 讀到。這裡不再用實時節奏推進 FakeClock 去「碰運氣」：在 waiter 進入時暫停，確認回覆已由 reader
    // 追加後才放行；沒有走救援的路徑則直接等命令終態。
    let (recovery_wait_tx, recovery_wait_rx) = crossbeam_channel::bounded(1);
    let (resume_recovery_tx, resume_recovery_rx) = crossbeam_channel::bounded::<()>(1);
    h.rx
        .set_regex_wait_enter_hook_for_test(Some(Arc::new(move || {
            recovery_wait_tx
                .send(())
                .expect("row 40 第一筆的 recovery prompt waiter 已建立");
            let _ = resume_recovery_rx.recv();
        })));
    h.advance(Duration::from_millis(201));
    release_tx.send(()).expect("release evidence writeback");
    let safety_net = Instant::now() + Duration::from_secs(5);
    loop {
        if recovery_wait_rx.try_recv().is_ok() {
            h.wait_for("row 40 第一筆 Ctrl-C 的回覆已由 reader 追加", |rig| {
                rig.rx.snapshot_from(0).text.ends_with("^C\r\nroot@t:/# ")
            });
            resume_recovery_tx
                .send(())
                .expect("釋放 row 40 第一筆的 recovery prompt waiter");
            break;
        }
        if is_done(&h, &id) {
            break;
        }
        assert!(
            Instant::now() < safety_net,
            "{kind}: 第一筆既未進入救援等待也未結束：{:?}",
            h.command_get(&id)
        );
        std::thread::yield_now();
    }
    let first = h.wait_done(&id);
    h.rx.set_regex_wait_enter_hook_for_test(None);
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r1_prompt_evidence_barrier first terminal ({kind})"));
    let label = format!("{kind}, asserts={asserts:?}");
    if asserts != I294R1Asserts::NewCommandOnly {
        assert!(
            first["status"].as_str() != Some("done")
                || first["recovery_action"].as_str() == Some("CTRL_C"),
            "{label}: 舊 snapshot 不得在 barrier 後直接完成：{first:?}"
        );
    }
    // 列 40 第二筆的初始條件（E=∅）；同時也是第一筆 stale 保護的一部分。
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "{label}: barrier 後不得寫回被攔截的新 evidence"
    );

    h.inject_rx_reader_processed(b"\r\n");
    let tx_count = h.wal_tx_payloads().len();
    let rx_count = h
        .wal_all_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .count();
    let (event_tx, event_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let watch = Arc::new(Bc22DailyDecisionWatch {
        rx: Arc::clone(&h.rx),
        events: event_tx,
        resume: resume_rx,
        matches: Arc::new(|snapshot| {
            snapshot.contains("printf AFTER_BARRIER")
                && snapshot.contains("AFTER")
                && snapshot.ends_with("root@new:/# ")
        }),
    });
    h.rx
        .set_snapshot_wait_decision_hook_for_test(Some(watch.hook()));
    let second = h.submit_with("printf AFTER_BARRIER", |request| {
        request.timeout_s = 0.2
    });
    wait_tx(&h, b"printf AFTER_BARRIER\n");
    let second_rx: &[u8] = b"printf AFTER_BARRIER\r\nAFTER\r\nroot@new:/# ";
    h.inject_rx_reader_processed(second_rx);
    let (matched, evaluated) = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("barrier 後第二筆命令的 snapshot 已由完成 predicate 分類");
    bc22_assert_zero_decision_meta(&h, &second, &format!("i294_r1_prompt_evidence_barrier second pre-commit ({label})"));
    if !matched {
        // 候選被否決時推進到期限，讓命令走到終態；完成與否由下方依模式斷言。
        h.clock.advance(Duration::from_millis(201));
        h.send_control(ControlEvent::Tick);
    }
    resume_tx
        .send(())
        .expect("釋放 barrier 後第二筆命令的分類結果");
    let result = h.wait_done(&second);
    if matched {
        bc22_assert_cmd_decision_meta(
            &h,
            &second,
            Some(Bc22ExpectedMeta::regex_tail(&["regex_only"], true, false)),
            &["printf AFTER_BARRIER", "AFTER", "root@new:/# "],
            &format!("i294_r1_prompt_evidence_barrier second terminal ({label})"),
        );
    } else {
        bc22_assert_zero_decision_meta(&h, &second, &format!("i294_r1_prompt_evidence_barrier second timeout ({label})"));
    }
    assert!(
        evaluated.contains("printf AFTER_BARRIER") && evaluated.ends_with("root@new:/# "),
        "{label}: {evaluated:?}"
    );

    if asserts != I294R1Asserts::ProtectionOnly {
        // 設計 r2f2d4 §3.9 A 表（列 40）：proposal 被 barrier 撤銷不構成後續新命令的黑名單；
        // 第二筆當筆完成，改前為 running→error／PROMPT_TIMEOUT。
        assert!(
            matched,
            "{label}: barrier 後的新命令應由當筆 echo 與尾 prompt 完成：{result:?}"
        );
        assert_eq!(result["status"], PyValue::from("done"), "{label}: {result:?}");
        assert_eq!(result["stdout"], PyValue::from("AFTER"), "{label}: {result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "{label}: {result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "{label}: {result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{label}: {result:?}");
    }
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf AFTER_BARRIER\n",
        "{label}: 第二筆不得送救援 TX"
    );
    assert!(
        h.rx.prompt_evidence_literal_for_test().is_none(),
        "{label}: 後續命令不得讓 stale evidence 復活"
    );
    if asserts == I294R1Asserts::NewCommandOnly {
        let actual_rx: Vec<u8> = wal_rx_payloads_since(&h, rx_count)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(actual_rx, second_rx, "{label}: 列 40 RX WAL 逐 byte 保留");
        assert_eq!(state_of(&h), "READY", "{label}");
    }
}

#[test]
fn i294_r1_prompt_evidence_writeback_clear_profile_and_takeover_barriers() {
    for kind in ["clear", "profile", "takeover"] {
        i294_r1_prompt_evidence_barrier(kind, I294R1Asserts::Frozen);
    }
}

/// 列 40 的新情況：proposal 被三種 barrier 撤銷之後，第二筆新命令的精確結果。
fn bc22_daily_row_040_new_command_after_revoked_proposal() {
    for kind in ["clear", "profile", "takeover"] {
        i294_r1_prompt_evidence_barrier(kind, I294R1Asserts::NewCommandOnly);
    }
}

/// 列 40 的舊保護獨立節點：第一筆的 stale snapshot 不得在 barrier 後直接完成、被攔截的 evidence
/// 不得寫回、後續命令不得讓它復活、零救援 TX。不對第二筆是否完成下斷言（由 `bc22_daily_row_040` 負責）。
#[test]
fn bc22_daily_row_040_stale_proposal_protection() {
    for kind in ["clear", "profile", "takeover"] {
        i294_r1_prompt_evidence_barrier(kind, I294R1Asserts::ProtectionOnly);
    }
}

#[test]
fn i294_r1_exact_router_arrow_prompt_supports_ready_echo_and_no_echo() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^router=>[ \t]*$");
    let h = ActorRig::new(&profile).ready_with_prompt(b"router=> ");

    let ready = h.submit_with("printf READY", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf READY\n");
    let (matched_rx, resume_tx) = pause_on_snapshot_match(&h.rx, |snapshot| {
        snapshot.text.contains("printf READY")
            && snapshot.text.contains("READY")
            && snapshot.text.ends_with("router=> ")
    });
    h.inject_rx_processed(b"printf READY\r\nREADY\r\nrouter=> ");
    let matched = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("router READY 本次命令的完成 snapshot");
    assert!(matched.contains("printf READY") && matched.ends_with("router=> "), "{matched:?}");
    resume_tx.send(()).expect("釋放 router READY completion snapshot");
    h.wait_for("router READY 命令已結算", |rig| is_done(rig, &ready));
    let result = h.wait_done(&ready);
    h.advance(Duration::from_millis(50));
    h.rx.set_snapshot_wait_match_hook_for_test(None);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("READY"));

    h.rx.clear();
    h.inject_rx_reader_processed(b"\r\n");
    let echo = h.submit_with("printf ECHO", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf ECHO\n");
    let (matched_rx, resume_tx) = pause_on_snapshot_match(&h.rx, |snapshot| {
        snapshot.text.contains("printf ECHO")
            && snapshot.text.contains("ECHO")
            && snapshot.text.ends_with("router=> ")
    });
    h.inject_rx_processed(b"router=> printf ECHO\r\nECHO\r\nrouter=> ");
    let matched = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("router echo 本次命令的完成 snapshot");
    assert!(matched.contains("printf ECHO") && matched.ends_with("router=> "), "{matched:?}");
    resume_tx.send(()).expect("釋放 router echo completion snapshot");
    h.wait_for("router echo 命令已結算", |rig| is_done(rig, &echo));
    let result = h.wait_done(&echo);
    h.advance(Duration::from_millis(50));
    h.rx.set_snapshot_wait_match_hook_for_test(None);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("ECHO"));

    let no_echo = h.submit_with("printf NO_ECHO", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf NO_ECHO\n");
    let (matched_rx, resume_tx) = pause_on_snapshot_match(&h.rx, |snapshot| {
        snapshot.text.contains("NO ECHO") && snapshot.text.ends_with("router=> ")
    });
    h.inject_rx_processed(b"NO ECHO\r\nrouter=> ");
    let matched = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("router no-echo 本次命令的完成 snapshot");
    assert!(matched.contains("NO ECHO") && matched.ends_with("router=> "), "{matched:?}");
    resume_tx.send(()).expect("釋放 router no-echo completion snapshot");
    h.wait_for("router no-echo 命令已結算", |rig| is_done(rig, &no_echo));
    let result = h.wait_done(&no_echo);
    h.advance(Duration::from_millis(50));
    h.rx.set_snapshot_wait_match_hook_for_test(None);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("NO ECHO"));
    assert_eq!(result["partial"], PyValue::Bool(false));
}

#[test]
fn i294_r1_path_arrow_output_cannot_become_echo_prefix_evidence() {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^.*=>[ \t]*$",
    );
    let h = ActorRig::new(&profile).ready_with_prompt(b"Path => ");
    h.rx.clear();
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf PATH", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf PATH\n");
    h.inject_rx_processed(b"printf PATH\r\nPath => ");
    let (evaluated_rx, resume_evaluation_tx) = pause_on_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.contains("printf PATH") && snapshot.text.ends_with("Path => ")
    });
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Path => snapshot 已通過一致性檢查");
    assert!(evaluated.contains("printf PATH") && evaluated.ends_with("Path => "), "{evaluated:?}");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "i294_r1_path_arrow_output running");
    resume_evaluation_tx
        .send(())
        .expect("釋放已接受的 Path => snapshot");
    h.advance(Duration::from_millis(201));
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r1_path_arrow_output terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("Path => "), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(h.rx.prompt_evidence_literal_for_test(), None);
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf PATH\n");
}

fn i271_r1_run_shipped_prefix_inline(prompt_regex: &str, prompt: &str) {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", prompt_regex);
    let h = ActorRig::new(&profile).ready_with_prompt(prompt.as_bytes());

    let plain = h.submit_with("printf abc", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf abc\n");
    h.inject_rx_processed(format!("printf abc\r\nabc{prompt}").as_bytes());
    advance_until(
        &h,
        Duration::from_millis(50),
        "prefix printf abc",
        |h| is_done(h, &plain),
    );
    let result = h.wait_done(&plain);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("abc"));

    let nul = h.submit_with("cat model", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"cat model\n");
    let mut raw = b"cat model\r\nmodel\0".to_vec();
    raw.extend_from_slice(prompt.as_bytes());
    h.inject_rx_processed(&raw);
    advance_until(
        &h,
        Duration::from_millis(50),
        "prefix NUL stdout",
        |h| is_done(h, &nul),
    );
    let result = h.wait_done(&nul);
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("model\0"));
    assert_eq!(result["partial"], PyValue::Bool(false));
}

#[test]
fn i271_r1_shipped_prefix_profiles_preserve_inline_stdout_and_nul() {
    i271_r1_run_shipped_prefix_inline(
        r"(?m)^root@prplOS:.*# ",
        "root@prplOS:~# ",
    );
    i271_r1_run_shipped_prefix_inline(
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
        "root@Speedport Smart 4 Typ A:~# ",
    );
}

#[test]
fn i271_no_newline_stdout_and_nul_are_exact() {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
    );
    let h = ActorRig::new(&profile).ready();

    let plain = h.submit_ok("printf abc");
    wait_tx(&h, b"printf abc\n");
    h.inject_rx_processed(b"printf abc\r\nabcroot@t:/# ");
    let plain_result = h.wait_done(&plain);
    assert_eq!(plain_result["stdout"], PyValue::from("abc"));
    assert_eq!(plain_result["partial"], PyValue::Bool(false));

    let nul = h.submit_ok("cat /proc/device-tree/model");
    wait_tx(&h, b"cat /proc/device-tree/model\n");
    h.inject_rx_processed(
        b"cat /proc/device-tree/model\r\nmodel\0root@t:/# ",
    );
    let nul_result = h.wait_done(&nul);
    assert_eq!(nul_result["stdout"], PyValue::from("model\0"));
    assert_eq!(nul_result["partial"], PyValue::Bool(false));
}

#[test]
fn i294_trimmed_no_echo_completion_is_partial() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_ok("printf TRIM");
    wait_tx(&h, b"printf TRIM\n");

    let filler = "x".repeat(131_200);
    h.inject_rx_processed(format!("{filler}TAIL\r\nroot@t:/# ").as_bytes());
    let result = h.wait_done(&id);
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["partial"], PyValue::Bool(true));
    assert!(
        result["stdout"]
            .as_str()
            .is_some_and(|stdout| stdout.ends_with("TAIL")),
        "修剪後仍須保留 snapshot 內的可用輸出：{result:?}"
    );
}

#[test]
fn i271_unknown_prompt_keeps_output_partial() {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
    );
    let h = ActorRig::new(&profile).ready();
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf UNKNOWN", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf UNKNOWN\n");

    // 設計 r2f2d4 §3.9 A 表（列 38）：未知的整行尾 prompt 由 heuristic 當筆完成並整行裁掉，
    // 不再等到 PROMPT_TIMEOUT；evidence 不由 heuristic 更新。
    let evidence_before = h.rx.prompt_evidence_literal_for_test();
    h.inject_rx_processed(b"printf UNKNOWN\r\nUNKNOWNroot@new:/# ");
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["prompt_changed"], true, false)),
        &["printf UNKNOWN", "UNKNOWNroot@new:/# "],
        "i271_unknown_prompt terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(""), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        evidence_before,
        "未知 prompt 不得從任意 regex match 學習"
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf UNKNOWN\n",
        "prompt 身分歧義不得自動送救援鍵"
    );
}

#[test]
fn i271_short_prompt_does_not_cut_inline_stdout() {
    let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)^#[ \t]*$");
    let h = ActorRig::new(&profile).ready_with_prompt(b"# ");
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf abc", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf abc\n");
    h.inject_rx_processed(b"printf abc\r\nabc");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    h.inject_rx_processed(b"# ");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "i271_short_prompt inline running");
    advance_until(&h, Duration::from_millis(200), "short prompt ambiguity", |h| {
        is_done(h, &id)
    });

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i271_short_prompt inline terminal");
    assert_eq!(result["status"], PyValue::from("error"));
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"));
    assert_eq!(result["partial"], PyValue::Bool(true));
    assert_eq!(
        result["stdout"],
        PyValue::from("abc# "),
        "完整 stdout 必須保留：{result:?}"
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"printf abc\n",
        "短 prompt 歧義不得送 Ctrl-C／Ctrl-D"
    );
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));

    let line_prompt = h.submit_ok("printf ok");
    wait_tx(&h, b"printf ok\n");
    h.inject_rx_processed(b"printf ok\r\nok\r\n# ");
    let result = h.wait_done(&line_prompt);
    bc22_assert_cmd_decision_meta(
        &h,
        &line_prompt,
        Some(Bc22ExpectedMeta::regex_tail(
            &["regex_only", "tx_boundary_echo_assumed"],
            true,
            false,
        )),
        &["printf ok", "ok", "# "],
        "i271_short_prompt line_prompt terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["stdout"], PyValue::from("ok"));
    assert_eq!(result["partial"], PyValue::Bool(false));

    let broad_profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", r"(?m)[>#]\s*$");
    for (candidate_tail, expected_stdout) in [("# ", "abc# "), (" # ", "abc # ")] {
        let h = ActorRig::new(&broad_profile).ready();
        let tx_count = h.wal_tx_payloads().len();
        let command = "printf candidate";
        let id = h.submit_with(command, |request| request.timeout_s = 0.2);
        wait_tx(&h, b"printf candidate\n");
        h.inject_rx_processed(b"printf candidate\r\nabc");
        assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &id, &format!("i271_short_prompt broad running ({candidate_tail:?})"));
        // 設計 r2f2d4 §3.9 A 表（列 07、08）：符號 regex 的同行候選改為當筆完成、
        // 整個尾行保留在 stdout、partial=true；不再等到 PROMPT_TIMEOUT。
        h.inject_rx_processed(candidate_tail.as_bytes());
        let result = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            &h,
            &id,
            Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], false, true)),
            &[command, "abc", candidate_tail],
            &format!("i271_short_prompt broad terminal ({candidate_tail:?})"),
        );
        assert_eq!(
            result["status"],
            PyValue::from("done"),
            "{candidate_tail:?}: {result:?}"
        );
        assert_eq!(
            result["error_code"],
            PyValue::Null,
            "{candidate_tail:?}: {result:?}"
        );
        assert_eq!(
            result["partial"],
            PyValue::Bool(true),
            "{candidate_tail:?}: {result:?}"
        );
        assert_eq!(
            result["recovery_action"],
            PyValue::Null,
            "{candidate_tail:?}: {result:?}"
        );
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf candidate\n",
            "候選身分不明不得送救援 TX：{candidate_tail:?}"
        );
        assert_eq!(
            result["stdout"],
            PyValue::from(expected_stdout),
            "{candidate_tail:?}: {result:?}"
        );
        assert_eq!(h.get_state()["state"], PyValue::from("READY"), "{candidate_tail:?}");
    }

    let h = ActorRig::new(&broad_profile).ready();
    let id = h.submit_ok("printf path");
    wait_tx(&h, b"printf path\n");
    h.inject_rx_processed(b"printf path\r\n/ ");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "i271_short_prompt path running");
    h.inject_rx_processed(b"# ");
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::regex_tail(&["symbol_suffix"], true, false)),
        &["printf path", "/ # "],
        "i271_short_prompt path terminal",
    );
    assert_eq!(
        result["status"],
        PyValue::from("done"),
        "安全的 / # 候選仍須完成：{result:?}"
    );
    assert_eq!(result["stdout"], PyValue::from("/ "), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
}

#[test]
fn i271_complete_echo_prefix_updates_changed_prompt_evidence() {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
    );
    let h = ActorRig::new(&profile).ready();
    h.inject_rx_reader_processed(b"\r\n");
    let cd = h.submit_ok("cd /new");
    wait_tx(&h, b"cd /new\n");
    h.inject_rx_processed(b"root@new:/# cd /new\r\nroot@new:/# ");
    let cd_result = h.wait_done(&cd);
    assert_eq!(cd_result["status"], PyValue::from("done"));
    assert_eq!(cd_result["stdout"], PyValue::from(""));
    assert_eq!(cd_result["partial"], PyValue::Bool(false));

    let inline = h.submit_ok("printf abc");
    wait_tx(&h, b"printf abc\n");
    h.inject_rx_processed(b"printf abc\r\nabcroot@new:/# ");
    let result = h.wait_done(&inline);
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["stdout"], PyValue::from("abc"));
    assert_eq!(result["partial"], PyValue::Bool(false));
}

#[test]
fn i271_clear_invalidates_prompt_evidence_until_clean_echo_prefix() {
    let profile = SHELL_PROFILE.replace(
        "(?m)^root@t:.*# ",
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
    );
    let h = ActorRig::new(&profile).ready();
    h.rx.clear();

    let uncertain = h.submit_with("printf before", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf before\n");
    // 完成由 RX 觸發，不需要推進 FakeClock；在提交前把期限推過反而會讓合法完成被 deadline 規則丟棄。
    h.inject_rx_processed(b"printf before\r\nbefore root@t:/# ");
    let result = h.wait_done(&uncertain);
    bc22_assert_cmd_decision_meta(
        &h,
        &uncertain,
        Some(Bc22ExpectedMeta::regex_tail(
            &["regex_only", "tx_boundary_echo_assumed"],
            true,
            false,
        )),
        &["printf before", "before root@t:/# "],
        "i271_clear_invalidates before terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(""), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
    assert_eq!(
        h.rx.prompt_evidence_literal_for_test(),
        None,
        "clear 後失去行首來源的那一段不得學習 evidence（r2f2d7 §2.3）"
    );

    h.inject_rx_reader_processed(b"\r\n");
    let relearn = h.submit_ok("printf after");
    wait_tx(&h, b"printf after\n");
    h.inject_rx_processed(
        b"root@t:/# printf after\r\nafter\r\nroot@t:/# ",
    );
    let result = h.wait_done(&relearn);
    bc22_assert_cmd_decision_meta(
        &h,
        &relearn,
        Some(Bc22ExpectedMeta::mutual_echo_proven()),
        &["root@t:/# ", "printf after"],
        "i271_clear_invalidates relearn terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["stdout"], PyValue::from("after"));
    assert_eq!(result["partial"], PyValue::Bool(false));
}

#[test]
fn i294_human_prompt_before_agent_echo_does_not_complete() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-human");
    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");

    let id = h.submit_ok("echo AGENT");
    wait_tx(&h, b"echo AGENT\n");
    h.inject_rx_processed(b"root@t:/# ");
    let before_agent_echo = h.command_get(&id);
    assert_eq!(
        before_agent_echo["status"],
        PyValue::from("running"),
        "human 的舊 prompt 不得完成 agent 命令：{before_agent_echo:?}"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i294_human_prompt_before_agent_echo running");

    h.inject_rx_processed(b"echo AGENT\r\nAGENT\r\nroot@t:/# ");
    let rec = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["root@t:/# ", "echo AGENT", "AGENT"],
        "i294_human_prompt_before_agent_echo terminal",
    );
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["stdout"], PyValue::from("AGENT"));
    assert_eq!(rec["partial"], PyValue::Bool(false));
    assert!(
        !h.wal_tx_payloads().iter().any(|payload| payload == b"\x03" || payload == b"\x04"),
        "完成判定不得送救援鍵"
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo HUMAN\necho AGENT\n".to_vec(),
        "只送原本的人類行與 agent 命令"
    );
}

#[test]
fn i294_unrelated_busybox_wrap_marker_does_not_join_plain_crlf_echo() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-unrelated-busybox-wrap");
    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");
    h.inject_rx_reader_processed(b"echo HUMAN\r\nHUMAN\r\n");

    let command = format!("/tmp/{}", "x".repeat(60));
    let id = h.submit_ok(&command);
    let tx = format!("{command}\n");
    wait_tx(&h, tx.as_bytes());

    // BusyBox 折行標記屬於前面的雜訊行；ANSI 與 backspace 清理後仍不得把證據移到候選 echo。
    let unrelated = format!(
        "root@t:/# \r\nnoiseX\x08\x1b[31m\r\r\n\x1b[0m{}\r\n{}\r\nroot@t:/# ",
        &command[..40],
        &command[40..]
    );
    let checks = h.rx.snapshot_wait_progress_for_test().0;
    let expected_end = h
        .rx
        .snapshot_len()
        .saturating_add(unrelated.chars().count() as u64);
    h.inject_rx_reader_processed(unrelated.as_bytes());
    h.wait_for("BusyBox 無關標記的 evaluator 判定", |rig| {
        let status = rig.command_get(&id)["status"].clone();
        let (_, checked_end) = rig.rx.snapshot_wait_progress_for_test();
        status != "running"
            || (rig.rx.snapshot_wait_progress_for_test().0 > checks && checked_end >= expected_end)
    });
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "無關的 BusyBox 標記不得拼接普通 CRLF；未完成 human TX 後的舊 prompt 也不能完成命令"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i294_unrelated_busybox_wrap running");

    h.inject_rx_processed(format!("{command}\r\nOK\r\nroot@t:/# ").as_bytes());
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &[command.as_str(), "OK", "root@t:/# "],
        "i294_unrelated_busybox_wrap terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["stdout"], PyValue::from("OK"));
    assert_eq!(result["partial"], PyValue::Bool(false));
    assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("echo HUMAN\n{tx}").as_bytes());
}

#[test]
fn i294_unrelated_readline_wrap_marker_does_not_join_plain_space_echo() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-unrelated-readline-wrap");
    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");
    h.inject_rx_reader_processed(b"echo HUMAN\r\nHUMAN\r\n");

    let command = format!("/tmp/{}", "x".repeat(60));
    let id = h.submit_ok(&command);
    let tx = format!("{command}\n");
    wait_tx(&h, tx.as_bytes());

    // readline 標記只在前面的雜訊行；候選 echo 中的普通空白不是折行插入點。
    let unrelated = format!(
        "root@t:/# \r\nnoise \r\n{} {}\r\nroot@t:/# ",
        &command[..40],
        &command[40..]
    );
    let checks = h.rx.snapshot_wait_progress_for_test().0;
    let expected_end = h
        .rx
        .snapshot_len()
        .saturating_add(unrelated.chars().count() as u64);
    h.inject_rx_reader_processed(unrelated.as_bytes());
    h.wait_for("readline 無關標記的 evaluator 判定", |rig| {
        let status = rig.command_get(&id)["status"].clone();
        let (_, checked_end) = rig.rx.snapshot_wait_progress_for_test();
        status != "running"
            || (rig.rx.snapshot_wait_progress_for_test().0 > checks && checked_end >= expected_end)
    });
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "無關的 readline 標記不得授權候選 echo 的普通空白；human 舊 prompt 也不能完成命令"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i294_unrelated_readline_wrap running");

    h.inject_rx_processed(format!("{command}\r\nOK\r\nroot@t:/# ").as_bytes());
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &[command.as_str(), "OK", "root@t:/# "],
        "i294_unrelated_readline_wrap terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["stdout"], PyValue::from("OK"));
    assert_eq!(result["partial"], PyValue::Bool(false));
    assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("echo HUMAN\n{tx}").as_bytes());
}

#[test]
fn i294_human_reply_arriving_inside_submit_does_not_poison_next_no_echo_command() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-human-submit-race");
    let before_generation = h.rx.human_tx_state().generation;
    let reply = b"echo HUMAN\r\nHUMAN\r\nroot@t:/# ".to_vec();
    let rx = Arc::clone(&h.rx);
    let dev = h.dev.clone();
    let called = Arc::new(AtomicBool::new(false));
    let called_hook = Arc::clone(&called);
    let (arrived_tx, arrived_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    h.dev.on_os_submit_after_write(Box::new(move || {
        if called_hook.swap(true, Ordering::SeqCst) {
            return;
        }
        let expected = rx.total_bytes().saturating_add(reply.len() as u64);
        let expected_end = rx
            .snapshot_len()
            .saturating_add(String::from_utf8_lossy(&reply).chars().count() as u64);
        dev.push_rx(&reply);
        assert!(rx.wait_for_reader_snapshot_for_test(
            expected,
            expected_end,
            Duration::from_secs(5)
        ));
        arrived_tx.send(()).expect("測試仍等待 submit 交錯點");
        resume_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("測試應釋放仍在 OS submit 閉包內的 writer");
    }));

    console.push_input(b"echo HUMAN\n");
    arrived_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("human TX 已寫入，但 submit 尚未回傳");
    assert!(
        h.rx.text_from(0).ends_with("echo HUMAN\r\nHUMAN\r\nroot@t:/# "),
        "完整 human echo、輸出與 prompt 已由 reader 收到"
    );
    assert_eq!(
        h.rx.human_tx_state().generation,
        before_generation,
        "TX observation 尚未提交，writer 仍停在 submit 閉包內"
    );
    resume_tx.send(()).expect("writer hook 尚在等待釋放");
    wait_tx(&h, b"echo HUMAN\n");
    h.wait_for("human TX observation 已提交", |rig| {
        rig.rx.human_tx_state().generation > before_generation
    });
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    h.wait_for("write 後的新 prompt 結清 human pending", |rig| {
        !rig.rx.human_tx_state().pending_human
    });

    let tx_count = h.wal_tx_payloads().len();
    let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            deadline_started_tx
                .send(())
                .expect("completion waiter 已建立 operation deadline");
        })));
    let id = h.submit_with("printf NO_ECHO", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf NO_ECHO\n");
    deadline_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("推進假時鐘前 operation deadline 已建立");
    h.inject_rx_processed(b"NO_ECHO\r\nroot@t:/# ");
    h.wait_for("無 echo prompt 完成線性化", |rig| {
        rig.command_get(&id).get("status") != Some(&PyValue::from("running"))
    });
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["NO_ECHO", "root@t:/# "],
        "i294_human_reply_arriving_inside_submit terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["stdout"], PyValue::from("NO_ECHO"));
    assert_eq!(result["partial"], PyValue::Bool(false));
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf NO_ECHO\n");
}

#[test]
fn i294_incomplete_human_reply_still_makes_no_echo_command_partial() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-human-incomplete-reply");
    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");
    h.inject_rx_reader_processed(b"echo HUMAN\r\nHUMAN\r\n");

    let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            deadline_started_tx
                .send(())
                .expect("completion waiter 已建立 operation deadline");
        })));
    let id = h.submit_with("printf AGENT", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf AGENT\n");
    deadline_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("推進假時鐘前 operation deadline 已建立");
    h.inject_rx_processed(b"AGENT\r\nroot@t:/# ");
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "human 回應尚無 prompt 時，不可由無 echo agent prompt 降階完成"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i294_incomplete_human_reply running");
    let (evaluated_rx, resume_evaluation_tx) = pause_on_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.contains("AGENT") && snapshot.text.ends_with("root@t:/# ")
    });
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("AGENT partial snapshot 已通過一致性檢查");
    assert!(evaluated.contains("AGENT") && evaluated.ends_with("root@t:/# "), "{evaluated:?}");

    h.advance(Duration::from_millis(201));
    resume_evaluation_tx
        .send(())
        .expect("釋放已接受的 AGENT partial snapshot");
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_incomplete_human_reply terminal");
    assert_eq!(result["status"], PyValue::from("error"));
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"));
    assert_eq!(result["stdout"], PyValue::from("AGENT"));
    assert_eq!(result["partial"], PyValue::Bool(true));
    assert_eq!(result["recovery_action"], PyValue::from("NONE"));
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo HUMAN\nprintf AGENT\n");
}

#[test]
fn i294_shipped_prefix_prompts_handle_split_and_co_packed_rx() {
    run_i294_shipped_prefix_case(r"(?m)^root@prplOS:.*# ", "root@prplOS:~# ", false);
    run_i294_shipped_prefix_case(r"(?m)^root@prplOS:.*# ", "root@prplOS:~# ", true);
    run_i294_shipped_prefix_case(
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
        "root@Speedport Smart 4 Typ A:~# ",
        false,
    );
    run_i294_shipped_prefix_case(
        r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
        "root@Speedport Smart 4 Typ A:~# ",
        true,
    );
}

fn bc22_daily_row_054_exact_outcomes() {
    let cases = [
        (r"(?m)^root@prplOS:.*# ", "root@prplOS:~# ", false),
        (r"(?m)^root@prplOS:.*# ", "root@prplOS:~# ", true),
        (
            r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
            "root@Speedport Smart 4 Typ A:~# ",
            false,
        ),
        (
            r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
            "root@Speedport Smart 4 Typ A:~# ",
            true,
        ),
    ];
    for (regex, prompt, co_packed) in cases {
        let (result, evidence_before, evidence_after, state) =
            run_i294_shipped_prefix_case(regex, prompt, co_packed);
        let stdout = if co_packed {
            "PREFIX".to_string()
        } else {
            format!("PREFIX\n{prompt} extra\nmore")
        };
        assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
        assert_eq!(result["stdout"], PyValue::from(stdout), "{result:?}");
        assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
        assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
        assert_eq!(result["recovery_action"], PyValue::Null, "{result:?}");
        assert_eq!(
            evidence_before.as_deref(),
            Some(prompt),
            "READY 前的完整 profile prompt 是既有可信 evidence"
        );
        assert_eq!(evidence_after.as_deref(), Some(prompt));
        assert_eq!(state, "READY");
    }
}

#[test]
fn i294_completion_snapshot_ignores_later_rx() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let tx_count = h.wal_tx_payloads().len();
    let (matched_tx, matched_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    h.rx.set_snapshot_wait_match_hook_for_test(Some(Arc::new(move |snapshot| {
        matched_tx
            .send(snapshot.clone())
            .expect("測試仍等待 completion snapshot");
        resume_rx
            .recv()
            .expect("測試釋放 completion snapshot waiter");
    })));

    let id = h.submit_ok("echo SNAPSHOT");
    wait_tx(&h, b"echo SNAPSHOT\n");
    h.dev
        .push_rx(b"echo SNAPSHOT\r\nSNAPSHOT\r\nroot@t:/# ");
    let accepted = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 應接受原始 completion snapshot");
    assert!(accepted.text.ends_with("SNAPSHOT\r\nroot@t:/# "));
    bc22_assert_zero_decision_meta(&h, &id, "i294_completion_snapshot_ignores_later_rx pre-commit");

    h.inject_rx_reader_processed(b"\r\nLATE_RX");
    resume_tx
        .send(())
        .expect("completion snapshot waiter 應仍在暫停");

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["echo SNAPSHOT", "SNAPSHOT", "root@t:/# "],
        "i294_completion_snapshot_ignores_later_rx terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["stdout"], PyValue::from("SNAPSHOT"));
    assert_eq!(result["partial"], PyValue::Bool(false));
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo SNAPSHOT\n".to_vec(),
        "接受 snapshot 後抵達的 RX 不得改變 stdout 或增加 TX"
    );
}

#[test]
fn i294_r8_completion_decided_before_deadline_remains_done() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let (matched_tx, matched_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    h.rx.set_snapshot_wait_match_hook_for_test(Some(Arc::new(move |snapshot| {
        matched_tx
            .send(snapshot.clone())
            .expect("test waits for pre-deadline completion decision");
        resume_rx
            .recv()
            .expect("test releases pre-deadline completion decision");
    })));

    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("echo PRE_DEADLINE", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"echo PRE_DEADLINE\n");
    h.inject_rx_reader_processed(b"echo PRE_DEADLINE\r\nPRE_DEADLINE\r\nroot@t:/# ");
    let accepted = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已在 deadline 前判定完成");
    assert!(accepted.text.ends_with("PRE_DEADLINE\r\nroot@t:/# "));
    bc22_assert_zero_decision_meta(&h, &id, "i294_r8_completion_decided_before_deadline pre-commit");
    assert!(h.clock.mono_ns() < 200_000_000, "FakeClock 仍在 deadline 前");
    h.advance(Duration::from_millis(201));
    resume_tx.send(()).expect("釋放 pre-deadline completion barrier");

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["echo PRE_DEADLINE", "PRE_DEADLINE", "root@t:/# "],
        "i294_r8_completion_decided_before_deadline terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("PRE_DEADLINE"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo PRE_DEADLINE\n".to_vec());
}

#[test]
fn i294_late_echo_and_prompt_after_deadline_do_not_complete() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let tx_count = h.wal_tx_payloads().len();
    let (deadline_tx, deadline_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_deadline_hook_for_test(Some(Arc::new(move || {
            deadline_tx.send(()).expect("test waits for deadline barrier");
            resume_rx.recv().expect("test releases deadline barrier");
        })));

    let (checks, _) = h.rx.snapshot_wait_progress_for_test();
    let id = h.submit_with("echo LATE", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"echo LATE\n");
    assert!(h.rx.wait_for_snapshot_wait_progress_for_test(
        checks,
        h.rx.snapshot_len(),
        Duration::from_secs(5),
    ));

    h.advance(Duration::from_millis(201));
    deadline_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("waiter must reach the configured deadline before late RX");
    bc22_assert_zero_decision_meta(&h, &id, "i294_late_echo_and_prompt at deadline");
    h.inject_rx_reader_processed(b"echo LATE\r\nLATE\r\nroot@t:/# ");
    h.rx
        .record_human_tx_for_test(b"late human TX", &*h.clock);
    resume_tx.send(()).expect("deadline waiter remains paused");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_late_echo_and_prompt terminal");
    assert_eq!(result["status"], PyValue::from("error"), "截止後、timeout 決策前才開始的 human submit 保守走 human timeout：{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(""), "截止後 RX 不回填 partial snapshot：{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo LATE\n".to_vec());
    let recovered = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(recovered["ok"], PyValue::Bool(true), "{recovered:?}");
    assert_eq!(
        recovered["error_code"],
        PyValue::from("PROMPT_TIMEOUT"),
        "截止後、決策前開始的 submit 必須走 timeout partial：{recovered:?}"
    );
}

#[test]
fn i294_r7_absolute_deadline_is_not_restarted_before_snapshot_wait() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        entered_tx.send(()).expect("test waits for inner wait entry");
        resume_rx.recv().expect("test releases inner wait entry");
    })));
    // 救援鍵的 WAL 出現時，recovery prompt 等待的期限可能尚未起算；改等 waiter 進入事件後才推進
    // FakeClock，否則期限會在推進之後才起算而永不到期。
    let (recovery_wait_tx, recovery_wait_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_regex_wait_enter_hook_for_test(Some(Arc::new(move || {
            recovery_wait_tx
                .send(())
                .expect("recovery prompt waiter 已建立");
        })));

    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("echo OUTER_DEADLINE", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"echo OUTER_DEADLINE\n");
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("外層 deadline 已計算，等待器尚未起算");

    h.advance(Duration::from_millis(201));
    h.inject_rx_reader_processed(b"echo OUTER_DEADLINE\r\nOUTER_DEADLINE\r\nroot@t:/# ");
    resume_tx.send(()).expect("釋放等待器入口 barrier");

    // 以救援 TX 的 WAL 與 recovery waiter 進入事件作同步點，讓救援等待本身也透過 FakeClock 到期；
    // late prompt 不得被當成命令完成或救援回 prompt 的證據。
    for key in h.timeout_recovery_keys() {
        wait_tx(&h, key.payload());
        recovery_wait_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("救援鍵送出後 recovery prompt waiter 已進入等待");
        h.advance(Duration::from_secs(2));
    }
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r7_absolute_deadline terminal");
    assert_ne!(result["status"], PyValue::from("done"), "外層期限後的 echo 不得完成：{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        expected_timeout_tx(&h, b"echo OUTER_DEADLINE\n")
    );
}

#[test]
fn i294_r7_deadline_settlement_includes_pre_deadline_human_tx() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let (evaluated_tx, evaluated_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_evaluated_hook_for_test(Some(Arc::new(move |_| {
            evaluated_tx.send(()).expect("test waits for evaluator barrier");
            resume_rx.recv().expect("test releases evaluator barrier");
        })));

    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf NO_ECHO", |request| request.timeout_s = 1.0);
    wait_tx(&h, b"printf NO_ECHO\n");
    evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已釋鎖並檢查舊 snapshot");

    h.clock.advance(Duration::from_millis(500));
    h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock);
    h.clock.advance(Duration::from_millis(500));
    bc22_assert_zero_decision_meta(&h, &id, "i294_r7_deadline_settlement_human running");
    resume_tx.send(()).expect("釋放 evaluator barrier");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r7_deadline_settlement_human terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf NO_ECHO\n".to_vec());
}

#[test]
fn i294_r7_deadline_settlement_includes_pre_deadline_rx() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let (evaluated_tx, evaluated_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_evaluated_hook_for_test(Some(Arc::new(move |_| {
            evaluated_tx.send(()).expect("test waits for evaluator barrier");
            resume_rx.recv().expect("test releases evaluator barrier");
        })));

    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("echo DEADLINE_RX", |request| request.timeout_s = 1.0);
    wait_tx(&h, b"echo DEADLINE_RX\n");
    evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已釋鎖並檢查舊 snapshot");

    h.clock.advance(Duration::from_millis(500));
    h.inject_rx_reader_processed(b"echo DEADLINE_RX\r\nDEADLINE_RX\r\nroot@t:/# ");
    h.clock.advance(Duration::from_millis(501));
    h.inject_rx_reader_processed(&vec![b'z'; 140_000]);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r7_deadline_settlement_rx running");
    resume_tx.send(()).expect("釋放 evaluator barrier");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r7_deadline_settlement_rx terminal");
    assert_eq!(result["status"], PyValue::from("done"), "期限後不得事後採用 RX 完成判定；只有 Ctrl-C 找回 prompt 才回成功：{result:?}");
    let baseline_stdout = format!(
        "{}^C",
        "z".repeat(sw_core::resources::RX_WINDOW_MAX_CHARS - b"^C\r\nroot@t:/# ".len())
    );
    assert_eq!(
        result["stdout"],
        PyValue::from(baseline_stdout),
        "無 human TX 時 timeout stdout 必須採用完整 recovery 結果，與 9af187ca 基線相同：{result:?}"
    );
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "無 human TX 時保留基線救援：{result:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo DEADLINE_RX\n\x03".to_vec(),
        "期限內尚未判定完成且無 human TX 時維持基線 Ctrl-C 救援"
    );
    let recovered = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(recovered["ok"], PyValue::Bool(true), "{recovered:?}");
    assert_eq!(
        recovered["error_code"],
        PyValue::from("PROMPT_TIMEOUT_RECOVERED"),
        "期限前 RX 不得事後改判正常完成：{recovered:?}"
    );
}

#[test]
fn i294_r8_expired_before_first_wait_returns_timeout_partial() {
    for (human_state, echo_found) in [
        ("none", true),
        ("none", false),
        ("registered", true),
        ("registered", false),
        ("pending", true),
        ("pending", false),
    ] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
        let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
        let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
        h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            entered_tx.send(()).expect("test waits before first snapshot wait");
            resume_rx.recv().expect("test releases first snapshot wait");
        })));

        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with("echo FIRST_WAIT", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"echo FIRST_WAIT\n");
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("已進入首次 snapshot wait 前的 barrier");
        match human_state {
            "registered" => h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock),
            "pending" => h.rx.set_tx_submit_pending_for_test(true),
            "none" => {}
            _ => unreachable!("unknown human state"),
        }
        let raw = if echo_found {
            b"echo FIRST_WAIT\r\nFIRST_WAIT\r\nroot@t:/# ".as_slice()
        } else {
            b"partial output\r\nroot@t:/# ".as_slice()
        };
        h.inject_rx_reader_processed(raw);
        h.advance(Duration::from_millis(201));
        resume_tx.send(()).expect("釋放首次 snapshot wait");

        let result = h.wait_done(&id);
        bc22_assert_zero_decision_meta(
            &h,
            &id,
            &format!("i294_r8_expired_before_first_wait terminal (state={human_state}, echo={echo_found})"),
        );
        if human_state == "pending" {
            h.rx.set_tx_submit_pending_for_test(false);
        }
        assert_eq!(result["partial"], PyValue::Bool(true), "state={human_state}, echo={echo_found}: {result:?}");
        if human_state == "none" {
            assert_eq!(result["status"], PyValue::from("done"), "期限後只可由 recovery 找回 prompt：{result:?}");
            assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
            assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
            assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo FIRST_WAIT\n\x03".to_vec());
            let recovered = h.request(SessionRequest::ResultTail {
                cmd_id: id,
                from_chunk: 0,
                limit: 10,
            });
            assert_eq!(recovered["ok"], PyValue::Bool(true), "{recovered:?}");
            assert_eq!(recovered["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"), "{recovered:?}");
        } else {
            assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
            assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
            assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
            assert_eq!(result["stdout"], PyValue::from(if echo_found { "FIRST_WAIT" } else { "partial output" }), "{result:?}");
            assert_eq!(h.get_state()["state"], PyValue::from("READY"));
            assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo FIRST_WAIT\n".to_vec());
        }
    }
}

#[test]
fn i294_r8_timeout_after_deadline_snapshot_keeps_partial_and_baseline_recovery() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let (deadline_tx, deadline_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_deadline_hook_for_test(Some(Arc::new(move || {
            deadline_tx.send(()).expect("test waits for operation deadline snapshot");
            resume_rx.recv().expect("test releases deadline settlement");
        })));

    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf NO_OUTPUT", |request| request.timeout_s = 0.2);
    let (checks, _) = h.rx.snapshot_wait_progress_for_test();
    wait_tx(&h, b"printf NO_OUTPUT\n");
    assert!(h.rx.wait_for_snapshot_wait_progress_for_test(
        checks,
        h.rx.snapshot_len(),
        Duration::from_secs(5),
    ));
    let (evaluated_rx, resume_evaluation_tx) =
        pause_on_snapshot_accepted(&h.rx, |snapshot| snapshot.text.is_empty());
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("NO_OUTPUT 空 snapshot 已通過一致性檢查");
    assert!(evaluated.is_empty(), "NO_OUTPUT command 的空 snapshot: {evaluated:?}");
    h.advance(Duration::from_millis(201));
    resume_evaluation_tx
        .send(())
        .expect("釋放已接受的 NO_OUTPUT snapshot");
    deadline_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("等待器已取得逾時 snapshot");
    bc22_assert_zero_decision_meta(&h, &id, "i294_r8_timeout_after_deadline at deadline");
    resume_tx.send(()).expect("釋放逾時結算");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r8_timeout_after_deadline terminal");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf NO_OUTPUT\n\x03".to_vec());
    let recovered = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(recovered["ok"], PyValue::Bool(true), "{recovered:?}");
    assert_eq!(
        recovered["error_code"],
        PyValue::from("PROMPT_TIMEOUT_RECOVERED"),
        "只有救援鍵找回 prompt 才回報基線 recovery code：{recovered:?}"
    );
}

#[test]
fn i294_r8_tx_submit_pending_at_settlement_suppresses_recovery() {
    for pending_before_deadline in [true, false] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
        let (deadline_tx, deadline_rx) = crossbeam_channel::bounded(1);
        let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
        h.rx
            .set_snapshot_wait_deadline_hook_for_test(Some(Arc::new(move || {
                deadline_tx.send(()).expect("operation deadline settlement reached");
                resume_rx.recv().expect("test releases deadline settlement");
            })));

        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_with("printf HUMAN_PENDING", |request| request.timeout_s = 0.2);
        let (checks, _) = h.rx.snapshot_wait_progress_for_test();
        wait_tx(&h, b"printf HUMAN_PENDING\n");
        assert!(h.rx.wait_for_snapshot_wait_progress_for_test(
            checks,
            h.rx.snapshot_len(),
            Duration::from_secs(5),
        ));
        let (evaluated_rx, resume_evaluation_tx) =
            pause_on_snapshot_accepted(&h.rx, |snapshot| snapshot.text.is_empty());
        let evaluated = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("HUMAN_PENDING 空 snapshot 已通過一致性檢查");
        assert!(evaluated.is_empty(), "HUMAN_PENDING command 的空 snapshot: {evaluated:?}");
        if pending_before_deadline {
            h.rx.set_tx_submit_pending_for_test(true);
        }
        h.advance(Duration::from_millis(201));
        resume_evaluation_tx
            .send(())
            .expect("釋放已接受的 HUMAN_PENDING snapshot");
        deadline_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("deadline snapshot 已建立；第一輪在途、第二輪在截止後啟動");
        bc22_assert_zero_decision_meta(
            &h,
            &id,
            &format!("i294_r8_tx_submit_pending at deadline ({pending_before_deadline})"),
        );
        if !pending_before_deadline {
            h.rx.set_tx_submit_pending_for_test(true);
        }
        resume_tx.send(()).expect("釋放 deadline settlement");

        let result = h.wait_done(&id);
        bc22_assert_zero_decision_meta(
            &h,
            &id,
            &format!("i294_r8_tx_submit_pending terminal ({pending_before_deadline})"),
        );
        h.rx.set_tx_submit_pending_for_test(false);
        assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
        assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
        assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
        assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
        assert_eq!(h.get_state()["state"], PyValue::from("READY"));
        assert_eq!(
            wal_tx_bytes_since(&h, tx_count),
            b"printf HUMAN_PENDING\n".to_vec(),
            "結算時有在途 human submit 必須抑制所有救援 TX；pending_before_deadline={pending_before_deadline}"
        );
    }
}

fn i294_r9_run_silence_timeout_with_human(pending_submit: bool, echo_found: bool) {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");

    let (first_wait_tx, first_wait_rx) = crossbeam_channel::bounded(1);
    let (release_first_wait_tx, release_first_wait_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            first_wait_tx.send(()).expect("等待第一個靜默 chunk");
            release_first_wait_rx.recv().expect("釋放第一個靜默 chunk");
        })));
    let (first_timeout_tx, first_timeout_rx) = crossbeam_channel::bounded(1);
    let (release_first_timeout_tx, release_first_timeout_rx) = crossbeam_channel::bounded(1);
    let (second_timeout_tx, second_timeout_rx) = crossbeam_channel::bounded(1);
    let (release_second_timeout_tx, release_second_timeout_rx) = crossbeam_channel::bounded(1);
    let timeout_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let timeout_count_hook = Arc::clone(&timeout_count);
    h.rx
        .set_snapshot_wait_deadline_hook_for_test(Some(Arc::new(move || {
            match timeout_count_hook.fetch_add(1, std::sync::atomic::Ordering::AcqRel) {
                0 => {
                    first_timeout_tx.send(()).expect("等待第一個靜默 chunk 到期");
                    release_first_timeout_rx
                        .recv()
                        .expect("釋放第一個靜默 chunk 到期點");
                }
                1 => {
                    second_timeout_tx.send(()).expect("等待第二個靜默 chunk 到期");
                    release_second_timeout_rx
                        .recv()
                        .expect("釋放第二個靜默 chunk 到期點");
                }
                _ => {}
            }
        })));

    let command = "printf R9_SILENCE";
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| {
        request.timeout_s = 30.0;
        request.expected_duration_s = Some(120.0);
    });
    first_wait_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("命令已到第一個 snapshot wait barrier");
    wait_tx(&h, b"printf R9_SILENCE\n");

    if !pending_submit {
        h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock);
        assert!(h.rx.human_tx_state().generation > 0);
    }

    let rx_before = h.rx.total_bytes();
    let partial = if echo_found {
        b"printf R9_SILENCE\r\npartial output\r\n".as_slice()
    } else {
        b"partial output\r\n".as_slice()
    };
    h.dev.push_rx(partial);
    assert!(h.rx.wait_for_reader_bytes_for_test(
        rx_before + partial.len() as u64,
        Duration::from_secs(5),
    ));
    let matched_command = command.to_string();
    let (evaluated_rx, resume_evaluation_tx) =
        pause_on_snapshot_accepted(&h.rx, move |snapshot| {
            snapshot.text.contains("partial output")
                && (!echo_found || snapshot.text.contains(&matched_command))
        });
    release_first_wait_tx
        .send(())
        .expect("釋放第一個 snapshot wait");
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已判定本次 R9 partial snapshot");
    assert!(evaluated.contains("partial output"), "{evaluated:?}");
    if pending_submit {
        h.rx.set_tx_submit_pending_for_test(true);
    }

    h.clock.advance(Duration::from_secs(30));
    resume_evaluation_tx
        .send(())
        .expect("釋放已判定的第一個 R9 partial snapshot");
    h.send_control(ControlEvent::Tick);
    let _ = h.get_state();
    first_timeout_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第一個靜默 chunk 已到期；operation deadline 仍在 90 秒後");
    bc22_assert_zero_decision_meta(&h, &id, "i294_r9_run_silence_timeout chunk1");
    assert!(h.clock.mono_ns() < 120_000_000_000);

    let (second_wait_tx, second_wait_rx) = crossbeam_channel::bounded(1);
    let (release_second_wait_tx, release_second_wait_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            second_wait_tx.send(()).expect("等待第二個靜默 chunk");
            release_second_wait_rx.recv().expect("釋放第二個靜默 chunk");
        })));
    release_first_timeout_tx
        .send(())
        .expect("釋放第一個靜默 chunk 結算");
    second_wait_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("RX 改變後重新開始第二個靜默 chunk");
    if pending_submit {
        // pending submit 令 evaluator 依設計略過 snapshot；第一個已匹配 partial snapshot 仍是本命令的狀態屏障。
        assert!(evaluated.contains("partial output"));
        assert!(!echo_found || evaluated.contains(command));
        release_second_wait_tx
            .send(())
            .expect("釋放 pending submit 下的第二個靜默 chunk");
        h.clock.advance(Duration::from_secs(30));
    } else {
        let second_command = command.to_string();
        let (second_evaluated_rx, resume_second_evaluation_tx) =
            pause_on_snapshot_accepted(&h.rx, move |snapshot| {
                snapshot.text.contains("partial output")
                    && (!echo_found || snapshot.text.contains(&second_command))
            });
        release_second_wait_tx
            .send(())
            .expect("釋放第二個靜默 chunk");
        let second_evaluated = second_evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("evaluator 已判定本次 R9 第二個 partial snapshot");
        assert!(second_evaluated.contains("partial output"), "{second_evaluated:?}");
        h.clock.advance(Duration::from_secs(30));
        resume_second_evaluation_tx
            .send(())
            .expect("釋放已判定的第二個 R9 partial snapshot");
    }
    h.send_control(ControlEvent::Tick);
    let _ = h.get_state();
    second_timeout_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第二個靜默 chunk 已到期；operation deadline 尚未到期");
    release_second_timeout_tx
        .send(())
        .expect("釋放第二個靜默 chunk 結算");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r9_run_silence_timeout terminal");
    if pending_submit {
        h.rx.set_tx_submit_pending_for_test(false);
    }
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    let expected_stdout = if echo_found {
        "printf R9_SILENCE\npartial output"
    } else {
        "partial output\n"
    };
    assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{result:?}");
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));

    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf R9_SILENCE\n");
}

#[test]
fn i294_r9_silence_timeout_full_echo_with_human_tx_suppresses_recovery() {
    i294_r9_run_silence_timeout_with_human(false, true);
}

#[test]
fn i294_r9_silence_timeout_full_echo_with_pending_submit_suppresses_recovery() {
    i294_r9_run_silence_timeout_with_human(true, true);
}

#[test]
fn i294_r9_silence_timeout_without_echo_with_human_tx_suppresses_recovery() {
    i294_r9_run_silence_timeout_with_human(false, false);
}

#[test]
fn i294_r9_silence_timeout_without_echo_with_pending_submit_suppresses_recovery() {
    i294_r9_run_silence_timeout_with_human(true, false);
}

#[derive(Clone, Copy, Debug)]
enum I294R10SubmitRacePoint {
    BeforeCutoffObserverAfterCutoffBeforeSnapshot,
    SnapshotContainsPendingThenSubmitCompletes,
    SubmitStartsAfterCutoffBeforeSettlement,
}

fn i294_r10_advance_clock(h: &ActorRig, duration: Duration) {
    let mut left = duration;
    while left > Duration::ZERO {
        let step = left.min(Duration::from_secs(1));
        left -= step;
        h.clock.advance(step);
        h.send_control(ControlEvent::Tick);
    }
}

fn i294_r10_begin_human_submit_after_write(
    h: &ActorRig,
) -> (
    u64,
    crossbeam_channel::Receiver<sw_core::tx_writer::TxReport>,
    crossbeam_channel::Sender<()>,
    sw_core::uart_bridge::HumanInFlightGuard,
) {
    use std::sync::atomic::{AtomicBool, Ordering};

    let generation_before = h.rx.human_tx_state().generation;
    let (accepted_tx, accepted_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    let called = Arc::new(AtomicBool::new(false));
    let called_hook = Arc::clone(&called);
    h.dev.on_os_submit_after_write(Box::new(move || {
        if called_hook.swap(true, Ordering::SeqCst) {
            return;
        }
        accepted_tx.send(()).expect("等待 human OS submit barrier");
        release_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("測試釋放已由 fake OS 接受的 human submit");
    }));
    let tx = h.tx_handle();
    let permit = i294_r10_human_line_permit(h, 9_294_100);
    let (reply, report_rx) = crossbeam_channel::bounded(1);
    let job = sw_core::tx_writer::TxJob {
        permit,
        payload: b"echo HUMAN\n".to_vec(),
        reply,
        aggregate: None,
    };
    let (_, guard) = h
        .rx
        .submit_human_job_for_test(&tx, job)
        .expect("human job 已排入 TX writer");
    accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("human line 已由 fake OS 接受、observer 尚未登錄");
    assert_eq!(
        h.rx.human_tx_state().generation,
        generation_before,
        "OS accept barrier 尚未返回，human observer 尚未登錄"
    );
    assert!(h.rx.snapshot_from(0).tx_submit_pending);
    (generation_before, report_rx, release_tx, guard)
}

fn i294_r10_human_line_permit(h: &ActorRig, op_id: u64) -> sw_core::tx_writer::TxPermit {
    let (epoch, owner_gen, fsm_gen) = h.fence.with(|state| {
        (
            state.active_epoch.expect("ActorRig bridge 已開啟"),
            state.owner_gen,
            state.fsm_gen,
        )
    });
    sw_core::tx_writer::TxPermit {
        op_id: OpId(op_id),
        epoch,
        owner_gen,
        fsm_gen,
        class: sw_core::tx_writer::TxClass::HumanLine,
        source: "human:r10-test".into(),
        cmd_id: None,
        log: true,
        secret_tx: None,
        input_epoch: None,
        replay_hold: None,
        probe_id: None,
    }
}

fn i294_r10_release_human_submit(
    h: &ActorRig,
    generation_before: u64,
    report_rx: crossbeam_channel::Receiver<sw_core::tx_writer::TxReport>,
    release: crossbeam_channel::Sender<()>,
    guard: sw_core::uart_bridge::HumanInFlightGuard,
) {
    release.send(()).expect("human OS submit barrier 尚在等待");
    h.wait_for("human observer 登錄並清除 submit pending", |rig| {
        rig.rx.human_tx_state().generation > generation_before
            && !rig.rx.snapshot_from(0).tx_submit_pending
    });
    report_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("HumanLine TxWriter report 已完成");
    drop(guard);
    wait_tx(h, b"echo HUMAN\n");
}

fn i294_r10_run_silence_submit_race(
    point: I294R10SubmitRacePoint,
    echo_found: bool,
) {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let command = "printf R10_RACE";
    let response = if echo_found {
        format!("{command}\r\npartial output\r\n").into_bytes()
    } else {
        b"partial output\r\n".to_vec()
    };
    let rx = Arc::clone(&h.rx);
    let dev = h.dev.clone();
    h.dev.on_os_submit_after_write(Box::new(move || {
        let expected = rx.total_bytes().saturating_add(response.len() as u64);
        let expected_end = rx
            .snapshot_len()
            .saturating_add(String::from_utf8_lossy(&response).chars().count() as u64);
        dev.push_rx(&response);
        // 回應必須在 TX 回報之前就進到視窗：OpRunner 在 TX 回報之後才取 silence chunk 的基準，
        // 回應的文字若在基準之後才追加，靜默逾時會重新起算，本測試只推進一個 chunk 的時間。
        wait_reader_published(&rx, expected, expected_end, "命令的回應應在 TX 回報前追加到視窗");
    }));

    let (timeout_tx, timeout_rx) = crossbeam_channel::bounded(1);
    let (release_timeout_tx, release_timeout_rx) = crossbeam_channel::bounded(1);
    let timeout_hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        timeout_tx.send(()).expect("等待 timeout snapshot barrier");
        release_timeout_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("測試釋放 timeout snapshot barrier");
    });
    match point {
        I294R10SubmitRacePoint::BeforeCutoffObserverAfterCutoffBeforeSnapshot => h
            .rx
            .set_snapshot_wait_before_deadline_snapshot_hook_for_test(Some(timeout_hook)),
        I294R10SubmitRacePoint::SnapshotContainsPendingThenSubmitCompletes
        | I294R10SubmitRacePoint::SubmitStartsAfterCutoffBeforeSettlement => h
            .rx
            .set_snapshot_wait_deadline_hook_for_test(Some(timeout_hook)),
    }

    let (wait_started_tx, wait_started_rx) = crossbeam_channel::bounded(1);
    h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        wait_started_tx
            .send(())
            .expect("completion wait deadline 已建立");
    })));
    let matched_command = command.to_string();
    let (accepted_rx, resume_accepted_tx) =
        pause_on_snapshot_accepted(&h.rx, move |snapshot| {
            snapshot.text.contains("partial output")
                && (!echo_found || snapshot.text.contains(&matched_command))
        });

    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| {
        request.timeout_s = 30.0;
        request.expected_duration_s = Some(120.0);
    });
    wait_tx(&h, b"printf R10_RACE\n");
    wait_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command 已建立 quiet cutoff 的 snapshot wait");
    let evaluated = accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已接受本次 R10 命令的 partial snapshot");
    assert!(evaluated.contains("partial output"), "{evaluated:?}");
    resume_accepted_tx
        .send(())
        .expect("釋放已接受的 R10 partial snapshot");
    let command_started_at = h.clock.mono_ns();

    match point {
        I294R10SubmitRacePoint::BeforeCutoffObserverAfterCutoffBeforeSnapshot => {
            let (before, _accepted_rx, release, guard) =
                i294_r10_begin_human_submit_after_write(&h);
            i294_r10_advance_clock(&h, Duration::from_secs(29));
            assert!(
                h.clock.mono_ns() < command_started_at + 30_000_000_000,
                "submit 開始仍早於 30 秒靜默 cutoff"
            );
            i294_r10_advance_clock(&h, Duration::from_secs(2));
            timeout_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("quiet cutoff 已到，snapshot 建立前暫停");
            assert!(h.clock.mono_ns() < command_started_at + 120_000_000_000);
            i294_r10_release_human_submit(&h, before, _accepted_rx, release, guard);
        }
        I294R10SubmitRacePoint::SnapshotContainsPendingThenSubmitCompletes => {
            let (before, _accepted_rx, release, guard) =
                i294_r10_begin_human_submit_after_write(&h);
            i294_r10_advance_clock(&h, Duration::from_secs(31));
            timeout_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("timeout snapshot 已在 submit pending 時建立");
            assert!(h.clock.mono_ns() < command_started_at + 120_000_000_000);
            i294_r10_release_human_submit(&h, before, _accepted_rx, release, guard);
        }
        I294R10SubmitRacePoint::SubmitStartsAfterCutoffBeforeSettlement => {
            i294_r10_advance_clock(&h, Duration::from_secs(31));
            timeout_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("無 human 的 timeout snapshot 已建立，settlement 暫停");
            assert!(h.clock.mono_ns() < command_started_at + 120_000_000_000);
            let (before, _accepted_rx, release, guard) =
                i294_r10_begin_human_submit_after_write(&h);
            i294_r10_release_human_submit(&h, before, _accepted_rx, release, guard);
        }
    }

    release_timeout_tx
        .send(())
        .expect("timeout snapshot barrier 尚在等待");
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(
        &h,
        &id,
        &format!("i294_r10_run_silence_submit_race terminal ({point:?}, echo={echo_found})"),
    );
    let expected_stdout = if echo_found {
        "printf R10_RACE\npartial output"
    } else {
        "partial output\n"
    };
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{result:?}");
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));
    let mut expected_tx = format!("{command}\n").into_bytes();
    expected_tx.extend_from_slice(b"echo HUMAN\n");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        expected_tx,
        "human 交錯 timeout 必須是零救援 TX；point={point:?}, echo_found={echo_found}"
    );
}

#[test]
fn i294_r10_submit_before_cutoff_observed_after_cutoff_before_snapshot_with_echo() {
    i294_r10_run_silence_submit_race(
        I294R10SubmitRacePoint::BeforeCutoffObserverAfterCutoffBeforeSnapshot,
        true,
    );
}

#[test]
fn i294_r10_submit_before_cutoff_observed_after_cutoff_before_snapshot_without_echo() {
    i294_r10_run_silence_submit_race(
        I294R10SubmitRacePoint::BeforeCutoffObserverAfterCutoffBeforeSnapshot,
        false,
    );
}

#[test]
fn i294_r10_snapshot_pending_then_submit_completes_before_settlement_with_echo() {
    i294_r10_run_silence_submit_race(
        I294R10SubmitRacePoint::SnapshotContainsPendingThenSubmitCompletes,
        true,
    );
}

#[test]
fn i294_r10_snapshot_pending_then_submit_completes_before_settlement_without_echo() {
    i294_r10_run_silence_submit_race(
        I294R10SubmitRacePoint::SnapshotContainsPendingThenSubmitCompletes,
        false,
    );
}

#[test]
fn i294_r10_submit_starts_after_cutoff_before_decision_with_echo() {
    i294_r10_run_silence_submit_race(
        I294R10SubmitRacePoint::SubmitStartsAfterCutoffBeforeSettlement,
        true,
    );
}

#[test]
fn i294_r10_submit_starts_after_cutoff_before_decision_without_echo() {
    i294_r10_run_silence_submit_race(
        I294R10SubmitRacePoint::SubmitStartsAfterCutoffBeforeSettlement,
        false,
    );
}

#[test]
fn i294_r10_no_human_decision_serializes_first_rescue_key_before_new_submit() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let command = "printf R10_RESCUE_ORDER";
    let response = format!("{command}\r\npartial output\r\n").into_bytes();
    let rx = Arc::clone(&h.rx);
    let dev = h.dev.clone();
    h.dev.on_os_submit_after_write(Box::new(move || {
        let expected = rx.total_bytes().saturating_add(response.len() as u64);
        let expected_end = rx
            .snapshot_len()
            .saturating_add(String::from_utf8_lossy(&response).chars().count() as u64);
        dev.push_rx(&response);
        // 回應必須在 TX 回報之前就進到視窗：OpRunner 在 TX 回報之後才取 silence chunk 的基準，
        // 回應的文字若在基準之後才追加，靜默逾時會重新起算，本測試只推進一個 chunk 的時間。
        wait_reader_published(&rx, expected, expected_end, "命令的回應應在 TX 回報前追加到視窗");
    }));
    let (wait_started_tx, wait_started_rx) = crossbeam_channel::bounded(1);
    h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        wait_started_tx.send(()).expect("completion wait 已開始");
    })));
    let matched_command = command.to_string();
    let (accepted_rx, resume_accepted_tx) =
        pause_on_snapshot_accepted(&h.rx, move |snapshot| {
            snapshot.text.contains(&matched_command)
                && snapshot.text.contains("partial output")
        });
    let (decision_tx, decision_rx) = crossbeam_channel::bounded(1);
    let (release_decision_tx, release_decision_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_timeout_rescue_decision_hook_for_test(Some(Arc::new(move || {
            decision_tx.send(()).expect("timeout 已判定無 human");
            release_decision_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("釋放 timeout rescue decision barrier");
        })));

    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| {
        request.timeout_s = 30.0;
        request.expected_duration_s = Some(120.0);
    });
    wait_tx(&h, format!("{command}\n").as_bytes());
    wait_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command quiet deadline 已建立");
    let evaluated = accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已接受本次 R10 rescue-order partial snapshot");
    assert!(evaluated.contains(command) && evaluated.contains("partial output"), "{evaluated:?}");
    resume_accepted_tx
        .send(())
        .expect("釋放已接受的 R10 rescue-order snapshot");
    let (enqueue_order_tx, enqueue_order_rx) = crossbeam_channel::unbounded();
    h.tx_handle().set_enqueue_hook_for_test(Some(Arc::new(move |class, op_id| {
        enqueue_order_tx
            .send((class, op_id))
            .expect("記錄 writer enqueue 次序");
    })));
    i294_r10_advance_clock(&h, Duration::from_secs(31));
    decision_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("無 human timeout 已完成救援決策，第一鍵尚未送出");
    bc22_assert_zero_decision_meta(&h, &id, "i294_r10_no_human_decision at decision");

    let gate_available_at_decision = h.rx.timeout_rescue_gate_available_for_test();
    let submit_count_before = h.rx.human_submit_start_count_for_test();
    let tx_start = h.dev.tx_len();
    let (human_accepted_tx, human_accepted_rx) = crossbeam_channel::bounded(1);
    let (release_human_tx, release_human_rx) = crossbeam_channel::bounded(1);
    let human_hook_dev = h.dev.clone();
    h.dev.on_os_submit_after_write(Box::new(move || {
        if human_hook_dev.tx_since(tx_start).ends_with(b"echo HUMAN\n") {
            human_accepted_tx
                .send(())
                .expect("等待 human OS submit barrier");
            release_human_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("釋放 human OS submit barrier");
        }
    }));

    let tx = h.tx_handle();
    let permit = i294_r10_human_line_permit(&h, 9_294_101);
    let submit_rx = Arc::clone(&h.rx);
    let (enqueued_tx, enqueued_rx) = crossbeam_channel::bounded(1);
    let (human_done_tx, human_done_rx) = crossbeam_channel::bounded(1);
    let human_submit = std::thread::spawn(move || {
        let (reply, report_rx) = crossbeam_channel::bounded(1);
        let job = sw_core::tx_writer::TxJob {
            permit,
            payload: b"echo HUMAN\n".to_vec(),
            reply,
            aggregate: None,
        };
        let (_, guard) = submit_rx
            .submit_human_job_for_test(&tx, job)
            .expect("human submit 已排入 TX writer");
        enqueued_tx.send(()).expect("回報 human job 已排入 writer");
        report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("HumanLine writer report");
        drop(guard);
        human_done_tx.send(()).expect("回報 human TX 完成");
    });

    h.wait_for("human submit 抵達 timeout rescue gate", |rig| {
        rig.rx.human_submit_attempts_for_test() > 0
    });
    let submit_count_while_decision_paused = h.rx.human_submit_start_count_for_test();
    if gate_available_at_decision {
        enqueued_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("未持有 rescue gate 時 human job 先排入 writer");
        human_accepted_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("未持有 rescue gate 時 human bytes 先到 OS");
        release_human_tx
            .send(())
            .expect("釋放先送出的 human TX");
        human_done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("先送出的 human TX 已結算");
    }
    release_decision_tx
        .send(())
        .expect("timeout decision barrier 尚在等待");
    if !gate_available_at_decision {
        enqueued_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("rescue key 排隊後 human job 才可進 writer");
        human_accepted_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("第一個救援鍵後 human bytes 才到 OS");
        release_human_tx
            .send(())
            .expect("釋放 rescue key 後的 human TX");
        human_done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("rescue key 後的 human TX 已結算");
    }
    human_submit.join().expect("human submit worker 正常結束");
    let enqueue_order = [
        enqueue_order_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("第一個救援鍵已進 writer queue"),
        enqueue_order_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("後到 HumanLine 已進 writer queue"),
    ];
    assert_eq!(
        enqueue_order.map(|(class, _)| class),
        [
            sw_core::tx_writer::TxClass::SystemRecoverKey,
            sw_core::tx_writer::TxClass::HumanLine,
        ],
        "timeout 讀取完成且無 human 後，第一個救援鍵必須先進 writer queue"
    );
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r10_no_human_decision terminal");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("partial output\n^C"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
    assert_eq!(
        h.request(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 0,
            limit: 10,
        })["error_code"],
        PyValue::from("PROMPT_TIMEOUT_RECOVERED"),
        "result tail 記錄救援原因；command.get.error_code 維持 null"
    );
    assert!(
        !gate_available_at_decision,
        "timeout 無 human 判定至第一救援鍵入列期間必須持有同一 human submit gate"
    );
    assert_eq!(
        submit_count_while_decision_paused,
        submit_count_before,
        "decision 與第一救援鍵互斥期間，新 human submit 尚未開始"
    );
    let mut expected_tx = format!("{command}\n").into_bytes();
    expected_tx.extend_from_slice(b"\x03echo HUMAN\n");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), expected_tx);
}

#[test]
fn i294_r20_empty_recovery_releases_timeout_rescue_guard_and_allows_later_human_submit() {
    let profile = shell_profile_with_two_recovery_keys().replace("[CTRL_C, CTRL_D]", "[]");
    let h = ActorRig::new_with_hub(&profile).ready();
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("cat", |request| request.timeout_s = 1.0);
    wait_tx(&h, b"cat\n");

    let evaluated = wait_for_snapshot_accepted(&h.rx, |snapshot| snapshot.text.is_empty());
    assert!(evaluated.is_empty(), "cat command 的空 timeout snapshot: {evaluated:?}");
    i294_r10_advance_clock(&h, Duration::from_secs(2));
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r20_empty_recovery terminal");
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(""), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(state_of(&h), "ATTACHED");
    let tx_since = tx_rows(&h).into_iter().skip(tx_count).collect::<Vec<_>>();
    let unexpected_sources = tx_since
        .iter()
        .filter_map(|row| row.get("source").and_then(PyValue::as_str))
        .filter(|source| !matches!(*source, "agent" | "system:recover" | "system"))
        .collect::<Vec<_>>();
    assert!(unexpected_sources.is_empty(), "非預期 TX source：{unexpected_sources:?}");
    let recovery_tx = tx_since
        .iter()
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("system:recover"))
        .map(b64)
        .collect::<Vec<_>>();
    let expected_recovery_tx = h
        .timeout_recovery_keys()
        .iter()
        .map(|key| key.payload().to_vec())
        .collect::<Vec<_>>();
    assert!(expected_recovery_tx.is_empty());
    assert_eq!(recovery_tx, expected_recovery_tx);
    let command_and_recovery_tx = tx_since
        .iter()
        .filter(|row| {
            matches!(
                row.get("source").and_then(PyValue::as_str),
                Some("agent" | "system:recover")
            )
        })
        .flat_map(b64)
        .collect::<Vec<_>>();
    assert_eq!(
        command_and_recovery_tx,
        b"cat\n",
        "空 timeout_recovery_keys 必須走 recovery 且不得送救援鍵"
    );
    let reprobe_tx = tx_since
        .iter()
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("system"))
        .map(b64)
        .collect::<Vec<_>>();
    assert!(
        reprobe_tx.iter().all(|payload| payload == b"\n"),
        "ATTACHED reprobe 的 system 來源只可送 LF：{reprobe_tx:?}"
    );
    h.wait_for("空救援鍵清單釋放 timeout rescue guard", |rig| {
        rig.rx.timeout_rescue_gate_available_for_test()
    });

    let console = h.attach_pty_console("i294-r20-empty-recovery-human");
    console.push_input(b"echo AFTER_EMPTY\n");
    wait_tx(&h, b"echo AFTER_EMPTY\n");
    let tx_since = tx_rows(&h).into_iter().skip(tx_count).collect::<Vec<_>>();
    let unexpected_sources = tx_since
        .iter()
        .filter_map(|row| row.get("source").and_then(PyValue::as_str))
        .filter(|source| {
            !matches!(*source, "agent" | "system:recover" | "system")
                && !source.starts_with("human:")
        })
        .collect::<Vec<_>>();
    assert!(unexpected_sources.is_empty(), "非預期 TX source：{unexpected_sources:?}");
    let command_recovery_and_human_tx = tx_since
        .iter()
        .filter(|row| {
            matches!(
                row.get("source").and_then(PyValue::as_str),
                Some("agent" | "system:recover")
            ) || row
                .get("source")
                .and_then(PyValue::as_str)
                .is_some_and(|source| source.starts_with("human:"))
        })
        .flat_map(b64)
        .collect::<Vec<_>>();
    assert_eq!(
        command_recovery_and_human_tx,
        b"cat\necho AFTER_EMPTY\n",
        "空清單 recovery 收尾後 human submit 必須能送達"
    );
    let reprobe_tx = tx_rows(&h)
        .into_iter()
        .skip(tx_count)
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("TX"))
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("system"))
        .map(|row| b64(&row))
        .collect::<Vec<_>>();
    assert!(
        reprobe_tx.iter().all(|payload| payload == b"\n"),
        "ATTACHED reprobe 的 system 來源只可送 LF：{reprobe_tx:?}"
    );
}

#[test]
fn i294_r20_non_ctrl_c_first_key_releases_timeout_rescue_guard_at_enqueue() {
    let profile = shell_profile_with_two_recovery_keys().replace("[CTRL_C, CTRL_D]", "[CTRL_D, CTRL_C]");
    let h = ActorRig::new(&profile).ready();
    h.dev.on_tx_reply(b"\x04", b"\r\nroot@t:/# ");
    let tx_start = h.dev.tx_len();
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("cat", |request| request.timeout_s = 1.0);
    wait_tx(&h, b"cat\n");

    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    let _release_on_drop = I294R15ReleaseWriterOnDrop(h.dev.clone());
    let (enqueue_tx, enqueue_rx) = crossbeam_channel::unbounded();
    h.tx_handle().set_enqueue_hook_for_test(Some(Arc::new(move |class, op_id| {
        enqueue_tx.send((class, op_id)).expect("記錄 rescue 與 human enqueue 次序");
    })));
    let evaluated = wait_for_snapshot_accepted(&h.rx, |snapshot| snapshot.text.is_empty());
    assert!(evaluated.is_empty(), "cat command 的空 timeout snapshot: {evaluated:?}");
    i294_r10_advance_clock(&h, Duration::from_secs(2));
    h.dev.wait_blocked();

    assert_eq!(
        h.dev.tx_since(tx_start),
        b"cat\n\x04",
        "設定順序的第一鍵必須是 CTRL_D，且 writer 尚在此鍵的 report 等待中"
    );
    assert!(!is_done(&h, &id), "第一鍵 writer 尚未回報，OpRunner 不得已收尾");
    bc22_assert_zero_decision_meta(&h, &id, "i294_r20_non_ctrl_c running");
    // OpRunner 在入列後才釋放 guard，writer 可能先一步卡在 BlockForever；以有界等待觀察釋放。
    // writer 在整段等待期間都卡住（report 未返回），所以仍證明「report 返回前就釋放」。
    wait_until("CTRL_D 入列後、writer report 尚未返回時就必須釋放 rescue guard", || {
        h.rx.timeout_rescue_gate_available_for_test()
    });
    assert_eq!(
        h.dev.tx_since(tx_start),
        b"cat\n\x04",
        "等待 guard 釋放期間 writer 仍卡在第一鍵，不得送出後續救援鍵"
    );
    assert!(!is_done(&h, &id), "等待 guard 釋放期間 writer 仍未回報，OpRunner 不得已收尾");
    assert_eq!(
        enqueue_rx.recv_timeout(Duration::from_secs(5)).expect("第一救援鍵入列").0,
        sw_core::tx_writer::TxClass::SystemRecoverKey
    );

    let tx = h.tx_handle();
    let permit = i294_r10_human_line_permit(&h, 9_294_201);
    let submit_rx = Arc::clone(&h.rx);
    let (human_enqueued_tx, human_enqueued_rx) = crossbeam_channel::bounded(1);
    let (human_done_tx, human_done_rx) = crossbeam_channel::bounded(1);
    let human_submit = std::thread::spawn(move || {
        let (reply, report_rx) = crossbeam_channel::bounded(1);
        let job = sw_core::tx_writer::TxJob {
            permit,
            payload: b"echo AFTER_FIRST_KEY\n".to_vec(),
            reply,
            aggregate: None,
        };
        let (_, guard) = submit_rx
            .submit_human_job_for_test(&tx, job)
            .expect("rescue guard 釋放後 human submit 應能入列");
        human_enqueued_tx.send(()).expect("human line 已入列");
        let report = report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("HumanLine writer report");
        drop(guard);
        human_done_tx.send(report).expect("human line writer 結果已回報");
    });
    human_enqueued_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("CTRL_D 已入列且 writer report 暫停時 human submit 仍可入列");
    assert_eq!(
        enqueue_rx.recv_timeout(Duration::from_secs(5)).expect("human line 入列").0,
        sw_core::tx_writer::TxClass::HumanLine
    );

    h.dev.release_block();
    let human_report = human_done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("human line 已由 writer 收尾");
    assert!(matches!(
        human_report.result.outcome,
        sw_pal::TxOutcome::Completed(n) if n == b"echo AFTER_FIRST_KEY\n".len()
    ));
    human_submit.join().expect("human submit worker 正常結束");
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r20_non_ctrl_c terminal");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(""), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_D"), "{result:?}");
    let result_tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(
        result_tail["error_code"],
        PyValue::from("PROMPT_TIMEOUT_RECOVERED"),
        "CTRL_D recovery 只由 result tail 表示"
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"cat\n\x04echo AFTER_FIRST_KEY\n",
        "非 CTRL_C 首鍵後 human bytes 緊接入列，不得多送 CTRL_C"
    );
}

#[derive(Clone, Copy, Debug)]
enum I294R11HumanState {
    QueuedAtDecision,
    RegisteredBeforeDecision,
    FenceRejectedBeforeReport,
}

#[derive(Clone, Copy, Debug)]
enum I294R11TimeoutEntry {
    Silence,
    OperationDeadline,
}

struct I294R11HumanSubmission {
    completed_rx: crossbeam_channel::Receiver<sw_core::tx_writer::TxReport>,
    join: Option<std::thread::JoinHandle<()>>,
}

fn i294_r11_permit(
    h: &ActorRig,
    op_id: u64,
    class: sw_core::tx_writer::TxClass,
) -> sw_core::tx_writer::TxPermit {
    let (epoch, owner_gen, fsm_gen, input_epoch) = h.fence.with(|state| {
        (
            state.active_epoch.expect("ActorRig bridge 已開啟"),
            state.owner_gen,
            state.fsm_gen,
            state.input_epoch,
        )
    });
    sw_core::tx_writer::TxPermit {
        op_id: OpId(op_id),
        epoch,
        owner_gen,
        fsm_gen,
        class,
        source: "human:r11-test".into(),
        cmd_id: None,
        log: true,
        secret_tx: None,
        input_epoch: matches!(class, sw_core::tx_writer::TxClass::HumanRaw | sw_core::tx_writer::TxClass::HumanReplay)
            .then_some(input_epoch),
        replay_hold: None,
        probe_id: None,
    }
}

fn i294_r15_enqueue_writer_job(
    h: &ActorRig,
    op_id: u64,
    payload: &[u8],
) -> crossbeam_channel::Receiver<sw_core::tx_writer::TxReport> {
    let mut permit = i294_r11_permit(h, op_id, sw_core::tx_writer::TxClass::LeaseOwner);
    permit.log = false;
    let (reply, report_rx) = crossbeam_channel::bounded(1);
    h.tx_handle()
        .jobs
        .send(sw_core::tx_writer::TxJob {
            permit,
            payload: payload.to_vec(),
            reply,
            aggregate: None,
        })
        .expect("測試 writer job 已入列");
    report_rx
}

fn i294_r15_fill_writer_queue(h: &ActorRig, first_op_id: u64) {
    let tx = h.tx_handle();
    let capacity = tx.jobs.capacity().expect("writer queue 為有界 channel");
    for index in 0..capacity {
        let mut permit = i294_r11_permit(
            h,
            first_op_id + index as u64,
            sw_core::tx_writer::TxClass::LeaseOwner,
        );
        permit.log = false;
        let (reply, _report_rx) = crossbeam_channel::bounded(1);
        tx.jobs
            .try_send(sw_core::tx_writer::TxJob {
                permit,
                payload: b"FILL".to_vec(),
                reply,
                aggregate: None,
            })
            .expect("writer queue 尚有容量時可塞入 filler");
    }
    assert_eq!(tx.jobs.len(), capacity, "writer queue 已確實滿載");
}

struct I294R15ReleaseWriterOnDrop(sw_pal::fakes::serial::FakeDevice);

impl Drop for I294R15ReleaseWriterOnDrop {
    fn drop(&mut self) {
        self.0.release_block();
    }
}

#[test]
fn i294_r15_pump_yields_timeout_decision_while_writer_queue_is_full() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-r15-pump-full");
    let tx_count = h.wal_tx_payloads().len();
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    let blocker = i294_r15_enqueue_writer_job(&h, 9_294_150, b"BLOCK");
    h.dev.wait_blocked();
    let _release_on_drop = I294R15ReleaseWriterOnDrop(h.dev.clone());
    i294_r15_fill_writer_queue(&h, 9_294_200);

    let (pump_take_tx, pump_take_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_human_pump_after_take_hook_for_test(Some(Arc::new(move || {
            pump_take_tx.send(()).expect("human pump 已取出 job");
        })));
    let (capacity_wait_tx, capacity_wait_rx) = crossbeam_channel::bounded(1);
    h.tx_handle()
        .set_capacity_wait_hook_for_test(Some(Arc::new(move || {
            capacity_wait_tx.send(()).expect("pump 已在 rescue gate 外等待 writer 容量");
        })));
    console.push_input(b"P");
    pump_take_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("pump 已取出 human job");
    capacity_wait_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("滿載 enqueue 已讓出 rescue gate 並等待容量");
    assert_eq!(h.rx.human_in_flight_for_test(), 1, "effect guard 在 pump 等容量期間仍在途");
    assert_eq!(h.rx.human_submit_start_count_for_test(), 0, "未成功 enqueue 不記 submit 起點");

    let decision_rx = Arc::clone(&h.rx);
    let (decision_tx, decision_done_rx) = crossbeam_channel::bounded(1);
    let decision = std::thread::spawn(move || {
        decision_tx
            .send(decision_rx.timeout_rescue_human_seen_for_test(0, 0))
            .expect("timeout 訊號讀取結果已回傳");
    });
    assert!(
        decision_done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("writer 尚未釋放時 timeout 已讀完訊號"),
        "pump 的實際 HumanTx guard 使結果走 human tuple"
    );
    assert_eq!(h.dev.tx_since(0).iter().filter(|byte| **byte == 3 || **byte == 4).count(), 0);
    decision.join().expect("timeout decision thread 正常結束");

    h.dev.release_block();
    blocker
        .recv_timeout(Duration::from_secs(5))
        .expect("writer blocker 已收斂");
    h.wait_for("pump job 在容量恢復後送出", |rig| wal_tx_has(rig, b"P"));
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count)
            .iter()
            .filter(|byte| **byte == 3 || **byte == 4)
            .count(),
        0,
        "滿載 pump 案例不得送出救援鍵"
    );
}

fn i294_r15_human_line_full_queue_case(timeout_entry: I294R11TimeoutEntry) {
    use sw_core::session_core::OpGrant;

    let h = ActorRig::new(SHELL_PROFILE).ready();
    let command = "printf R15_HUMAN_LINE";
    let response = format!("{command}\r\npartial output\r\n").into_bytes();
    h.dev.on_tx_reply(format!("{command}\n").as_bytes(), &response);
    settle_auto_replies_before_tx_report(&h);
    let (wait_started_tx, wait_started_rx) = crossbeam_channel::bounded(1);
    h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        wait_started_tx.send(()).expect("command completion wait 已開始");
    })));
    let (decision_read_tx, decision_read_rx) = crossbeam_channel::bounded(1);
    h.rx.set_timeout_rescue_read_hook_for_test(Some(Arc::new(move || {
        decision_read_tx
            .send(())
            .expect("timeout 已完成四項訊號讀取");
    })));
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| match timeout_entry {
        I294R11TimeoutEntry::Silence => {
            request.timeout_s = 30.0;
            request.expected_duration_s = Some(120.0);
        }
        I294R11TimeoutEntry::OperationDeadline => request.timeout_s = 0.2,
    });
    wait_tx(&h, format!("{command}\n").as_bytes());
    wait_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command 已進入 timeout 等待");

    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    let blocker = i294_r15_enqueue_writer_job(&h, 9_294_300, b"BLOCK");
    h.dev.wait_blocked();
    let _release_on_drop = I294R15ReleaseWriterOnDrop(h.dev.clone());
    i294_r15_fill_writer_queue(&h, 9_294_400);

    let ctx = h.op_ctx_for_test();
    let (epoch, owner_gen, fsm_gen) = h.fence.with(|state| {
        (
            state.active_epoch.expect("ActorRig bridge 已開啟"),
            state.owner_gen,
            state.fsm_gen,
        )
    });
    let grant = OpGrant {
        op_id: OpId(9_294_399),
        epoch,
        owner_gen,
        fsm_gen,
        cmd_id: None,
    };
    let (capacity_wait_tx, capacity_wait_rx) = crossbeam_channel::bounded(1);
    h.tx_handle()
        .set_capacity_wait_hook_for_test(Some(Arc::new(move || {
            capacity_wait_tx.send(()).expect("HumanLine 已讓出 gate 等 writer 容量");
        })));
    let human = std::thread::spawn(move || {
        sw_core::op_runner::send_human_line_for_test(&ctx, &grant, b"echo HUMAN_LINE\n")
    });
    capacity_wait_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("HumanLine 已在 writer 滿載時讓出 rescue gate");
    assert_eq!(h.rx.human_in_flight_for_test(), 1, "HumanLine guard 在容量等待期間仍在途");
    assert_eq!(h.rx.human_submit_start_count_for_test(), 0, "滿載時尚未記錄成功 enqueue");
    let matched_command = command.to_string();
    let evaluated = wait_for_snapshot_accepted(&h.rx, move |snapshot| {
        snapshot.text.contains(&matched_command) && snapshot.text.contains("partial output")
    });
    assert!(evaluated.contains(command) && evaluated.contains("partial output"), "{evaluated:?}");

    match timeout_entry {
        I294R11TimeoutEntry::Silence => h.clock.advance(Duration::from_secs(31)),
        I294R11TimeoutEntry::OperationDeadline => h.clock.advance(Duration::from_millis(201)),
    }
    decision_read_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer 尚未釋放時 timeout 已讀完四項訊號");
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r15_human_line_full_queue terminal ({timeout_entry:?})"));
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        format!("{command}\n").as_bytes(),
        "timeout 讀取完成至 writer 釋放前沒有救援 TX"
    );
    assert_eq!(h.rx.human_in_flight_for_test(), 1, "HumanLine 仍在容量等待中");

    h.dev.release_block();
    blocker
        .recv_timeout(Duration::from_secs(5))
        .expect("writer blocker 已收斂");
    let report = human
        .join()
        .expect("HumanLine sender 正常結束");
    assert!(report.reject.is_none(), "HumanLine 在容量恢復後獲 writer 處理");
    assert!(
        wal_tx_bytes_since(&h, tx_count).ends_with(b"echo HUMAN_LINE\n"),
        "HumanLine 實際入列並保留 WAL：{:?}",
        wal_tx_bytes_since(&h, tx_count)
    );
    assert_eq!(h.rx.human_in_flight_for_test(), 0, "writer report 後釋放 HumanLine guard");
}

#[test]
fn i294_r15_human_line_full_queue_timeout_entries_finish_before_writer_release() {
    i294_r15_human_line_full_queue_case(I294R11TimeoutEntry::Silence);
    i294_r15_human_line_full_queue_case(I294R11TimeoutEntry::OperationDeadline);
}

fn i294_r11_enqueue_human(
    h: &ActorRig,
    class: sw_core::tx_writer::TxClass,
    reply_capacity: usize,
    hold_until_report: bool,
) -> I294R11HumanSubmission {
    let tx = h.tx_handle();
    let permit = i294_r11_permit(h, 9_294_110, class);
    let (reply, report_rx) = crossbeam_channel::bounded(reply_capacity);
    let report_waiter = report_rx.clone();
    let (completed_tx, completed_rx) = crossbeam_channel::bounded(1);
    let (queued_tx, queued_rx) = crossbeam_channel::bounded(1);
    let rx = Arc::clone(&h.rx);
    let join = std::thread::spawn(move || {
        let (_, guard) = rx
            .submit_human_job_for_test(
                &tx,
                sw_core::tx_writer::TxJob {
                    permit,
                    payload: b"echo HUMAN\n".to_vec(),
                    reply,
                    aggregate: None,
                },
            )
            .expect("human job 已排入 TX writer");
        queued_tx.send(()).expect("回報 human job 已排入 writer");
        let report = if hold_until_report {
            Some(
                report_waiter
                    .recv_timeout(Duration::from_secs(10))
                    .expect("Human TX writer report"),
            )
        } else {
            None
        };
        drop(guard);
        if let Some(report) = report {
            completed_tx.send(report).expect("回報 Human TX 結算");
        }
    });
    queued_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("human submit 已開始並排入 writer");
    I294R11HumanSubmission {
        completed_rx,
        join: Some(join),
    }
}

fn i294_r11_enqueue_blocker(
    h: &ActorRig,
    op_id: u64,
) -> crossbeam_channel::Receiver<sw_core::tx_writer::TxReport> {
    let tx = h.tx_handle();
    let permit = i294_r11_permit(h, op_id, sw_core::tx_writer::TxClass::LeaseOwner);
    let (reply, report_rx) = crossbeam_channel::bounded(1);
    tx.jobs
        .send(sw_core::tx_writer::TxJob {
            permit,
            payload: b"\n".to_vec(),
            reply,
            aggregate: None,
        })
        .expect("writer blocker 已排入 TX queue");
    report_rx
}

fn i294_r11_run_timeout_case(
    human_state: I294R11HumanState,
    timeout_entry: I294R11TimeoutEntry,
    echo_found: bool,
) {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let command = "printf R11_HUMAN";
    let tx_count = h.wal_tx_payloads().len();
    let writes_before = h.dev.write_calls();
    let mut steps = vec![FakeWriteStep::BlockForever, FakeWriteStep::Accept(usize::MAX)];
    if matches!(human_state, I294R11HumanState::QueuedAtDecision) {
        steps.push(FakeWriteStep::BlockForever);
    }
    h.dev.script_write(steps);
    let initial_blocker_report = i294_r11_enqueue_blocker(&h, 9_294_109);
    h.dev.wait_blocked();

    let response = if echo_found {
        format!("{command}\r\npartial output\r\n")
    } else {
        "partial output\r\n".to_string()
    };
    let rx_before_command = h.rx.total_bytes();
    let rx_end_before_command = h.rx.snapshot_len();
    h.dev
        .on_tx_reply(format!("{command}\n").as_bytes(), response.as_bytes());
    let (command_write_tx, command_write_rx) = crossbeam_channel::bounded(1);
    let (release_command_tx, release_command_rx) = crossbeam_channel::bounded(1);
    let command_hook_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let command_hook_called_once = Arc::clone(&command_hook_called);
    h.dev.on_os_submit_after_write(Box::new(move || {
        if command_hook_called_once.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        command_write_tx
            .send(())
            .expect("command OS submit 已完成");
        release_command_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("測試釋放 command OS submit barrier");
    }));

    let (wait_entered_tx, wait_entered_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            wait_entered_tx.send(()).expect("completion waiter 已開始");
        })));
    let (timeout_read_tx, timeout_read_rx) = crossbeam_channel::bounded(1);
    h.rx.set_timeout_rescue_read_hook_for_test(Some(Arc::new(move || {
        timeout_read_tx
            .send(())
            .expect("timeout 已完成四項 human 訊號讀取");
    })));

    let (report_paused_tx, report_paused_rx) = crossbeam_channel::bounded(1);
    let (release_report_tx, release_report_rx) = crossbeam_channel::bounded(1);
    if matches!(human_state, I294R11HumanState::FenceRejectedBeforeReport) {
        h.rx
            .set_human_tx_report_hook_for_test(Some(Arc::new(move || {
                report_paused_tx
                    .send(())
                    .expect("human rejection report 到達 barrier");
                release_report_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("測試釋放 human rejection report");
            })));
    }

    let id = h.submit_with(command, |request| match timeout_entry {
        I294R11TimeoutEntry::Silence => {
            request.timeout_s = 30.0;
            request.expected_duration_s = Some(120.0);
        }
        I294R11TimeoutEntry::OperationDeadline => request.timeout_s = 0.2,
    });
    h.wait_for("command job 已排在 writer 前方", |rig| {
        rig.tx_handle().jobs.len() == 1
    });

    let blocker_report_rx = if matches!(human_state, I294R11HumanState::QueuedAtDecision) {
        Some(i294_r11_enqueue_blocker(&h, 9_294_113))
    } else {
        None
    };
    let human_class = if matches!(human_state, I294R11HumanState::FenceRejectedBeforeReport) {
        sw_core::tx_writer::TxClass::HumanRaw
    } else {
        sw_core::tx_writer::TxClass::HumanLine
    };
    let hold_until_report = true;
    let report_capacity = if matches!(human_state, I294R11HumanState::FenceRejectedBeforeReport) {
        0
    } else {
        1
    };
    let human = i294_r11_enqueue_human(&h, human_class, report_capacity, hold_until_report);
    let submitted_count = h.rx.human_submit_start_count_for_test();
    assert_eq!(submitted_count, 1, "human submit 在 command OS submit 前開始");
    assert_eq!(h.rx.human_in_flight_for_test(), 1, "writer report 前 human job 保持在途");

    if matches!(human_state, I294R11HumanState::FenceRejectedBeforeReport) {
        let permit = i294_r11_permit(
            &h,
            9_294_112,
            sw_core::tx_writer::TxClass::HumanRaw,
        );
        assert_eq!(
            h.tx_handle().fence_verdict(&permit),
            Err(sw_core::tx_writer::FenceReject::HumanAdmissionClosed),
            "actor foreground 已關閉 HumanRaw admission；排隊 permit 會由 writer fence 拒絕"
        );
    }

    h.dev.release_block();
    initial_blocker_report
        .recv_timeout(Duration::from_secs(5))
        .expect("初始 writer barrier 已收斂");
    command_write_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command 已到 OS submit 後置 barrier");
    // 同 `i294_r10_run_silence_submit_race`：回應的文字要在 TX 回報（silence 基準）之前就在視窗裡。
    wait_reader_published(
        &h.rx,
        rx_before_command + response.len() as u64,
        rx_end_before_command + response.chars().count() as u64,
        "命令的回應應在 TX 回報前追加到視窗",
    );
    release_command_tx
        .send(())
        .expect("釋放 command OS submit barrier");
    wait_tx(&h, format!("{command}\n").as_bytes());
    if matches!(human_state, I294R11HumanState::QueuedAtDecision) {
        h.dev.wait_blocked();
        assert_eq!(
            h.dev.write_calls(),
            writes_before + 3,
            "writer 正停在 command 後的 blocker，human job 仍留在佇列"
        );
    }
    if matches!(human_state, I294R11HumanState::RegisteredBeforeDecision) {
        let report = human
            .completed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("human TX 已完成 observer 登錄與 writer report");
        assert_eq!(report.result.outcome, sw_pal::TxOutcome::Completed(b"echo HUMAN\n".len()));
        assert!(report.reject.is_none());
        assert!(h.rx.human_tx_state().generation > 0);
        assert!(!h.rx.snapshot_from(0).tx_submit_pending);
        assert_eq!(h.rx.human_in_flight_for_test(), 0, "writer report 回來後 guard 已釋放");
    }
    if matches!(human_state, I294R11HumanState::FenceRejectedBeforeReport) {
        report_paused_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("writer 已拒絕 human permit，report 尚未回傳 submitter");
        assert_eq!(h.rx.human_tx_state().generation, 0);
        assert!(!h.rx.snapshot_from(0).tx_submit_pending);
        assert_eq!(h.rx.human_in_flight_for_test(), 1, "拒絕 report 尚未回傳時仍在途");
    }

    wait_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("命令 TX 後 completion waiter 已建立");
    let matched_command = command.to_string();
    let (evaluated_rx, resume_evaluation_tx) =
        pause_on_snapshot_accepted(&h.rx, move |snapshot| {
            snapshot.text.contains("partial output")
                && (!echo_found || snapshot.text.contains(&matched_command))
        });
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已判定本次 R11 partial snapshot");
    assert!(evaluated.contains("partial output"), "{evaluated:?}");
    resume_evaluation_tx
        .send(())
        .expect("釋放已判定的 R11 partial snapshot");
    match timeout_entry {
        I294R11TimeoutEntry::Silence => i294_r10_advance_clock(&h, Duration::from_secs(31)),
        I294R11TimeoutEntry::OperationDeadline => {
            i294_r10_advance_clock(&h, Duration::from_millis(201))
        }
    }

    timeout_read_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|error| {
            panic!(
                "timeout 已完成四項訊號讀取，human report 尚未釋放：state={human_state:?}, entry={timeout_entry:?}, echo={echo_found}, error={error}"
            )
        });
    if !matches!(human_state, I294R11HumanState::RegisteredBeforeDecision) {
        assert_eq!(h.rx.human_in_flight_for_test(), 1, "timeout 決策時 human report 尚未回來");
    }

    if let Some(blocker_report) = blocker_report_rx.as_ref() {
        h.dev.release_block();
        blocker_report
            .recv_timeout(Duration::from_secs(5))
            .expect("writer blocker 已收斂");
    }
    if matches!(human_state, I294R11HumanState::FenceRejectedBeforeReport) {
        release_report_tx
            .send(())
            .expect("釋放 fence rejection report barrier");
        h.rx.set_human_tx_report_hook_for_test(None);
    }
    if !matches!(human_state, I294R11HumanState::RegisteredBeforeDecision) {
        let report = human
            .completed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("human writer report 已回來且 in-flight guard 已釋放");
        match human_state {
            I294R11HumanState::FenceRejectedBeforeReport => assert_eq!(
                report.reject,
                Some(sw_core::tx_writer::FenceReject::HumanAdmissionClosed)
            ),
            I294R11HumanState::QueuedAtDecision => {
                assert!(report.reject.is_none());
                assert_eq!(
                    report.result.outcome,
                    sw_pal::TxOutcome::Completed(b"echo HUMAN\n".len())
                );
            }
            I294R11HumanState::RegisteredBeforeDecision => unreachable!(),
        }
        assert_eq!(h.rx.human_in_flight_for_test(), 0, "writer report 回來後 in-flight 清零");
    }
    if let Some(join) = human.join {
        join.join().expect("human submit worker 正常結束");
    }

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(
        &h,
        &id,
        &format!("i294_r11_run_timeout_case terminal ({human_state:?}, {timeout_entry:?}, echo={echo_found})"),
    );
    let expected_stdout = if echo_found {
        format!("{command}\npartial output")
    } else {
        "partial output\n".to_string()
    };
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{result:?}");
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));

    let tx_bytes = wal_tx_bytes_since(&h, tx_count);
    assert!(!tx_bytes.contains(&0x03) && !tx_bytes.contains(&0x04), "timeout human route has zero rescue TX: {tx_bytes:?}");
}

fn i294_r11_run_matrix(human_state: I294R11HumanState) {
    for timeout_entry in [
        I294R11TimeoutEntry::Silence,
        I294R11TimeoutEntry::OperationDeadline,
    ] {
        for echo_found in [true, false] {
            i294_r11_run_timeout_case(human_state, timeout_entry, echo_found);
        }
    }
}

#[test]
fn i294_r11_human_job_queued_before_command_submit_suppresses_rescue() {
    i294_r11_run_matrix(I294R11HumanState::QueuedAtDecision);
}

#[test]
fn i294_r11_human_tx_registered_before_timeout_decision_suppresses_rescue() {
    i294_r11_run_matrix(I294R11HumanState::RegisteredBeforeDecision);
}

#[test]
fn i294_r11_fence_rejected_human_job_before_report_suppresses_rescue() {
    i294_r11_run_matrix(I294R11HumanState::FenceRejectedBeforeReport);
}

#[derive(Clone, Copy)]
enum I294R12PumpPause {
    BeforeTake,
    AfterTake,
}

#[derive(Clone, Copy)]
enum I294R12TimeoutEntry {
    Silence,
    OperationDeadline,
}

fn i294_r12_run_pump_timeout_case(
    pump_pause: I294R12PumpPause,
    timeout_entry: I294R12TimeoutEntry,
    echo_found: bool,
) {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    settle_auto_replies_before_tx_report(&h);
    let (pump_paused_tx, pump_paused_rx) = crossbeam_channel::bounded(1);
    let (release_pump_tx, release_pump_rx) = crossbeam_channel::bounded(1);
    let pause = Arc::new(move || {
        pump_paused_tx
            .send(())
            .expect("human pump 到達指定 pause point");
        let _ = release_pump_rx.recv_timeout(Duration::from_secs(10));
    });
    match pump_pause {
        I294R12PumpPause::BeforeTake => {
            h.rx.set_human_pump_before_take_hook_for_test(Some(pause));
        }
        I294R12PumpPause::AfterTake => {
            h.rx.set_human_pump_after_take_hook_for_test(Some(pause));
        }
    }

    let console = h.attach_pty_console("i294-r12-pump");
    console.push_input(b"echo HUMAN\n");
    pump_paused_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("pump 到達受控 pause point");
    let (queued_barrier_tx, queued_barrier_rx) = crossbeam_channel::bounded(1);
    h.data_sender()
        .send(DataEvent::TestBarrier {
            reply: queued_barrier_tx,
        })
        .expect("排入 human console input 後的 actor data barrier");
    queued_barrier_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("human console input 已由 actor 處理並提交 pump job");
    let in_flight_at_pause = h.rx.human_in_flight_for_test();

    let command = "printf R12_PUMP_HUMAN";
    let response = if echo_found {
        format!("{command}\r\npartial output\r\n")
    } else {
        "partial output\r\n".to_string()
    };
    h.dev
        .on_tx_reply(format!("{command}\n").as_bytes(), response.as_bytes());
    let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
    let (release_deadline_tx, release_deadline_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            deadline_started_tx
                .send(())
                .expect("completion waiter 已建立 operation deadline");
            release_deadline_rx
                .recv()
                .expect("釋放已建立的 R12 completion waiter");
        })));
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| match timeout_entry {
        I294R12TimeoutEntry::Silence => {
            request.timeout_s = 2.0;
            request.expected_duration_s = Some(120.0);
        }
        I294R12TimeoutEntry::OperationDeadline => request.timeout_s = 0.2,
    });
    wait_tx(&h, format!("{command}\n").as_bytes());
    deadline_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("operation deadline 已建立，現在才推進假時鐘");
    let matched_command = command.to_string();
    let (timeout_tx, timeout_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_human_timeout_decision_hook_for_test(Some(Arc::new(move || {
            timeout_tx
                .send(())
                .expect("R12 timeout 已依 human in-flight 作出決策");
        })));
    let (evaluated_rx, resume_evaluation_tx) = pause_on_snapshot_accepted(&h.rx, move |snapshot| {
        snapshot.text.contains("partial output")
            && (!echo_found || snapshot.text.contains(&matched_command))
    });
    release_deadline_tx
        .send(())
        .expect("釋放 R12 completion wait 進入 snapshot evaluator");
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已接受本次 R12 partial snapshot");
    assert!(evaluated.contains("partial output"), "{evaluated:?}");
    match timeout_entry {
        I294R12TimeoutEntry::Silence => h.advance(Duration::from_secs(3)),
        I294R12TimeoutEntry::OperationDeadline => h.advance(Duration::from_millis(201)),
    }
    resume_evaluation_tx
        .send(())
        .expect("釋放已接受的 R12 partial snapshot");
    timeout_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R12 human timeout decision event");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r12_run_pump_timeout_case terminal");
    let expected_stdout = if echo_found {
        format!("{command}\npartial output")
    } else {
        "partial output\n".to_string()
    };
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(expected_stdout), "{result:?}");
    assert_eq!(
        in_flight_at_pause, 1,
        "actor lane 已產生 HumanTx effect 且 job 位於 pump channel／pump local 時，guard 必須已可見"
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        format!("{command}\n").as_bytes(),
        "human job 在途時 timeout 不可送救援 TX"
    );

    let (replay_effect_tx, replay_effect_rx) = crossbeam_channel::bounded(1);
    let (release_replay_tx, release_replay_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_human_tx_before_effect_hook_for_test(Some(Arc::new(move || {
            replay_effect_tx
                .send(())
                .expect("命令收尾後 human replay effect 到達 barrier");
            release_replay_rx
                .recv()
                .expect("釋放命令收尾後的 human replay effect");
        })));
    release_pump_tx.send(()).expect("釋放 human pump");
    h.rx.set_human_pump_before_take_hook_for_test(None);
    h.rx.set_human_pump_after_take_hook_for_test(None);
    replay_effect_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("timeout 收尾後 human replay effect 已進入 actor");
    let (human_completed_rx, release_human_completed_tx) =
        h.actor_probe().pause_before_next("HumanTxCompleted");
    release_replay_tx
        .send(())
        .expect("釋放已辨識的 human replay effect");
    human_completed_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("human writer report 已到達 actor dispatch");
    release_human_completed_tx
        .send(())
        .expect("釋放 HumanTxCompleted actor event");
    let _ = h.get_state();
    assert_eq!(h.rx.human_in_flight_for_test(), 0, "writer report 收尾後不可洩漏 guard");
}

fn i294_r12_run_pump_timeout_matrix(pump_pause: I294R12PumpPause) {
    for timeout_entry in [
        I294R12TimeoutEntry::Silence,
        I294R12TimeoutEntry::OperationDeadline,
    ] {
        for echo_found in [true, false] {
            i294_r12_run_pump_timeout_case(pump_pause, timeout_entry, echo_found);
        }
    }
}

#[test]
fn i294_r12_human_job_guarded_before_pump_take_suppresses_rescue() {
    i294_r12_run_pump_timeout_matrix(I294R12PumpPause::BeforeTake);
}

#[test]
fn i294_r12_human_job_guarded_after_pump_take_suppresses_rescue() {
    i294_r12_run_pump_timeout_matrix(I294R12PumpPause::AfterTake);
}

#[test]
fn i294_r13_actor_transition_effect_barrier_holds_unstarted_guard() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-r14-actor-barrier");
    let starts_before = h.rx.human_submit_start_count_for_test();
    let (dispatch_entered_tx, dispatch_entered_rx) = crossbeam_channel::bounded(1);
    let (release_dispatch_tx, release_dispatch_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_dispatch_before_guard_registration_hook_for_test(Some(Arc::new(move || {
            dispatch_entered_tx
                .send(())
                .expect("actor transition 已完成、guard 尚未登記");
            release_dispatch_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("測試釋放 dispatch/guard 屏障");
        })));
    let (pump_entered_tx, pump_entered_rx) = crossbeam_channel::bounded(1);
    let (release_pump_tx, release_pump_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_human_pump_before_take_hook_for_test(Some(Arc::new(move || {
            pump_entered_tx.send(()).expect("human pump 已啟動");
            release_pump_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("測試釋放 human pump");
        })));

    console.push_input(b"echo HUMAN\n");
    dispatch_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 在 transition 完成、guard 登記前進入屏障");
    assert_eq!(h.rx.human_in_flight_for_test(), 0);
    assert_eq!(h.rx.human_submit_start_count_for_test(), starts_before);

    release_dispatch_tx
        .send(())
        .expect("actor dispatch 仍停在實際 guard 登記前");
    pump_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("HumanTx effect 已交給受控 pump");
    assert_eq!(h.rx.human_in_flight_for_test(), 1);
    assert_eq!(
        h.rx.human_submit_start_count_for_test(),
        starts_before,
        "guard 登記不提前增加 writer enqueue 計數"
    );

    release_pump_tx.send(()).expect("human pump 仍在受控屏障");
    wait_tx(&h, b"echo HUMAN\n");
    h.wait_for("HumanTx report 後 guard 清理", |rig| {
        rig.rx.human_in_flight_for_test() == 0
    });
    assert_eq!(
        h.rx.human_submit_start_count_for_test(),
        starts_before + 1,
        "writer enqueue 成功後才記錄 submit 起點"
    );
}

#[test]
fn i294_r13_transition_to_effect_barrier_guards_both_timeout_entries() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let command = "printf R14_NO_HUMAN";
    h.dev
        .on_tx_reply(format!("{command}\n").as_bytes(), b"partial output\r\n");
    let tx_count = h.wal_tx_payloads().len();
    let starts_before = h.rx.human_submit_start_count_for_test();
    let (wait_started_tx, wait_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            wait_started_tx.send(()).expect("command completion waiter 已開始");
        })));
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, format!("{command}\n").as_bytes());
    wait_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("推進假時鐘前 completion waiter 已進入");
    h.wait_for("命令已收到無 prompt 的部分輸出", |rig| {
        rig.rx.text_from(0).contains("partial output")
    });
    let (evaluated_rx, resume_evaluation_tx) = pause_on_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.contains("partial output")
    });
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R13 evaluator 已接受 partial snapshot");
    assert!(evaluated.contains("partial output"), "{evaluated:?}");

    let (dispatch_entered_tx, dispatch_entered_rx) = crossbeam_channel::bounded(1);
    let (release_dispatch_tx, release_dispatch_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_dispatch_before_guard_registration_hook_for_test(Some(Arc::new(move || {
            dispatch_entered_tx
                .send(())
                .expect("actor 已進入實際 dispatch 區段");
            release_dispatch_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("測試釋放不含 HumanTx 的 dispatch");
        })));
    h.send_control(ControlEvent::Tick);
    dispatch_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Tick transition 已完成、guard 登記前停在同一屏障");
    assert_eq!(h.rx.human_in_flight_for_test(), 0);
    assert_eq!(h.rx.human_submit_start_count_for_test(), starts_before);

    let (attempt_tx, attempt_rx) = crossbeam_channel::bounded(1);
    let (read_tx, read_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_timeout_rescue_attempt_hook_for_test(Some(Arc::new(move || {
            attempt_tx.send(()).expect("no-human timeout 已嘗試線性化判讀");
        })));
    h.rx
        .set_timeout_rescue_read_hook_for_test(Some(Arc::new(move || {
            read_tx.send(()).expect("no-human timeout 已讀取四項訊號");
        })));
    h.clock.advance(Duration::from_millis(201));
    resume_evaluation_tx
        .send(())
        .expect("釋放 R13 已接受的 partial snapshot");
    attempt_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("timeout 已嘗試進入線性化判讀");
    assert!(read_rx.try_recv().is_err(), "dispatch 未結束前不得讀取 timeout 訊號");
    assert!(!is_done(&h, &id), "dispatch 屏障期間 command 尚未完成");
    bc22_assert_zero_decision_meta(&h, &id, "i294_r13_transition_to_effect_barrier running");
    assert_eq!(h.rx.human_in_flight_for_test(), 0, "無 HumanTx 的 dispatch 不改變在途數");
    assert_eq!(h.rx.human_submit_start_count_for_test(), starts_before);
    assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n").as_bytes());

    release_dispatch_tx
        .send(())
        .expect("no-human dispatch 仍停在 guard 登記屏障");
    read_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("dispatch 完成後 timeout 讀取四項訊號");
    assert_eq!(h.rx.human_in_flight_for_test(), 0);
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r13_transition_to_effect_barrier terminal");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("partial output\n^C"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(tail["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"), "{tail:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n\x03").as_bytes());
}

fn i294_r13_wait_without_actor_rpc(
    h: &ActorRig,
    what: &str,
    mut condition: impl FnMut(&ActorRig) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if condition(h) {
            return;
        }
        assert!(Instant::now() < deadline, "等待逾時：{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn i294_r13_actor_effect_barrier_covers_timeout_entries_and_echo_states() {
    use sw_core::arbiter::{CommandRegistry, QueuedCommand};
    use sw_core::op_runner::{OpCtx, OpRunner, OpSpec};
    use sw_core::session_core::OpGrant;
    use sw_core::wal::{WalConfig, WalWriter};
    use sw_pal::fakes::wal_fs::FakeWalFs;
    use std::path::PathBuf;

    for (case_index, timeout_entry) in [
        I294R12TimeoutEntry::Silence,
        I294R12TimeoutEntry::OperationDeadline,
    ]
    .into_iter()
    .enumerate()
    {
        for echo_found in [true, false] {
            let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
            let command = "printf R14_EFFECT";
            let response = if echo_found {
                format!("{command}\r\npartial output\r\n")
            } else {
                "partial output\r\n".to_string()
            };
            h.dev
                .on_tx_reply(format!("{command}\n").as_bytes(), response.as_bytes());
            settle_auto_replies_before_tx_report(&h);
            let console = h.attach_pty_console("i294-r13-real-effect-barrier");
            let starts_before = h.rx.human_submit_start_count_for_test();
            let tx_count = h.wal_tx_payloads().len();
            let (effect_entered_tx, effect_entered_rx) = crossbeam_channel::bounded(1);
            let (release_effect_tx, release_effect_rx) = crossbeam_channel::bounded(1);
            h.rx
                .set_dispatch_before_guard_registration_hook_for_test(Some(Arc::new(move || {
                    effect_entered_tx
                        .send(())
                        .expect("actor transition 已完成，尚未登記實際 HumanTx guard");
                    release_effect_rx
                        .recv_timeout(Duration::from_secs(10))
                        .expect("測試釋放 actor dispatch/guard 屏障");
                })));
            console.push_input(b"echo HUMAN\n");
            effect_entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("actor transition 完成、guard 尚未登記");
            assert_eq!(h.rx.human_in_flight_for_test(), 0);
            assert_eq!(h.rx.human_submit_start_count_for_test(), starts_before);

            let (pump_entered_tx, pump_entered_rx) = crossbeam_channel::bounded(1);
            let (release_pump_tx, release_pump_rx) = crossbeam_channel::bounded(1);
            h.rx
                .set_human_pump_before_take_hook_for_test(Some(Arc::new(move || {
                    pump_entered_tx.send(()).expect("human pump 已啟動");
                    release_pump_rx
                        .recv_timeout(Duration::from_secs(10))
                        .expect("測試釋放 human pump queue 屏障");
                })));

            let (wait_started_tx, wait_started_rx) = crossbeam_channel::bounded(1);
            h.rx
                .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
                    wait_started_tx
                        .send(())
                        .expect("獨立 OpRunner 已開始 command completion wait");
                })));
            let op_wfs = FakeWalFs::new();
            let op_wal = Arc::new(WalWriter::open(
                WalConfig {
                    dir: PathBuf::from(format!("/fake/i294-r13-op-{case_index}-{echo_found}")),
                    rotate_bytes: 67_108_864,
                },
                op_wfs.clone(),
                h.clock.clone(),
            ));
            let op_wal_ref = Arc::clone(&op_wal);
            let (op_tx, op_rx) = crossbeam_channel::bounded(1);
            let runner = OpRunner::spawn(OpCtx {
                com: "COM0".into(),
                sid: String::new(),
                profile: profile_of(SHELL_PROFILE),
                rx: h.rx.clone(),
                tx: h.tx_handle(),
                wal: op_wal,
                clock: h.clock.clone(),
                control: op_tx,
                rng: Arc::new(|buf: &mut [u8]| {
                    for (index, byte) in buf.iter_mut().enumerate() {
                        *byte = index as u8;
                    }
                }),
                registry: CommandRegistry::new(),
            });
            let cmd_id = format!("i294-r13-direct-{case_index}-{echo_found}");
            let cmd_id_check = cmd_id.clone();
            let mut request = agent_submit(command);
            match timeout_entry {
                I294R12TimeoutEntry::Silence => {
                    request.timeout_s = 2.0;
                    request.expected_duration_s = Some(120.0);
                }
                I294R12TimeoutEntry::OperationDeadline => request.timeout_s = 0.2,
            }
            let (epoch, owner_gen, fsm_gen) = h.fence.with(|state| {
                (
                    state.active_epoch.expect("ActorRig 已 READY"),
                    state.owner_gen,
                    state.fsm_gen,
                )
            });
            runner.run(
                OpGrant {
                    op_id: OpId(0x294_1300 + (case_index * 2 + usize::from(!echo_found)) as u64),
                    epoch,
                    owner_gen,
                    fsm_gen,
                    cmd_id: Some(cmd_id.clone()),
                },
                OpSpec::Command(QueuedCommand {
                    sort_key: (0, 0),
                    cmd_id,
                    req: request,
                }),
            );
            i294_r13_wait_without_actor_rpc(&h, "獨立 OpRunner command TX", |rig| {
                wal_tx_has(rig, format!("{command}\n").as_bytes())
            });
            wait_started_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("OpRunner 已進入 completion wait");
            i294_r13_wait_without_actor_rpc(&h, "OpRunner 已收到無 prompt 的部分輸出", |rig| {
                rig.rx.text_from(0).contains("partial output")
            });
            let matched_command = command.to_string();
            let evaluated = wait_for_snapshot_accepted(&h.rx, move |snapshot| {
                snapshot.text.contains("partial output")
                    && (!echo_found || snapshot.text.contains(&matched_command))
            });
            assert!(evaluated.contains("partial output"), "{evaluated:?}");

            let (decision_attempt_tx, decision_attempt_rx) = crossbeam_channel::bounded(1);
            let (decision_read_tx, decision_read_rx) = crossbeam_channel::bounded(1);
            let (gate_event_tx, gate_event_rx) = crossbeam_channel::unbounded();
            h.rx.set_actor_dispatch_gate_hook_for_test(Some(Arc::new(move |event| {
                let _ = gate_event_tx.send(event);
            })));
            h.rx
                .set_timeout_rescue_attempt_hook_for_test(Some(Arc::new(move || {
                    decision_attempt_tx
                        .send(())
                        .expect("timeout 已嘗試進入線性化判讀");
                })));
            let tuple_rx = Arc::clone(&h.rx);
            h.rx
                .set_timeout_rescue_read_hook_for_test(Some(Arc::new(move || {
                    let snapshot = tuple_rx.snapshot_from(0);
                    decision_read_tx
                        .send((
                            snapshot.human_submit_start_count,
                            tuple_rx.human_in_flight_for_test(),
                            snapshot.tx_submit_pending,
                            snapshot.human_tx_state.generation,
                        ))
                        .expect("timeout 已讀完完整 human 訊號 tuple");
                })));
            match timeout_entry {
                I294R12TimeoutEntry::Silence => h.clock.advance(Duration::from_secs(3)),
                I294R12TimeoutEntry::OperationDeadline => {
                    h.clock.advance(Duration::from_millis(201))
                }
            }
            decision_attempt_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("timeout 已嘗試在 actor dispatch 中間讀訊號");
            let gate_event = gate_event_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("timeout 等待中的 gate event");
            assert_eq!(
                gate_event,
                sw_core::uart_bridge::ActorDispatchGateEvent::DecisionWaiting
            );
            assert!(decision_read_rx.try_recv().is_err(), "dispatch 屏障期間不得讀取訊號");
            assert!(op_rx.try_recv().is_err(), "dispatch 屏障期間 timeout 尚未完成");
            assert_eq!(h.rx.human_in_flight_for_test(), 0, "guard 尚未登記");
            assert_eq!(h.rx.human_submit_start_count_for_test(), starts_before);
            assert_eq!(
                wal_tx_bytes_since(&h, tx_count),
                format!("{command}\n").as_bytes(),
                "dispatch barrier 期間不得有 human 或救援 TX"
            );

            release_effect_tx
                .send(())
                .expect("actor dispatch 仍停在 guard 登記屏障");
            pump_entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("human effect 已交給受控 pump");
            let human_tuple = decision_read_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("dispatch 結束後 timeout 讀取完整 human 訊號 tuple");
            assert_eq!(human_tuple, (starts_before, 1, false, 0));
            let finished = op_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("OpRunner 已回報 timeout 結果");
            if let ControlEvent::OpFinished { outcome, .. } = finished {
                if let OpOutcome::CompletionUncertain { stdout, .. } = outcome {
                    let expected_stdout = if echo_found {
                        format!("{command}\npartial output")
                    } else {
                        "partial output\n".to_string()
                    };
                    assert_eq!(stdout, expected_stdout);
                    let op_rows: Vec<PyDict> = String::from_utf8_lossy(
                        &op_wfs.contents(&op_wal_ref.wal_path()).unwrap_or_default(),
                    )
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| match sw_proto::pyjson::loads(l).expect("op_wal 行應為合法 JSON") {
                        PyValue::Dict(d) => d,
                        other => panic!("op_wal 行應為 object，實際 {other:?}"),
                    })
                    .collect();
                    bc22_assert_zero_decision_meta_in_rows(
                        &op_rows,
                        &cmd_id_check,
                        &format!("i294_r13_actor_effect_barrier terminal ({case_index}, echo={echo_found})"),
                    );
                } else {
                    panic!("實際 Effect::HumanTx guard 下應回 CompletionUncertain");
                }
            } else {
                panic!("OpRunner 應回報 OpFinished");
            }

            release_pump_tx
                .send(())
                .expect("human pump 仍停在 queue 屏障");
            wait_tx(&h, b"echo HUMAN\n");
            h.wait_for("HumanTx report 後 transition guard 清理", |rig| {
                rig.rx.human_in_flight_for_test() == 0
            });
            assert_eq!(
                h.rx.human_submit_start_count_for_test(),
                starts_before + 1,
                "只在 writer enqueue 成功後建立 submit 歷史"
            );
            assert_eq!(
                wal_tx_bytes_since(&h, tx_count),
                format!("{command}\necho HUMAN\n").as_bytes(),
                "兩種 timeout 入口與 echo 狀態都不得送救援 TX"
            );
        }
    }
}

#[test]
fn i294_r14_timeout_decision_is_not_starved_by_queued_actor_dispatches() {
    use sw_core::uart_bridge::ActorDispatchGateEvent;

    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let command = "printf R14_STARVATION";
    h.dev
        .on_tx_reply(format!("{command}\n").as_bytes(), b"partial output\r\n");
    let (wait_started_tx, wait_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            wait_started_tx.send(()).expect("completion waiter 已開始");
        })));
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with(command, |request| request.timeout_s = 0.2);
    wait_tx(&h, format!("{command}\n").as_bytes());
    wait_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("timeout worker 已進入 completion wait");
    let evaluated = wait_for_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.contains("partial output")
    });
    assert!(evaluated.contains("partial output"), "{evaluated:?}");

    let (gate_event_tx, gate_event_rx) = crossbeam_channel::unbounded();
    h.rx
        .set_actor_dispatch_gate_hook_for_test(Some(Arc::new(move |event| {
            let _ = gate_event_tx.send(event);
        })));
    let (dispatch_entered_tx, dispatch_entered_rx) = crossbeam_channel::bounded(1);
    let (release_dispatch_tx, release_dispatch_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_dispatch_before_guard_registration_hook_for_test(Some(Arc::new(move || {
            dispatch_entered_tx
                .send(())
                .expect("actor 已進入受控的無 HumanTx dispatch");
            release_dispatch_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("釋放 actor dispatch");
        })));
    h.send_control(ControlEvent::Tick);
    dispatch_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第一個 actor dispatch 已停在 hook");
    assert_eq!(
        gate_event_rx.recv_timeout(Duration::from_secs(5)),
        Ok(ActorDispatchGateEvent::ActorEntered)
    );
    for _ in 0..32 {
        h.send_control(ControlEvent::Tick);
    }

    let (attempt_tx, attempt_rx) = crossbeam_channel::bounded(1);
    let (read_tx, read_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_timeout_rescue_attempt_hook_for_test(Some(Arc::new(move || {
            attempt_tx.send(()).expect("timeout 已開始線性化判讀");
        })));
    h.rx
        .set_timeout_rescue_read_hook_for_test(Some(Arc::new(move || {
            read_tx.send(()).expect("timeout 已完成訊號判讀");
        })));
    h.clock.advance(Duration::from_millis(201));
    attempt_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("timeout 入口已觸發");
    let decision_waiting = gate_event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("timeout waiter gate event");
    assert_eq!(
        decision_waiting,
        ActorDispatchGateEvent::DecisionWaiting,
        "timeout waiter 先登記，避免 actor 連續 dispatch 插隊"
    );
    assert!(read_rx.try_recv().is_err(), "dispatch 區段未結束前不讀 timeout 訊號");

    release_dispatch_tx
        .send(())
        .expect("actor dispatch 仍停在受控區段");
    read_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("決策只等候一次進行中的 dispatch 後完成讀取");
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_r14_timeout_decision_is_not_starved terminal");
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("partial output\n^C"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::Null, "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("CTRL_C"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), format!("{command}\n\x03").as_bytes());

    let (decision_waits, actor_waits) = h.rx.actor_dispatch_gate_waits_for_test();
    assert!(decision_waits <= 1, "decision 最多等候一次 dispatch：{decision_waits}");
    assert!(actor_waits <= 1, "actor 最多等候一次訊號讀取區段：{actor_waits}");

    let mut observed = vec![decision_waiting];
    while let Ok(event) = gate_event_rx.try_recv() {
        observed.push(event);
    }
    let waiting = observed
        .iter()
        .position(|event| *event == ActorDispatchGateEvent::DecisionWaiting)
        .expect("有 timeout waiter event");
    let exited = observed[waiting + 1..]
        .iter()
        .position(|event| *event == ActorDispatchGateEvent::ActorExited)
        .map(|index| waiting + 1 + index)
        .expect("受控 actor dispatch 已結束");
    let entered = observed[exited + 1..]
        .iter()
        .position(|event| *event == ActorDispatchGateEvent::DecisionEntered)
        .map(|index| exited + 1 + index)
        .expect("決策在線性化區段取得 gate");
    let left = observed[entered + 1..]
        .iter()
        .position(|event| *event == ActorDispatchGateEvent::DecisionExited)
        .map(|index| entered + 1 + index)
        .expect("訊號讀取完成後釋放 gate");
    assert!(
        !observed[exited + 1..entered].contains(&ActorDispatchGateEvent::ActorEntered),
        "queued actor dispatch 不得插入決策的訊號讀取區段：{observed:?}"
    );
    assert!(
        observed[left + 1..].contains(&ActorDispatchGateEvent::ActorEntered),
        "timeout 線性化完成後 actor 可繼續處理佇列"
    );
}

fn i294_r14_wait_for_actor_data(h: &ActorRig, previous: u64, what: &str) {
    let probe = h.actor_probe();
    let deadline = Instant::now() + Duration::from_secs(5);
    while probe.data_items() <= previous {
        assert!(Instant::now() < deadline, "等待 actor 處理資料事件逾時：{what}");
        std::thread::yield_now();
    }
}

#[test]
fn i294_r14_actor_guards_self_test_op_finished_human_replay() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-r14-self-test");
    h.dev.clear_replies();
    let self_test = h.request_async(SessionRequest::SelfTest {
        timeout_s: 0.5,
        strict_human_lock: false,
    });
    h.wait_for("self-test probe TX", |rig| {
        rig.wal_tx_payloads().iter().any(|payload| {
            String::from_utf8_lossy(payload).contains("__READY__")
        })
    });

    let previous = h.actor_probe().data_items();
    console.push_input(b"Q");
    i294_r14_wait_for_actor_data(&h, previous, "self-test suspend 期間的 human 輸入");
    h.clock.advance(Duration::from_secs(5));
    let _reply = self_test
        .recv_timeout(Duration::from_secs(5))
        .expect("self-test probe 應經 OpFinished 收尾");
    h.wait_for("OpFinished 回放的 human byte", |rig| wal_tx_has(rig, b"Q"));
    assert!(wal_tx_has(&h, b"Q"), "self-test 收尾應恰好送出緩衝的 human byte");
}

fn i294_r14_open_agent_lease_with_deferred_human(
    h: &ActorRig,
    console_id: &str,
) -> sw_pal::fakes::console::FakeConsoleRef {
    let console = h.attach_pty_console(console_id);
    let opened = h.request(SessionRequest::InteractiveOpen {
        owner: "agent:i294-r14".into(),
        timeout_s: 1.0,
        command: String::new(),
        allow_attached: false,
    });
    assert_eq!(opened.get("soft_preempted"), Some(&PyValue::Bool(true)), "{opened:?}");
    console
}

fn i294_r14_buffer_human_until_actor_accepts(h: &ActorRig, console: &sw_pal::fakes::console::FakeConsoleRef) {
    let previous = h.actor_probe().data_items();
    console.push_input(b"Q");
    i294_r14_wait_for_actor_data(h, previous, "agent lease 期間的 deferred human 輸入");
}

#[test]
fn i294_r14_actor_guards_interactive_open_lazy_lease_replay() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = i294_r14_open_agent_lease_with_deferred_human(&h, "i294-r14-open");
    i294_r14_buffer_human_until_actor_accepts(&h, &console);
    h.clock.advance(Duration::from_millis(900));
    let pause = h.pause_before_event("Request");
    let refresh = h.request_async(SessionRequest::InteractiveOpen {
        owner: "agent:i294-r14-next".into(),
        timeout_s: 30.0,
        command: String::new(),
        allow_attached: false,
    });
    pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("InteractiveOpen 已取出；停在 transition 前");
    h.clock.advance(Duration::from_millis(600));
    pause.resume.send(()).expect("釋放 InteractiveOpen transition");
    let _reply = refresh.recv_timeout(Duration::from_secs(5));
    h.wait_for("InteractiveOpen 惰性刷新回放的 human byte", |rig| wal_tx_has(rig, b"Q"));
    assert!(wal_tx_has(&h, b"Q"), "InteractiveOpen refresh 應送出 deferred human byte");
}

#[test]
fn i294_r14_actor_guards_submit_execute_time_lease_replay() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-r14-submit");
    let opened = h.request(SessionRequest::InteractiveOpen {
        owner: "agent:i294-r14-submit".into(),
        timeout_s: 1.0,
        command: String::new(),
        allow_attached: false,
    });
    assert_eq!(opened.get("soft_preempted"), Some(&PyValue::Bool(true)), "{opened:?}");
    i294_r14_buffer_human_until_actor_accepts(&h, &console);
    h.clock.advance(Duration::from_millis(900));

    h.dev.on_tx_reply(b"echo R14_SUBMIT\n", b"echo R14_SUBMIT\r\nR14_SUBMIT\r\nroot@t:/# ");
    let pause = h.pause_before_event("Request");
    let response = h.request_async(SessionRequest::Submit(agent_submit("echo R14_SUBMIT")));
    pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("一般 Submit 已取出；停在 transition 前");
    h.clock.advance(Duration::from_millis(600));
    pause.resume.send(()).expect("釋放 Submit transition");
    let reply = response.recv_timeout(Duration::from_secs(5)).expect("Submit 回應");
    h.wait_for("Submit execute-time lease refresh 回放的 human byte", |rig| {
        wal_tx_has(rig, b"Q")
    });
    assert!(wal_tx_has(&h, b"Q"), "一般 Submit refresh 應送出 deferred human byte");
    if let Ok(dict) = &reply {
        if let Some(cmd_id) = dict.get("cmd_id").and_then(PyValue::as_str) {
            bc22_assert_zero_decision_meta(&h, cmd_id, "i294_r14_actor_guards_submit_execute_time_lease_replay");
        }
    }
}

fn i294_r9_run_deadline_timeout_full_echo_with_human(pending_submit: bool) {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            deadline_started_tx
                .send(())
                .expect("completion waiter 已建立 operation deadline");
        })));
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf R9_DEADLINE", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf R9_DEADLINE\n");
    deadline_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("推進假時鐘前 operation deadline 已建立");
    if !pending_submit {
        h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock);
        assert!(h.rx.human_tx_state().generation > 0);
    }
    let raw = b"printf R9_DEADLINE\r\npartial output\r\n";
    let rx_revision_before = h.rx.snapshot_from(0).revision;
    let (evaluated_rx, resume_evaluation_tx) =
        pause_on_snapshot_accepted(&h.rx, move |snapshot| {
            snapshot.revision > rx_revision_before
                && snapshot.text.contains("printf R9_DEADLINE")
                && snapshot.text.contains("partial output")
        });
    let rx_before = h.rx.total_bytes();
    h.inject_rx_reader_processed(raw);
    if pending_submit {
        assert!(h.rx.wait_for_reader_bytes_for_test(
            rx_before + raw.len() as u64,
            Duration::from_secs(5),
        ));
    }
    let evaluated = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| {
            panic!(
                "evaluator 已判定本次 R9 deadline partial snapshot: window={:?}, progress={:?}",
                h.rx.snapshot_from(0).text,
                h.rx.snapshot_wait_progress_for_test()
            )
        });
    assert!(evaluated.contains("partial output"));
    if pending_submit {
        h.rx.set_tx_submit_pending_for_test(true);
    }
    h.advance(Duration::from_millis(201));
    resume_evaluation_tx
        .send(())
        .expect("釋放已判定的 R9 deadline partial snapshot");
    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r9_run_deadline_timeout terminal ({pending_submit})"));
    if pending_submit {
        h.rx.set_tx_submit_pending_for_test(false);
    }
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("printf R9_DEADLINE\npartial output"), "{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf R9_DEADLINE\n");
}

#[test]
fn i294_r9_deadline_timeout_full_echo_with_human_tx_suppresses_recovery() {
    i294_r9_run_deadline_timeout_full_echo_with_human(false);
}

#[test]
fn i294_r9_deadline_timeout_full_echo_with_pending_submit_suppresses_recovery() {
    i294_r9_run_deadline_timeout_full_echo_with_human(true);
}

fn i294_r9_assert_stale_no_echo_completion_rechecked(pending_submit: bool) {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let (enter_tx, enter_rx) = crossbeam_channel::bounded(1);
    let (release_enter_tx, release_enter_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            enter_tx.send(()).expect("等待第一次 snapshot");
            release_enter_rx.recv().expect("釋放第一次 snapshot");
        })));
    let (evaluated_tx, evaluated_rx) = crossbeam_channel::bounded(1);
    let (release_evaluated_tx, release_evaluated_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_evaluated_hook_for_test(Some(Arc::new(move |snapshot| {
            evaluated_tx
                .send(snapshot.clone())
                .expect("等待 evaluator 返回 Complete 的 snapshot");
            release_evaluated_rx
                .recv()
                .expect("釋放成功判定線性化 barrier");
        })));

    let tx_count = h.wal_tx_payloads().len();
    let initial_rx = h.rx.total_bytes();
    let id = h.submit_with("printf R9_STALE", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"printf R9_STALE\n");
    enter_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("等待器已進入 snapshot barrier");
    let prompt = b"root@t:/# ";
    let expected_end = h
        .rx
        .snapshot_len()
        .saturating_add(String::from_utf8_lossy(prompt).chars().count() as u64);
    h.dev.push_rx(prompt);
    assert!(h.rx.wait_for_reader_snapshot_for_test(
        initial_rx + prompt.len() as u64,
        expected_end,
        Duration::from_secs(5),
    ));
    release_enter_tx.send(()).expect("釋放 snapshot 建立");
    let stale = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("舊 snapshot 已由無 echo 相容路徑判定 Complete");
    assert_eq!(stale.text, "root@t:/# ");
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r9_assert_stale_no_echo pre-stale ({pending_submit})"));

    if pending_submit {
        h.rx.set_tx_submit_pending_for_test(true);
    } else {
        h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock);
        assert!(h.rx.human_tx_state().generation > 0);
    }
    h.advance(Duration::from_millis(201));
    release_evaluated_tx
        .send(())
        .expect("釋放 evaluator 與 RX 鎖之間的 barrier");

    let result = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r9_assert_stale_no_echo terminal ({pending_submit})"));
    if pending_submit {
        h.rx.set_tx_submit_pending_for_test(false);
    }
    assert_eq!(result["status"], PyValue::from("error"), "{result:?}");
    assert_eq!(result["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(true), "{result:?}");
    assert_eq!(result["recovery_action"], PyValue::from("NONE"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from(""), "逾時 stdout 必須取自重新結算的 snapshot：{result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf R9_STALE\n");
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));
}

#[test]
fn i294_r9_stale_no_echo_completion_rechecked_after_human_tx() {
    i294_r9_assert_stale_no_echo_completion_rechecked(false);
}

#[test]
fn i294_r9_stale_no_echo_completion_rechecked_after_pending_submit() {
    i294_r9_assert_stale_no_echo_completion_rechecked(true);
}

fn i294_r7_assert_long_prompt_prefix_echo(human_tx: bool) {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let tx_count = h.wal_tx_payloads().len();
    let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            deadline_started_tx
                .send(())
                .expect("completion waiter 已建立 operation deadline");
        })));
    let (matched_tx, matched_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    let matched_prompt = format!("root@t:/{}# ", "e".repeat(2_000));
    h.rx
        .set_snapshot_wait_match_hook_for_test(Some(Arc::new(move |snapshot| {
            if snapshot.text.contains("echo x") && snapshot.text.contains(&matched_prompt) {
                matched_tx
                    .send(snapshot.clone())
                    .expect("R7 測試等待長 prompt 本次命令的完成 snapshot");
                resume_rx
                    .recv()
                    .expect("R7 測試釋放長 prompt 完成判定");
            }
        })));
    let id = h.submit_with("echo x", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"echo x\n");
    deadline_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("推進假時鐘前 operation deadline 已建立");

    if human_tx {
        h.rx.record_human_tx_for_test(b"echo HUMAN\n", &*h.clock);
        h.inject_rx_reader_processed(b"echo HUMAN\r\nHUMAN\r\nroot@t:/# ");
    }

    let changed_prompt = format!("root@t:/{}# ", "e".repeat(2_000));
    let raw = format!("\r\n{changed_prompt}echo x\r\nx\r\n{changed_prompt}");
    h.inject_rx_processed(raw.as_bytes());
    let accepted = matched_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("R7 evaluator 應先接受本次 long prompt completion snapshot");
    assert!(accepted.text.contains("echo x"), "{accepted:?}");
    assert!(accepted.text.ends_with(&changed_prompt), "{accepted:?}");
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r7_assert_long_prompt pre-commit (human={human_tx})"));
    h.advance(Duration::from_millis(200));
    resume_tx
        .send(())
        .expect("R7 測試應釋放已接受的完成 snapshot");

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::mutual_echo_proven()),
        &["echo x", changed_prompt.as_str()],
        &format!("i294_r7_assert_long_prompt terminal (human={human_tx})"),
    );
    h.rx.set_snapshot_wait_match_hook_for_test(None);
    assert_eq!(result["status"], PyValue::from("done"), "human_tx={human_tx}: {result:?}");
    assert_eq!(result["stdout"], PyValue::from("x"), "human_tx={human_tx}: {result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "human_tx={human_tx}: {result:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo x\n".to_vec(), "不得額外 TX 或重送");
}

#[test]
fn i294_r7_long_prompt_prefix_echo_completes_without_human_tx() {
    i294_r7_assert_long_prompt_prefix_echo(false);
}

#[test]
fn i294_r7_long_prompt_prefix_echo_completes_with_human_tx() {
    i294_r7_assert_long_prompt_prefix_echo(true);
}

#[test]
fn i294_completion_before_deadline_still_completes() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let (checks, _) = h.rx.snapshot_wait_progress_for_test();
    let id = h.submit_with("echo ON_TIME", |request| request.timeout_s = 0.2);
    wait_tx(&h, b"echo ON_TIME\n");
    assert!(h.rx.wait_for_snapshot_wait_progress_for_test(
        checks,
        h.rx.snapshot_len(),
        Duration::from_secs(5),
    ));
    h.inject_rx_processed(b"echo ON_TIME\r\nON_TIME\r\nroot@t:/# ");

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["echo ON_TIME", "ON_TIME", "root@t:/# "],
        "i294_completion_before_deadline terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"), "{result:?}");
    assert_eq!(result["stdout"], PyValue::from("ON_TIME"), "{result:?}");
    assert_eq!(result["partial"], PyValue::Bool(false), "{result:?}");
}

#[test]
fn i294_deferred_human_prompt_between_queued_commands_does_not_complete_next() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-deferred-order");
    let tx_count = h.wal_tx_payloads().len();

    // A 以 producer marker 收尾，不在 B 的命令邊界前留下 shell prompt；
    // 讓延後 human line 的 RX prompt 明確落在 B TX 之後，驗證該 human TX 證據。
    let first = h.submit_with("echo FIRST", |r| {
        r.completion_regex = Some("(?m)^FIRST\\r?$".into())
    });
    wait_tx(&h, b"echo FIRST\n");
    let second = h.submit_ok("echo SECOND");
    console.push_input(b"echo HUMAN\n");
    assert_eq!(h.command_get(&first)["status"], PyValue::from("running"));

    h.inject_rx_reader_processed(b"echo FIRST\r\nFIRST\r\n");
    let first_result = h.wait_done(&first);
    assert_eq!(first_result["stdout"], PyValue::from("FIRST"));
    bc22_assert_zero_decision_meta(&h, &first, "i294_deferred_human first completion_regex");
    wait_tx(&h, b"echo HUMAN\n");

    wait_tx(&h, b"echo SECOND\n");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo FIRST\necho HUMAN\necho SECOND\n".to_vec(),
        "A 完成後 human TX 與命令 B TX 的邊界都已建立"
    );
    h.inject_rx_processed(b"echo HUMAN\r\nHUMAN\r\nroot@t:/# ");
    h.inject_rx_processed(b"root@t:/# ");
    assert_eq!(
        h.command_get(&second)["status"],
        PyValue::from("running"),
        "deferred human 的 prompt 在第二筆 command echo 前不得完成"
    );
    bc22_assert_zero_decision_meta(&h, &second, "i294_deferred_human second running");

    h.inject_rx_processed(b"echo SECOND\r\nSECOND\r\nroot@t:/# ");
    let second_result = h.wait_done(&second);
    bc22_assert_cmd_decision_meta(
        &h,
        &second,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["echo SECOND", "SECOND", "root@t:/# "],
        "i294_deferred_human second terminal",
    );
    assert_eq!(second_result["status"], PyValue::from("done"));
    assert_eq!(second_result["stdout"], PyValue::from("SECOND"));
    assert_eq!(second_result["partial"], PyValue::Bool(false));
    assert_eq!(second_result["error_code"], PyValue::Null, "{second_result:?}");
    assert_eq!(second_result["recovery_action"], PyValue::Null, "{second_result:?}");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo FIRST\necho HUMAN\necho SECOND\n".to_vec(),
        "deferred 回放與兩筆 agent 命令依既有仲裁送出，不增加 TX"
    );
}

#[test]
fn i294_background_uses_command_echo_boundary() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-background-human");
    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");
    h.inject_rx(b"echo HUMAN\r\nHUMAN\r\n");

    let id = h.submit_with("echo BACKGROUND", |r| r.mode = "background".into());
    wait_tx(&h, b"echo BACKGROUND\n");
    h.inject_rx(b"root@t:/# ");
    let before_echo = h.command_get(&id);
    assert_eq!(
        before_echo["status"],
        PyValue::from("running"),
        "背景命令同樣不得由命令前的 prompt 完成：{before_echo:?}"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i294_background_uses_command_echo running");

    h.inject_rx(b"echo BACKGROUND\r\nBACKGROUND\r\nroot@t:/# ");
    let rec = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["root@t:/# ", "echo BACKGROUND", "BACKGROUND"],
        "i294_background_uses_command_echo terminal",
    );
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["execution_mode"], PyValue::from("background"));
    assert_eq!(rec["stdout"], PyValue::from("BACKGROUND"), "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
    assert_eq!(rec["error_code"], PyValue::Null, "{rec:?}");
    assert_eq!(rec["recovery_action"], PyValue::Null, "{rec:?}");
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 200,
    });
    assert_eq!(tail["status"], PyValue::from("active"));
    let PyValue::List(chunks) = tail["chunks"].clone() else {
        panic!("capture 應為 list")
    };
    let joined: String = chunks.iter().filter_map(PyValue::as_str).collect();
    assert_eq!(joined, "root@t:/# echo BACKGROUND\nBACKGROUND\nroot@t:/# ");
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo HUMAN\necho BACKGROUND\n".to_vec(),
        "背景完成判定不增加 TX"
    );
}

#[test]
fn i294_no_echo_without_pending_human_tx_uses_tail_prompt() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("printf x", |r| r.timeout_s = 0.2);
    wait_tx(&h, b"printf x\n");
    h.inject_rx(b"x\r\nroot@t:/# ");

    let rec = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["printf x", "root@t:/# "],
        "i294_no_echo_without_pending_human terminal",
    );
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["stdout"], PyValue::from("x"));
    assert_eq!(rec["partial"], PyValue::Bool(false));
    assert_eq!(rec["error_code"], PyValue::Null, "{rec:?}");
    assert_eq!(rec["recovery_action"], PyValue::Null, "{rec:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf x\n".to_vec());
}

#[test]
fn i294_prompt_before_command_tx_is_outside_no_echo_window() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let tx_count = h.wal_tx_payloads().len();
    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);

    let id = h.submit_with("printf x", |r| r.timeout_s = 0.2);
    assert!(h.dev.wait_paused(Duration::from_secs(2)), "命令應停在 OS submit 前");
    h.inject_rx_reader_processed(b"root@t:/# ");
    h.dev.release_pause();
    wait_tx(&h, b"printf x\n");
    assert_eq!(
        h.command_get(&id)["status"],
        PyValue::from("running"),
        "command TX 前到達的舊 prompt 不得觸發無 echo 降階"
    );
    bc22_assert_zero_decision_meta(&h, &id, "i294_prompt_before_command_tx running");

    h.inject_rx(b"x\r\nroot@t:/# ");
    let rec = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["printf x", "root@t:/# "],
        "i294_prompt_before_command_tx terminal",
    );
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["stdout"], PyValue::from("x"));
    assert_eq!(rec["partial"], PyValue::Bool(false));
    assert_eq!(rec["error_code"], PyValue::Null, "{rec:?}");
    assert_eq!(rec["recovery_action"], PyValue::Null, "{rec:?}");
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"printf x\n".to_vec());
}

#[test]
fn i294_no_echo_with_pending_human_tx_returns_partial_without_recovery_tx() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-no-echo-human");
    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");

    let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            deadline_started_tx
                .send(())
                .expect("completion waiter 已建立 operation deadline");
        })));
    let id = h.submit_with("printf x", |r| r.timeout_s = 0.2);
    wait_tx(&h, b"printf x\n");
    deadline_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("推進假時鐘前 operation deadline 已建立");
    h.inject_rx(b"root@t:/# ");
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "i294_no_echo_with_pending_human running");
    let evaluated = wait_for_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.ends_with("root@t:/# ")
    });
    assert!(evaluated.ends_with("root@t:/# "), "{evaluated:?}");

    h.advance(Duration::from_millis(200));
    let rec = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_no_echo_with_pending_human terminal");
    assert_eq!(rec["status"], PyValue::from("error"));
    assert_eq!(rec["stdout"], PyValue::from(""), "{rec:?}");
    assert_eq!(rec["error_code"], PyValue::from("PROMPT_TIMEOUT"));
    assert_eq!(rec["partial"], PyValue::Bool(true));
    assert_eq!(rec["recovery_action"], PyValue::from("NONE"));
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));
    assert!(
        !h.wal_tx_payloads().iter().any(|payload| payload == b"\x03" || payload == b"\x04"),
        "歧義結算不得送救援鍵"
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo HUMAN\nprintf x\n".to_vec(),
        "無 echo 歧義不額外送救援鍵或重送"
    );
}

#[test]
fn i294_raw_half_line_does_not_anchor_agent_echo() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-half-line");
    let tx_count = h.wal_tx_payloads().len();
    console.push_input(b"e");
    wait_tx(&h, b"e");

    let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            deadline_started_tx
                .send(())
                .expect("completion waiter 已建立 operation deadline");
        })));
    let id = h.submit_with("cho AGENT", |r| r.timeout_s = 0.2);
    wait_tx(&h, b"cho AGENT\n");
    deadline_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("推進假時鐘前 operation deadline 已建立");
    h.inject_rx(b"root@t:/# echo AGENT\r\nAGENT\r\nroot@t:/# ");
    let evaluated = wait_for_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.contains("echo AGENT") && snapshot.text.ends_with("root@t:/# ")
    });
    assert!(evaluated.contains("echo AGENT") && evaluated.ends_with("root@t:/# "), "{evaluated:?}");
    h.advance(Duration::from_millis(200));

    let rec = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_raw_half_line_does_not_anchor terminal");
    assert_eq!(rec["status"], PyValue::from("error"));
    assert_eq!(rec["error_code"], PyValue::from("PROMPT_TIMEOUT"));
    assert_eq!(rec["partial"], PyValue::Bool(true));
    assert!(rec["stdout"].as_str().is_some_and(|stdout| stdout.contains("AGENT")));
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));
    assert!(
        !h.wal_tx_payloads().iter().any(|payload| payload == b"\x03" || payload == b"\x04"),
        "歧義結算不得送救援鍵"
    );
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo AGENT\n".to_vec(),
        "half-line 歧義不額外送救援鍵或重送"
    );
}

#[test]
fn i294_raw_half_line_does_not_poison_next_agent_echo() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-half-line-next");
    console.push_input(b"e");
    wait_tx(&h, b"e");

    let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            deadline_started_tx
                .send(())
                .expect("completion waiter 已建立 operation deadline");
        })));
    let first = h.submit_with("cho AGENT", |r| r.timeout_s = 0.2);
    wait_tx(&h, b"cho AGENT\n");
    deadline_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("推進假時鐘前 operation deadline 已建立");
    h.inject_rx(b"root@t:/# echo AGENT\r\nAGENT\r\nroot@t:/# ");
    let evaluated = wait_for_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.contains("echo AGENT") && snapshot.text.ends_with("root@t:/# ")
    });
    assert!(evaluated.contains("echo AGENT") && evaluated.ends_with("root@t:/# "), "{evaluated:?}");
    h.advance(Duration::from_millis(200));
    let first_result = h.wait_done(&first);
    assert_eq!(first_result["partial"], PyValue::Bool(true));
    bc22_assert_zero_decision_meta(&h, &first, "i294_raw_half_line_does_not_poison first terminal");

    let second = h.submit_ok("echo NEXT");
    wait_tx(&h, b"echo NEXT\n");
    h.inject_rx(b"echo NEXT\r\nNEXT\r\nroot@t:/# ");
    let second_result = h.wait_done(&second);
    bc22_assert_cmd_decision_meta(
        &h,
        &second,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["echo NEXT", "NEXT", "root@t:/# "],
        "i294_raw_half_line_does_not_poison second terminal",
    );
    assert_eq!(second_result["status"], PyValue::from("done"));
    assert_eq!(second_result["stdout"], PyValue::from("NEXT"));
    assert_eq!(second_result["partial"], PyValue::Bool(false));
}

fn bc22_daily_row_053_exact_outcomes() {
    for include_next_echo in [false, true] {
        let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
        let console = h.attach_pty_console("bc22-daily-raw-half-line");
        let tx_count = h.wal_tx_payloads().len();
        console.push_input(b"e");
        wait_tx(&h, b"e");

        let (deadline_started_tx, deadline_started_rx) = crossbeam_channel::bounded(1);
        h.rx
            .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
                deadline_started_tx
                    .send(())
                    .expect("BC-22 row 53 completion deadline 已建立");
            })));
        let first = h.submit_with("cho AGENT", |request| request.timeout_s = 0.2);
        wait_tx(&h, b"cho AGENT\n");
        deadline_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("推進 FakeClock 前 row 53 deadline 已建立");
        h.inject_rx_reader_processed(b"root@t:/# echo AGENT\r\nAGENT\r\nroot@t:/# ");
        let evaluated = wait_for_snapshot_accepted(&h.rx, |snapshot| {
            snapshot.text.contains("echo AGENT") && snapshot.text.ends_with("root@t:/# ")
        });
        assert!(evaluated.contains("echo AGENT") && evaluated.ends_with("root@t:/# "));
        assert_eq!(h.command_get(&first)["status"], PyValue::from("running"));
        bc22_assert_zero_decision_meta(&h, &first, &format!("row 053 first running (next={include_next_echo})"));
        h.advance(Duration::from_millis(200));

        let first_result = h.wait_done(&first);
        bc22_assert_zero_decision_meta(&h, &first, &format!("row 053 first terminal (next={include_next_echo})"));
        assert_eq!(first_result["status"], PyValue::from("error"), "{first_result:?}");
        assert_eq!(
            first_result["stdout"],
            PyValue::from("root@t:/# echo AGENT\nAGENT"),
            "{first_result:?}"
        );
        assert_eq!(first_result["partial"], PyValue::Bool(true), "{first_result:?}");
        assert_eq!(
            first_result["error_code"],
            PyValue::from("PROMPT_TIMEOUT"),
            "{first_result:?}"
        );
        assert_eq!(first_result["recovery_action"], PyValue::from("NONE"), "{first_result:?}");
        assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo AGENT\n");
        assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
        assert_eq!(state_of(&h), "READY");

        if include_next_echo {
            let second = h.submit_ok("echo NEXT");
            wait_tx(&h, b"echo NEXT\n");
            h.inject_rx_reader_processed(b"echo NEXT\r\nNEXT\r\nroot@t:/# ");
            let second_result = h.wait_done(&second);
            bc22_assert_cmd_decision_meta(
                &h,
                &second,
                Some(Bc22ExpectedMeta::exact_literal_proven()),
                &["echo NEXT", "NEXT", "root@t:/# "],
                "row 053 second terminal",
            );
            assert_eq!(second_result["status"], PyValue::from("done"), "{second_result:?}");
            assert_eq!(second_result["stdout"], PyValue::from("NEXT"), "{second_result:?}");
            assert_eq!(second_result["partial"], PyValue::Bool(false), "{second_result:?}");
            assert_eq!(second_result["error_code"], PyValue::Null, "{second_result:?}");
            assert_eq!(second_result["recovery_action"], PyValue::Null, "{second_result:?}");
            assert_eq!(wal_tx_bytes_since(&h, tx_count), b"echo AGENT\necho NEXT\n");
            assert_eq!(h.rx.prompt_evidence_literal_for_test().as_deref(), Some("root@t:/# "));
            assert_eq!(state_of(&h), "READY");
        }
    }
}

#[test]
fn i294_fragmented_wrapped_echo_waits_for_complete_command() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-wrapped-echo-human");
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");
    let tx_count = h.wal_tx_payloads().len();
    let command = format!("echo {} {}", "x".repeat(50), "y".repeat(40));
    let id = h.submit_ok(&command);
    let tx = format!("{command}\n");
    wait_tx(&h, tx.as_bytes());

    let incomplete = format!(
        "noiseX\x08\r\nroot@t:/# {}\x1b[31m\r\r\n\x1b[0mroot@t:/# ",
        &command[..65]
    );
    // 第一段只有折行命令前綴，後面刻意有舊 prompt。human TX 使無 echo 降階保持歧義；
    // 若把折行前綴誤認為完整 echo，這個 prompt 會讓命令提早 done，下面 running 斷言會失敗。
    h.inject_rx_processed(incomplete.as_bytes());
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "i294_fragmented_wrapped_echo incomplete running");

    let first = format!(
        "\r\nroot@t:/# {}\x1b[31m\r\r\n\x1b[0m",
        &command[..65]
    );
    h.inject_rx_processed(first.as_bytes());
    assert_eq!(h.command_get(&id)["status"], PyValue::from("running"));
    bc22_assert_zero_decision_meta(&h, &id, "i294_fragmented_wrapped_echo first running");

    let tail = format!("{}\r\nWRAPPED\r\nroot@t:/# ", &command[65..]);
    h.inject_rx_processed(tail.as_bytes());
    let rec = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["WRAPPED", "root@t:/# "],
        "i294_fragmented_wrapped_echo terminal",
    );
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["stdout"], PyValue::from("WRAPPED"));
    assert_eq!(rec["partial"], PyValue::Bool(false));
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        tx.as_bytes().to_vec(),
        "折行 echo 判定不重送命令"
    );
}

#[test]
fn i294_busybox_wrap_after_command_space_keeps_actor_completion_anchored() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-wrap-command-space");
    console.push_input(b"echo HUMAN\n");
    wait_tx(&h, b"echo HUMAN\n");

    let command = format!("echo {} {}", "x".repeat(40), "y".repeat(40));
    let cut = 5 + 40 + 1;
    let command_prefix = command[..cut].to_owned();
    let command_suffix = command[cut..].to_owned();
    let tx_count = h.wal_tx_payloads().len();
    let (completion_matched_tx, completion_matched_rx) = crossbeam_channel::bounded(1);
    let rx_watermark_before = h.rx.snapshot_from(0).watermark.1;
    h.rx
        .set_snapshot_wait_match_hook_for_test(Some(Arc::new(move |snapshot| {
            if snapshot.watermark.1 > rx_watermark_before
                && snapshot.text.contains(&command_prefix)
                && snapshot.text.contains(&command_suffix)
                && snapshot.text.contains("OUT")
                && snapshot.text.ends_with("root@t:/# ")
            {
                completion_matched_tx
                    .send(snapshot.text.clone())
                    .expect("completion evaluator 已判定本次命令的 echo、stdout 與 prompt");
            }
        })));
    let id = h.submit_with(&command, |r| r.timeout_s = 0.2);
    wait_tx(&h, format!("{command}\n").as_bytes());
    let raw = format!(
        "{}\r\r\n{}\r\nOUT\r\nroot@t:/# ",
        &command[..cut],
        &command[cut..]
    );
    h.inject_rx_processed(raw.as_bytes());
    let matched = completion_matched_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| {
            panic!(
                "operation deadline 已建立，且完成判定先於假時鐘推進: window={:?}, progress={:?}",
                h.rx.snapshot_from(0).text,
                h.rx.snapshot_wait_progress_for_test()
            )
        });
    assert!(
        matched.contains(&command[..cut])
            && matched.contains(&command[cut..])
            && matched.contains("OUT")
            && matched.ends_with("root@t:/# ")
    );
    h.advance(Duration::from_millis(200));
    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["OUT", "root@t:/# "],
        "i294_busybox_wrap_after_command_space terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["stdout"], PyValue::from("OUT"));
    assert_eq!(result["partial"], PyValue::Bool(false));
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        format!("{command}\n").as_bytes(),
        "折行 echo 不增加或重送 TX"
    );
}

#[test]
fn i294_documented_repeated_echo_compatibility_drops_command_equal_stdout_line() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let tx_count = h.wal_tx_payloads().len();
    let command = "cat /tmp/job";
    let id = h.submit_ok(command);
    wait_tx(&h, b"cat /tmp/job\n");

    h.inject_rx_processed(
        b"cat /tmp/job\r\ncat /tmp/job\r\nnext\r\nroot@t:/# ",
    );

    let result = h.wait_done(&id);
    bc22_assert_cmd_decision_meta(
        &h,
        &id,
        Some(Bc22ExpectedMeta::exact_literal_proven()),
        &["cat /tmp/job", "next", "root@t:/# "],
        "i294_documented_repeated_echo terminal",
    );
    assert_eq!(result["status"], PyValue::from("done"));
    assert_eq!(result["stdout"], PyValue::from("next"));
    assert_eq!(result["partial"], PyValue::Bool(false));
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"cat /tmp/job\n".to_vec(),
        "文件化的重複 echo 相容處理不增加或重送 TX"
    );
}

#[test]
fn timeout_sends_ctrl_c_then_recovers_and_flushes_queue() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let tx_count = h.wal_tx_payloads().len();
    let slow = h.submit_with("sleep 20", |r| r.timeout_s = 1.0);
    let queued = h.submit_ok("echo later");
    wait_tx(&h, b"sleep 20\n");
    advance_until(&h, Duration::from_millis(100), "救援完成", |h| {
        is_done(h, &slow)
    });
    let rec = h.wait_done(&slow);
    assert_eq!(
        (
            rec["status"].clone(),
            rec["error_code"].clone(),
            rec["recovery_action"].clone()
        ),
        (
            PyValue::from("done"),
            PyValue::Null,
            PyValue::from("CTRL_C")
        )
    ); // 命令紀錄沿用基線成功終態；recovery code 保存在結果 capture。
    assert_eq!(rec["partial"], PyValue::Bool(true));
    let recovered = h.request(SessionRequest::ResultTail {
        cmd_id: slow,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(recovered["ok"], PyValue::Bool(true), "{recovered:?}");
    assert_eq!(
        recovered["error_code"],
        PyValue::from("PROMPT_TIMEOUT_RECOVERED"),
        "救援成功的錯誤碼必須與基線相同：{recovered:?}"
    );
    let tx: Vec<u8> = h
        .wal_tx_payloads()
        .into_iter()
        .skip(tx_count)
        .flatten()
        .collect();
    assert_eq!(tx, b"sleep 20\n\x03".to_vec(), "TX 序列為原命令再加成功救援的 Ctrl-C");
    println!(
        "i294-r8b baseline tuple: status={:?}, error_code={:?}, partial={:?}, recovery_action={:?}, tx={tx:?}",
        rec["status"], recovered["error_code"], rec["partial"], rec["recovery_action"]
    );
    assert_eq!(
        h.command_get(&queued)["error_code"],
        PyValue::from("FLUSHED_BY_RECOVERY")
    );
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));
    assert!(h.wal_tx_payloads().contains(&b"\x03".to_vec()));
    assert!(
        !h.wal_tx_payloads().contains(&b"\x04".to_vec()),
        "CTRL_C 成功後不得送 CTRL_D"
    );
}

// ---------------------------------------------------------------------------
// WP6-1 第 3 項（G7b，OD-74、rulings s2 D5）：OpRunner 逾時分流的可信判定
// ---------------------------------------------------------------------------
//
// Python `origin/main:sw_core/session_manager.py:6988-7012`（`_recover_after_failure`）：`human = trusted_human`
// 成立即 open-or-refresh human lease（`owner=source`）並回 `PROMOTE_HUMAN_INTERACTIVE`，不送 CTRL_C／CTRL_D；
// 否則才進 passthrough 判定與救援鍵迴圈（`:7014` 起）。RPC 的 `trusted_human` 依原始 source 判定：bare `human`
// （及 `human:`）→ true 並正規化為 `human:cli`；明寫 `human:<x>`（含 `human:cli`）、其他前綴 → false（OD-74）。
// line editor 的 `HumanConsole` 一律可信，與旗標取 OR（D5，`SubmitReq::is_trusted_human()`）。

/// 裝置對救援鍵的應答：CTRL_C 即回 prompt，或只有 CTRL_D 回 prompt（證明兩階段救援仍在）。
#[derive(Clone, Copy, Debug)]
enum Wp61KeyReply {
    CtrlC,
    CtrlDOnly,
}

/// 逾時後的預期結局。
#[derive(Clone, Copy, Debug)]
enum Wp61Expect {
    /// 升格 interactive lease，lease owner 為指定字串，零救援鍵。
    Promote { owner: &'static str },
    /// agent 救援：以指定鍵回 prompt。
    Rescue { key: &'static str },
}

struct Wp61Case {
    label: &'static str,
    source: &'static str,
    trusted_human: bool,
    origin: sw_core::arbiter::SubmitOrigin,
    reply: Wp61KeyReply,
    expect: Wp61Expect,
}

/// 單一情境（獨立 rig）：送出不會回 prompt 的命令，推進到逾時結算，斷言 UART／WAL TX、紀錄終態、
/// `recovery_action` 與 lease owner。
fn wp61_runner_timeout_case(c: &Wp61Case) {
    let label = c.label;
    let two_key_profile;
    let profile = match c.reply {
        Wp61KeyReply::CtrlC => SHELL_PROFILE,
        Wp61KeyReply::CtrlDOnly => {
            two_key_profile = shell_profile_with_two_recovery_keys();
            two_key_profile.as_str()
        }
    };
    let h = ActorRig::new(profile).ready();
    match c.reply {
        Wp61KeyReply::CtrlC => h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# "),
        Wp61KeyReply::CtrlDOnly => h.dev.on_tx_reply(b"\x04", b"\r\nroot@t:/# "),
    }
    let uart_from = h.dev.tx_len();
    let wal_from = tx_rows(&h).len();
    let id = h.submit_with("sleep 20", |r| {
        r.timeout_s = 1.0;
        r.source = c.source.into();
        r.trusted_human = c.trusted_human;
        r.origin = c.origin.clone();
    });
    wait_tx(&h, b"sleep 20\n");
    advance_until(&h, Duration::from_millis(100), "逾時結算", |h| {
        is_done(h, &id)
    });
    let rec = h.wait_done(&id);
    let uart = h.dev.tx_since(uart_from);
    let wal: Vec<(String, Vec<u8>)> = tx_rows(&h)
        .into_iter()
        .skip(wal_from)
        .map(|r| {
            let source = r
                .get("source")
                .and_then(PyValue::as_str)
                .unwrap_or("")
                .to_string();
            (source, b64(&r))
        })
        .collect();
    let wal_payloads: Vec<Vec<u8>> = wal.iter().map(|(_, p)| p.clone()).collect();
    assert_eq!(
        rec["source"],
        PyValue::from(c.source),
        "{label}：紀錄 source：{rec:?}"
    );
    if matches!(c.expect, Wp61Expect::Rescue { .. }) {
        assert_eq!(
            rec["error_code"],
            PyValue::Null,
            "{label}：成功救援的命令紀錄沿用基線不記 error_code：{rec:?}"
        );
    }
    assert_eq!(rec["partial"], PyValue::Bool(true), "{label}：{rec:?}");
    assert_eq!(
        state_of(&h),
        "READY",
        "{label}：逾時結算後維持 READY：{rec:?}"
    );
    match c.expect {
        Wp61Expect::Promote { owner } => {
            assert_eq!(
                rec["error_code"],
                PyValue::Null,
                "{label}：trusted human 升格仍為成功結算：{rec:?}"
            );
            assert_eq!(
                uart, b"sleep 20\n",
                "{label}：UART TX 只有命令本身，零 CTRL_C／CTRL_D"
            );
            assert_eq!(
                wal_payloads,
                vec![b"sleep 20\n".to_vec()],
                "{label}：WAL TX 只有命令本身，零 CTRL_C／CTRL_D：{wal:?}"
            );
            assert_eq!(
                rec["status"],
                PyValue::from("interactive"),
                "{label}：{rec:?}"
            );
            assert_eq!(
                rec["execution_mode"],
                PyValue::from("interactive"),
                "{label}：{rec:?}"
            );
            assert_eq!(
                rec["recovery_action"],
                PyValue::from("PROMOTE_HUMAN_INTERACTIVE"),
                "{label}：{rec:?}"
            );
            assert_eq!(rec["stdout"], PyValue::from(""), "{label}：{rec:?}");
            let iid = h.get_state()["interactive_session_id"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| panic!("{label}：升格後應持有 interactive lease：{rec:?}"));
            assert_eq!(
                rec["interactive_session_id"],
                PyValue::from(iid.clone()),
                "{label}：紀錄指向本次升格的 lease"
            );
            let status = h.request(SessionRequest::InteractiveStatus {
                interactive_id: iid,
                screen_chars: 0,
            });
            assert_eq!(status["ok"], PyValue::Bool(true), "{label}：{status:?}");
            assert_eq!(
                status["owner"],
                PyValue::from(owner),
                "{label}：lease owner（Python `owner=source`）"
            );
        }
        Wp61Expect::Rescue { key } => {
            let mut expected = b"sleep 20\n".to_vec();
            let mut expected_wal = vec![(c.source.to_string(), b"sleep 20\n".to_vec())];
            expected.push(0x03);
            expected_wal.push(("system:recover".to_string(), b"\x03".to_vec()));
            if key == "CTRL_D" {
                expected.push(0x04);
                expected_wal.push(("system:recover".to_string(), b"\x04".to_vec()));
            }
            assert_eq!(
                uart, expected,
                "{label}：UART TX 依序為命令、救援鍵（{key}）"
            );
            assert_eq!(
                wal, expected_wal,
                "{label}：WAL TX 依序為命令、system:recover 救援鍵（{key}）"
            );
            assert_eq!(rec["status"], PyValue::from("done"), "{label}：{rec:?}");
            assert_eq!(
                rec["execution_mode"],
                PyValue::from("line"),
                "{label}：{rec:?}"
            );
            assert_eq!(
                rec["recovery_action"],
                PyValue::from(key),
                "{label}：{rec:?}"
            );
            assert!(
                rec.get("interactive_session_id")
                    .is_none_or(PyValue::is_null),
                "{label}：agent 救援不開 lease：{rec:?}"
            );
            assert_eq!(
                h.get_state()["interactive_session_id"],
                PyValue::Null,
                "{label}：agent 救援後無 lease"
            );
        }
    }
}

#[test]
fn wp61_runner_timeout_trust_matrix() {
    use sw_core::arbiter::SubmitOrigin;
    let cases = [
        // OD-74：RPC bare `human` 經 service 正規化後的形狀（`trusted_human=true`、`source=human:cli`）。
        Wp61Case {
            label: "RPC trusted human:cli",
            source: "human:cli",
            trusted_human: true,
            origin: SubmitOrigin::Rpc,
            reply: Wp61KeyReply::CtrlC,
            expect: Wp61Expect::Promote { owner: "human:cli" },
        },
        // OD-74：明寫 `human:cli`／`human:<x>` 與其他前綴一律比照 agent。
        Wp61Case {
            label: "RPC untrusted human:cli",
            source: "human:cli",
            trusted_human: false,
            origin: SubmitOrigin::Rpc,
            reply: Wp61KeyReply::CtrlC,
            expect: Wp61Expect::Rescue { key: "CTRL_C" },
        },
        Wp61Case {
            label: "RPC untrusted human:x",
            source: "human:x",
            trusted_human: false,
            origin: SubmitOrigin::Rpc,
            reply: Wp61KeyReply::CtrlC,
            expect: Wp61Expect::Rescue { key: "CTRL_C" },
        },
        Wp61Case {
            label: "RPC untrusted codex",
            source: "codex",
            trusted_human: false,
            origin: SubmitOrigin::Rpc,
            reply: Wp61KeyReply::CtrlC,
            expect: Wp61Expect::Rescue { key: "CTRL_C" },
        },
        // 兩階段救援：CTRL_C 無回應 → CTRL_D 回 prompt（`:7030` 起的鍵序不變）。
        Wp61Case {
            label: "RPC untrusted human:x CTRL_D",
            source: "human:x",
            trusted_human: false,
            origin: SubmitOrigin::Rpc,
            reply: Wp61KeyReply::CtrlDOnly,
            expect: Wp61Expect::Rescue { key: "CTRL_D" },
        },
        // D5：line editor 的 `HumanConsole` 即使 `trusted_human=false` 仍可信（OR），owner 為 `human:<client_id>`。
        Wp61Case {
            label: "HumanConsole untrusted flag",
            source: "human:c1",
            trusted_human: false,
            origin: SubmitOrigin::HumanConsole {
                client_id: "c1".into(),
            },
            reply: Wp61KeyReply::CtrlC,
            expect: Wp61Expect::Promote { owner: "human:c1" },
        },
    ];
    let failed: Vec<&str> = cases
        .iter()
        .filter(|c| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wp61_runner_timeout_case(c)))
                .is_err()
        })
        .map(|c| c.label)
        .collect();
    assert!(failed.is_empty(), "失敗情境：{failed:?}");
}

#[test]
fn submit_during_agent_lease_is_rejected_at_execute_time() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let open = h.request(SessionRequest::InteractiveOpen {
        owner: "agent:f4".into(),
        timeout_s: 20.0,
        command: String::new(),
        allow_attached: false,
    });
    let iid = open["interactive_id"].as_str().unwrap().to_string();
    let id = h.submit_ok("echo during_lease");
    let rec = h.wait_done(&id);
    assert_eq!(rec["error_code"], PyValue::from("SESSION_INTERACTIVE_BUSY")); // f4-interactive-line-cmd-defined 合法終態 (a)
    assert!(
        !wal_tx_has(&h, b"echo during_lease\n"),
        "execute-time 拒絕零 TX"
    );
    let close = h.request(SessionRequest::InteractiveClose {
        interactive_id: iid,
    });
    assert_eq!(close["ok"], PyValue::Bool(true));
}

// ---------------------------------------------------------------------------
// command_exec.rs 表列
// ---------------------------------------------------------------------------

#[test]
fn silence_breaks_wait_loop() {
    // timeout 60 → silence_limit = min(60, 30) = 30 s；30 s 內完全無 RX 即停止等待、進救援。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let id = h.submit_with("sleep 99", |r| r.timeout_s = 60.0);
    wait_tx(&h, b"sleep 99\n");
    std::thread::sleep(Duration::from_millis(150)); // 讓 OpRunner 進入等待迴圈（期限以 FakeClock 起算）
    let start = h.clock.elapsed();
    // 29 s 內不得救援（timeout 60 s 尚未到，但 silence 30 s 未滿）。
    h.clock.advance(Duration::from_secs(29));
    h.send_control(ControlEvent::Tick);
    std::thread::sleep(Duration::from_millis(150));
    assert!(!wal_tx_has(&h, b"\x03"), "靜默未滿 30 s 不得救援");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !wal_tx_has(&h, b"\x03") {
        assert!(Instant::now() < deadline, "未送出 CTRL_C");
        h.clock.advance(Duration::from_millis(250));
        std::thread::sleep(Duration::from_millis(80));
    }
    let waited = (h.clock.elapsed() - start).as_secs_f64();
    assert!(
        (30.0..31.0).contains(&waited),
        "應於靜默 30 s 後救援（而非 timeout 60 s），實際 {waited}"
    );
    let rec = h.wait_done(&id);
    assert_eq!(rec["recovery_action"], PyValue::from("CTRL_C"));
}

#[test]
fn rx_keeps_waiting_until_timeout() {
    // 有持續 RX 但無 prompt → 等到 max(timeout_s, expected_duration_s) 才救援。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let id = h.submit_with("make", |r| {
        r.timeout_s = 2.0;
        r.expected_duration_s = Some(6.0);
    });
    wait_tx(&h, b"make\n");
    let start = h.clock.elapsed();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !wal_tx_has(&h, b"\x03") {
        assert!(Instant::now() < deadline, "未送出 CTRL_C");
        h.inject_rx(b"building...\r\n");
        h.clock.advance(Duration::from_millis(500));
        h.send_control(ControlEvent::Tick);
        std::thread::sleep(Duration::from_millis(5));
    }
    let waited = (h.clock.elapsed() - start).as_secs_f64();
    assert!(
        waited >= 6.0,
        "有 RX 時應等滿 effective timeout 6 s，實際 {waited}"
    );
    assert!(waited < 7.5, "effective timeout 到即救援，實際 {waited}");
    let rec = h.wait_done(&id);
    assert_eq!(rec["recovery_action"], PyValue::from("CTRL_C"));
}

#[test]
fn ctrl_d_after_ctrl_c_fails() {
    let profile = shell_profile_with_two_recovery_keys();
    let h = ActorRig::new(&profile).ready();
    h.dev.on_tx_reply(b"\x04", b"\r\nroot@t:/# ");
    let id = h.submit_with("cat", |r| r.timeout_s = 1.0);
    wait_tx(&h, b"cat\n");
    advance_until(&h, Duration::from_millis(100), "CTRL_D 救援完成", |h| {
        is_done(h, &id)
    });
    let rec = h.command_get(&id);
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["error_code"], PyValue::Null);
    assert_eq!(rec["partial"], PyValue::Bool(true));
    assert_eq!(rec["recovery_action"], PyValue::from("CTRL_D"));
    assert!(wal_tx_has(&h, b"\x03") && wal_tx_has(&h, b"\x04"));
    assert_eq!(state_of(&h), "READY");
}

#[test]
fn both_keys_fail_prompt_timeout_to_attached() {
    let profile = shell_profile_with_two_recovery_keys();
    let h = ActorRig::new(&profile).ready();
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("cat", |r| r.timeout_s = 1.0);
    let queued = h.submit_ok("echo later");
    wait_tx(&h, b"cat\n");
    advance_until(&h, Duration::from_millis(100), "救援失敗收尾", |h| {
        is_done(h, &id)
    });
    let rec = h.command_get(&id);
    assert_eq!(rec["status"], PyValue::from("error"));
    assert_eq!(rec["error_code"], PyValue::from("PROMPT_TIMEOUT"));
    assert_eq!(rec["partial"], PyValue::Bool(true));
    assert_eq!(rec["recovery_action"], PyValue::from("NONE"));
    let tx_since = tx_rows(&h).into_iter().skip(tx_count).collect::<Vec<_>>();
    let unexpected_sources = tx_since
        .iter()
        .filter_map(|row| row.get("source").and_then(PyValue::as_str))
        .filter(|source| !matches!(*source, "agent" | "system:recover" | "system"))
        .collect::<Vec<_>>();
    assert!(unexpected_sources.is_empty(), "非預期 TX source：{unexpected_sources:?}");
    let agent_tx = tx_since
        .iter()
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("agent"))
        .map(b64)
        .collect::<Vec<_>>();
    let recovery_tx = tx_since
        .iter()
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("system:recover"))
        .map(b64)
        .collect::<Vec<_>>();
    let expected_recovery_tx = h
        .timeout_recovery_keys()
        .iter()
        .map(|key| key.payload().to_vec())
        .collect::<Vec<_>>();
    assert_eq!(expected_recovery_tx, [b"\x03".to_vec(), b"\x04".to_vec()]);
    assert_eq!(agent_tx, [b"cat\n".to_vec()]);
    assert_eq!(recovery_tx, expected_recovery_tx);
    let command_and_recovery_tx = tx_since
        .iter()
        .filter(|row| {
            matches!(
                row.get("source").and_then(PyValue::as_str),
                Some("agent" | "system:recover")
            )
        })
        .flat_map(b64)
        .collect::<Vec<_>>();
    let mut expected_command_and_recovery_tx = b"cat\n".to_vec();
    for key in &expected_recovery_tx {
        expected_command_and_recovery_tx.extend_from_slice(key);
    }
    assert_eq!(command_and_recovery_tx, expected_command_and_recovery_tx);
    let reprobe_tx = tx_since
        .iter()
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("system"))
        .map(b64)
        .collect::<Vec<_>>();
    assert!(
        reprobe_tx.iter().all(|payload| payload == b"\n"),
        "LoginProbe 的 system 來源只可送 reprobe LF，不可送救援鍵：{reprobe_tx:?}"
    );
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("ATTACHED"));
    assert_eq!(s["last_error"], PyValue::from("PROMPT_TIMEOUT"));
    assert_eq!(
        h.command_get(&queued)["error_code"],
        PyValue::from("FLUSHED_BY_RECOVERY")
    );
    // 回到 ATTACHED 後佇列解除註冊：再送命令 → SESSION_NOT_READY。
    let again = h.request(SessionRequest::Submit(agent_submit("ls")));
    assert_eq!(again["error_code"], PyValue::from("SESSION_NOT_READY"));
}

#[test]
fn quiet_rechecked_before_each_recover_key() {
    // `\x03` 送出後 RX 出現 banner（quiet 於兩次寫入之間 arm）→ `\x04` 被 fence `Quiet` 拒絕、write_calls 不增。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", BANNER);
    let id = h.submit_with("cat", |r| r.timeout_s = 1.0);
    wait_tx(&h, b"cat\n");
    advance_until(&h, Duration::from_millis(100), "CTRL_C 送出", |h| {
        wal_tx_has(h, b"\x03")
    });
    h.wait_for("banner arm quiet", |h| h.fence.with(|f| f.quiet_active));
    let calls_after_ctrl_c = h.dev.write_calls();
    advance_until(&h, Duration::from_millis(100), "救援收尾", |h| {
        is_done(h, &id)
    });
    assert_eq!(
        h.dev.write_calls(),
        calls_after_ctrl_c,
        "quiet 中 CTRL_D 不得進入 PAL"
    );
    assert!(!wal_tx_has(&h, b"\x04"));
    assert!(!h.dev.take_tx().contains(&0x04));
    assert_eq!(
        h.command_get(&id)["error_code"],
        PyValue::from("PROMPT_TIMEOUT")
    );
    assert_eq!(state_of(&h), "ATTACHED");
}

#[test]
fn completion_regex_meta_and_extraction() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"runit\n", b"runit\r\nout\r\nRC=0\r\nroot@t:/# ");
    let id = h.submit_with("runit", |r| {
        r.completion_regex = Some("(?m)^RC=0\\r?$".into())
    });
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"));
    // 保留完成標記、裁掉其後 prompt。
    assert_eq!(rec["stdout"], PyValue::from("out\nRC=0"));
    let metas: Vec<PyDict> = h
        .wal_all_rows()
        .into_iter()
        .filter(|r| r.get("dir").and_then(PyValue::as_str) == Some("META"))
        .filter(|r| {
            matches!(r.get("meta"), Some(PyValue::Dict(m)) if m.get("event").and_then(PyValue::as_str) == Some("command_completion"))
        })
        .collect();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0]["cmd_id"], PyValue::from(id.clone()));
    let PyValue::Dict(meta) = metas[0]["meta"].clone() else {
        panic!("meta 應為 dict")
    };
    // WAL 以 sort_keys 序列化（Python `json.dumps(..., sort_keys=True)`）。
    assert_eq!(keys(&meta), vec!["completion_regex", "event"]);
    assert_eq!(meta["event"], PyValue::from("command_completion"));
    assert_eq!(meta["completion_regex"], PyValue::from("(?m)^RC=0\\r?$"));
}

#[test]
fn echo_line_removed_repeatedly() {
    let prompt = compile("(?m)^# ", PyFlags(0)).expect("prompt regex");
    assert_eq!(
        extract_command_stdout("ls\r\nls\r\na b\r\n# ", "ls", &prompt, None),
        "a b"
    );
    // 實機路徑：同樣的回顯重複兩次。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"ls\n", b"ls\r\nls\r\na b\r\nroot@t:/# ");
    let id = h.submit_ok("ls");
    assert_eq!(h.wait_done(&id)["stdout"], PyValue::from("a b"));
}

/// 9af187ca 的 producer 擷取器原樣保存在測試內，供 producer 路徑差分使用。
/// 此 oracle 刻意保留整份 raw 的 BusyBox/readline 標記判斷；i294 evaluator 不得改變 producer 語意。
fn producer_oracle_9af187ca(
    raw: &str,
    command: &str,
    prompt_regex: &sw_proto::pyre::PyRegex,
    completion: Option<&sw_proto::pyre::PyRegex>,
) -> String {
    #[derive(Clone, Copy)]
    struct WrapEvidence {
        newline: bool,
        space: bool,
    }

    fn char_prefix(text: &str, chars: usize) -> String {
        text.chars().take(chars).collect()
    }

    fn last_match_start(re: &sw_proto::pyre::PyRegex, text: &str) -> Option<usize> {
        let total = text.chars().count();
        let mut pos = 0;
        let mut last = None;
        while pos <= total {
            let Some(m) = re.search_from(text, pos) else {
                break;
            };
            last = Some(m.start);
            pos = if m.end > m.start { m.end } else { m.end + 1 };
        }
        last
    }

    fn match_wrapped_echo(
        text: &[char],
        start: usize,
        command: &[char],
        wraps: WrapEvidence,
    ) -> Option<usize> {
        let (mut i, mut j) = (start, 0usize);
        let mut last_wrap: Option<usize> = None;
        while j < command.len() {
            let ch = *text.get(i)?;
            if ch == command[j] {
                i += 1;
                j += 1;
                continue;
            }
            let allowed = (ch == '\n' && wraps.newline) || (ch == ' ' && wraps.space);
            if j == 0 || !allowed {
                return None;
            }
            let column = last_wrap.map_or(start + j, |w| j - w);
            if column < 20 {
                return None;
            }
            last_wrap = Some(j);
            i += 1;
        }
        Some(i)
    }

    fn strip_wrapped_command_echo(
        lines: &[String],
        command: &str,
        wraps: WrapEvidence,
    ) -> Option<usize> {
        if command.is_empty() || lines.is_empty() {
            return None;
        }
        let cmd: Vec<char> = command.chars().collect();
        let window = &lines[..lines.len().min(cmd.len() / 20 + 2)];
        let text: Vec<char> = window.join("\n").chars().collect();
        for start in 0..lines[0].chars().count() {
            if let Some(end) = match_wrapped_echo(&text, start, &cmd, wraps) {
                if end == text.len() || text[end] == '\n' {
                    return Some(text[..end].iter().filter(|c| **c == '\n').count() + 1);
                }
            }
        }
        None
    }

    let cleaned = clean_text(raw);
    let prompt_start = last_match_start(prompt_regex, &cleaned);
    let completion_end = completion
        .and_then(|re| re.search(raw))
        .map(|m| clean_text(&char_prefix(raw, m.end)).chars().count());
    let mut text = cleaned;
    if let Some(start) = prompt_start {
        let cut = match completion {
            None => true,
            Some(_) => completion_end.is_some_and(|end| start >= end),
        };
        if cut {
            text = char_prefix(&text, start);
        }
    }
    let mut lines: Vec<String> = splitlines(text.trim_start_matches('\n'))
        .into_iter()
        .map(str::to_string)
        .collect();
    if !command.is_empty() {
        let stripped = py_strip(command);
        let mut removed = false;
        while lines
            .first()
            .is_some_and(|line| py_strip(line).ends_with(stripped))
        {
            lines.remove(0);
            removed = true;
        }
        if !removed {
            let wraps = WrapEvidence {
                newline: raw.contains("\r\r\n"),
                space: raw.contains(" \r"),
            };
            if wraps.newline || wraps.space {
                if let Some(n) = strip_wrapped_command_echo(&lines, stripped, wraps) {
                    lines.drain(..n);
                }
            }
        }
    }
    lines.join("\n").trim_matches('\n').to_string()
}

#[test]
fn i294_producer_stdout_matches_base_9af187ca_oracle() {
    let prompt = compile("(?m)^root@t:.*# ", PyFlags(0)).expect("prompt regex");
    let marker = compile("(?m)^DONE\\r?$", PyFlags(0)).expect("completion marker regex");

    // R5-01 固定反例：輸出行的 ` \\r\\n` 不得切換 producer 的重複 echo 剝除策略。
    let raw = "ls\r\nls\r\na b \r\nDONE\r\n";
    assert_eq!(
        producer_oracle_9af187ca(raw, "ls", &prompt, Some(&marker)),
        "a b \nDONE"
    );
    assert_eq!(
        extract_command_stdout(raw, "ls", &prompt, Some(&marker)),
        "a b \nDONE"
    );

    // 有界 producer 輸入空間：重複 echo、兩種終端折行、無關行尾空白、ANSI／backspace、
    // completion marker 與 prompt 的相對位置都逐一對照 9af187ca oracle。
    let long = wrap_cmd96();
    let mut cases = Vec::<(String, String)>::new();
    for command in ["ls".to_string(), long.clone()] {
        for repeats in [1usize, 2] {
            for output in [
                "OUT\r\n",
                "a b \r\n",
                "\x1b[31mA\x08B\x07\x1b[0m\r\n",
            ] {
                for tail in [
                    "DONE\r\nroot@t:/# ",
                    "root@t:/# \r\nDONE\r\n",
                    "DONE\r\n",
                ] {
                    let echo = format!("{command}\r\n").repeat(repeats);
                    cases.push((format!("{echo}{output}{tail}"), command.clone()));
                }
            }
        }
    }
    let mixed_command = format!("echo {} {} {}", "a".repeat(30), "b".repeat(35), "c".repeat(40));
    let mixed_echo = format!(
        "{}\r\r\n{} \r{}\r\n",
        &mixed_command[..25],
        &mixed_command[25..60],
        &mixed_command[60..]
    );
    cases.push((
        format!("{mixed_echo}\x1b[32mOUT\x1b[0m\r\nDONE\r\nroot@t:/# "),
        mixed_command,
    ));
    let mut prefixed_prompt_case = format!(
        "root@t:/# old\r\n\x1b[33m{long}\x1b[0mX\x08\r\nOUT\r\nDONE\r\nroot@t:/# "
    );
    cases.push((prefixed_prompt_case.clone(), long.clone()));
    prefixed_prompt_case.push_str("AFTER-MARKER\r\n");
    cases.push((prefixed_prompt_case, long));

    for (raw, command) in cases {
        let completion = Some(&marker);
        assert_eq!(
            extract_command_stdout(&raw, &command, &prompt, completion),
            producer_oracle_9af187ca(&raw, &command, &prompt, completion),
            "producer output differs from 9af187ca for command={command:?}, raw={raw:?}"
        );
    }

    // 確認完成標記實際經一般 producer 呼叫路徑時也維持基線結果。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"ls\n", b"ls\r\nls\r\na b \r\nDONE\r\nroot@t:/# ");
    let tx_count = h.wal_tx_payloads().len();
    let id = h.submit_with("ls", |request| {
        request.completion_regex = Some("(?m)^DONE\\r?$".into())
    });
    let rec = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, "i294_producer_stdout completion_regex");
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["stdout"], PyValue::from("a b \nDONE"));
    assert_eq!(wal_tx_bytes_since(&h, tx_count), b"ls\n");
}

#[test]
fn background_capture_lifecycle() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"dmesg\n", b"dmesg\r\nline1\r\nroot@t:/# ");
    let id = h.submit_with("dmesg", |r| r.mode = "bg".into());
    let rec = h.wait_done(&id);
    assert_eq!(rec["execution_mode"], PyValue::from("background"));
    assert_eq!(rec["background_capture_id"], PyValue::from(id.clone()));
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 200,
    });
    assert_eq!(
        keys(&tail),
        vec![
            "ok",
            "cmd_id",
            "status",
            "error_code",
            "from_seq",
            "last_seq",
            "from_chunk",
            "next_chunk",
            "dropped_chunks",
            "lost",
            "chunks"
        ]
    );
    assert_eq!(tail["status"], PyValue::from("active"));
    let PyValue::List(chunks) = tail["chunks"].clone() else {
        panic!("chunks 應為 list")
    };
    let joined: String = chunks.iter().filter_map(PyValue::as_str).collect();
    assert!(joined.contains("line1"), "capture 應累積 RX：{joined:?}");
    // quiet_window 2.0 s 後 maybe_finalize → done。
    h.advance(Duration::from_millis(2_100));
    settle_pending_capture_finalize(&h);
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 200,
    });
    assert_eq!(tail["status"], PyValue::from("done"));
}

#[test]
fn background_capture_truncates_head_keeps_one() {
    let mut cap = BackgroundCapture::new("c".into(), "s".into(), 1, 0, 2.0, "t".into(), 0, 1);
    let huge = "x".repeat(BG_CAPTURE_MAX_BYTES + 10);
    cap.add_chunk(&huge, BG_CAPTURE_MAX_BYTES);
    assert_eq!(cap.chunks.len(), 1, "單一超大 chunk 仍保留");
    assert_eq!(cap.dropped_chunks, 0);
    cap.add_chunk("tail", BG_CAPTURE_MAX_BYTES);
    assert_eq!(cap.chunks.len(), 1);
    assert_eq!(cap.dropped_chunks, 1);
    let r = cap.result(0, 200).expect("result");
    assert_eq!(
        r["lost"],
        PyValue::Bool(true),
        "from_chunk < dropped_chunks"
    );
    assert_eq!(
        r["next_chunk"],
        PyValue::Int(sw_proto::pyjson::PyInt::Small(2))
    );
    let r = cap.result(1, 200).expect("result");
    assert_eq!(r["lost"], PyValue::Bool(false));
    assert_eq!(r["chunks"], PyValue::List(vec![PyValue::from("tail")]));
}

/// CoreHarness：出列一筆 bg 命令並以 OpFinished 完成。
fn harness_bg_done(h: &mut CoreHarness, cmd: &str) -> String {
    let mut req = agent_submit(cmd);
    req.mode = "bg".into();
    let (resp, effects) = h.rpc_full(SessionRequest::Submit(req));
    let id = resp.expect("submit")["cmd_id"]
        .as_str()
        .unwrap()
        .to_string();
    let grant = effects
        .iter()
        .find_map(|e| match e {
            Effect::StartOp { grant, .. } => Some(grant.clone()),
            _ => None,
        })
        .expect("應出列");
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch,
        outcome: OpOutcome::CommandResult(sw_proto::pydict! {
            "ok" => true, "execution_mode" => "background", "stdout" => "", "partial" => false,
            "background_capture_id" => id.clone(),
        }),
        after_rx_seq: None,
    });
    id
}

/// 啟動一筆 `CoreHarness` background 命令，保留其 op id 供受控終態交錯使用。
fn i309_start_background(h: &mut CoreHarness, cmd: &str) -> (String, OpId) {
    let mut req = agent_submit(cmd);
    req.mode = "bg".into();
    let (resp, effects) = h.rpc_full(SessionRequest::Submit(req));
    let id = resp.expect("submit")["cmd_id"]
        .as_str()
        .expect("background 命令 id")
        .to_string();
    let op_id = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp { grant, .. } => Some(grant.op_id),
            _ => None,
        })
        .expect("background 命令已出列");
    (id, op_id)
}

/// 同步寫入 COM0 的 RX WAL，再將同一筆 RX dispatch 到 capture actor。
fn i309_dispatch_com0_rx(h: &mut CoreHarness, cmd_id: &str, bytes: &[u8]) -> i64 {
    let epoch = h.epoch();
    let rx_seq = h.rx.received_sequence_for_test() + 1;
    let received_at = h.clock.mono_ns();
    let wal_seq = h
        .wal
        .append(sw_core::wal::WalAppendReq {
            com: "COM0",
            dir: "RX",
            source: "device",
            payload: bytes,
            cmd_id: Some(cmd_id),
            loss_flag: false,
            meta: None,
        })
        .seq;
    h.rx.append(bytes, received_at, epoch, rx_seq);
    h.data(DataEvent::UartRxChunk {
        epoch,
        rx_seq,
        received_at,
        wal_seq,
        bytes: bytes.to_vec(),
    });
    wal_seq as i64
}

/// COM1 只推進共用 WAL，不把另一個 session 的 RX dispatch 到 COM0 actor。
fn i309_append_com1_rx(h: &CoreHarness, bytes: &[u8]) -> i64 {
    h.wal
        .append(sw_core::wal::WalAppendReq {
            com: "COM1",
            dir: "RX",
            source: "device",
            payload: bytes,
            cmd_id: None,
            loss_flag: false,
            meta: None,
        })
        .seq as i64
}

fn i309_interleave_com1_after_com0_rx(
    h: &mut CoreHarness,
    command: &str,
) -> (String, OpId, i64) {
    let (id, op_id) = i309_start_background(h, command);
    let com0_rx_seq = i309_dispatch_com0_rx(h, &id, b"COM0-LAST-CAPTURE-RX\r\n");
    let com1_rx_seq = i309_append_com1_rx(h, b"COM1-INTERLEAVED-RX\r\n");
    assert_eq!(com1_rx_seq, com0_rx_seq + 1, "COM1 RX 緊接 COM0 RX 的 WAL seq");
    (id, op_id, com0_rx_seq)
}

#[test]
fn i309_success_terminal_keeps_capture_rx_seq_across_com1_and_quiet_window() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 1.0\n",
    );
    let mut h = CoreHarness::new(&profile);
    h.to_ready();
    let (id, op_id, com0_rx_seq) =
        i309_interleave_com1_after_com0_rx(&mut h, "i309-success-seq");
    let terminal_receive_seq = h.rx.received_sequence_for_test();

    h.feed(ControlEvent::OpFinished {
        op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! {
            "ok" => true, "execution_mode" => "background", "stdout" => "", "partial" => false,
            "background_capture_id" => id.clone(),
        }),
        after_rx_seq: Some(terminal_receive_seq),
    });

    let at_terminal = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 0,
            limit: 10,
        })
        .expect("終態時 result-tail");
    assert_eq!(
        h.reg.get(&id).expect("command registry")["status"],
        PyValue::from("done")
    );
    assert_eq!(at_terminal["status"], PyValue::from("active"));
    assert_eq!(at_terminal["last_seq"], PyValue::from(com0_rx_seq));

    h.advance(Duration::from_secs(2));
    h.settle_pending_reader_finalize_for_test();
    let after_quiet = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: id,
            from_chunk: 0,
            limit: 10,
        })
        .expect("quiet window 後 result-tail");
    assert_eq!(after_quiet["status"], PyValue::from("done"));
    assert_eq!(after_quiet["last_seq"], PyValue::from(com0_rx_seq));
}

#[test]
fn i309_timeout_terminal_keeps_capture_rx_seq_across_com1_and_quiet_window() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 1.0\n",
    );
    let mut h = CoreHarness::new(&profile);
    h.to_ready();
    let (id, op_id, com0_rx_seq) =
        i309_interleave_com1_after_com0_rx(&mut h, "i309-timeout-seq");
    let terminal_receive_seq = h.rx.received_sequence_for_test();

    h.feed(ControlEvent::OpFinished {
        op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::PromptTimeout {
            stdout: "COM0 partial output".to_string(),
            last_rx_wal_seq: None,
        },
        after_rx_seq: Some(terminal_receive_seq),
    });

    let at_terminal = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 0,
            limit: 10,
        })
        .expect("逾時終態時 result-tail");
    assert_eq!(
        h.reg.get(&id).expect("command registry")["status"],
        PyValue::from("error")
    );
    assert_eq!(at_terminal["status"], PyValue::from("active"));
    assert_eq!(at_terminal["last_seq"], PyValue::from(com0_rx_seq));

    h.advance(Duration::from_secs(2));
    h.settle_pending_reader_finalize_for_test();
    let after_quiet = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: id,
            from_chunk: 0,
            limit: 10,
        })
        .expect("timeout quiet window 後 result-tail");
    assert_eq!(after_quiet["status"], PyValue::from("error"));
    assert_eq!(after_quiet["last_seq"], PyValue::from(com0_rx_seq));
}

#[test]
fn i309_foreground_timeout_capture_uses_stdout_snapshot_rx_wal_seq() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    timeout_recovery_keys: []\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-foreground-timeout-capture-seq";
    let (snapshot_entered_tx, snapshot_entered_rx) = bounded(1);
    let (resume_snapshot_tx, resume_snapshot_rx) = bounded(1);
    h.rx
        .set_before_op_finished_watermark_hook_for_test(Some(Arc::new(move |_| {
            let _ = snapshot_entered_tx.send(());
            let _ = resume_snapshot_rx.recv_timeout(Duration::from_secs(5));
        })));

    let id = h.submit_with(command, |req| req.timeout_s = 0.1);
    h.wait_running(&id);
    wait_tx(&h, format!("{command}\n").as_bytes());

    let captured_rx = b"CAPTURED-BEFORE-WATERMARK\r\n";
    let data_before_captured_rx = h.actor_probe().data_items();
    h.dev.push_rx(captured_rx);
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= data_before_captured_rx {
        assert!(Instant::now() < deadline, "stdout RX 尚未 dispatch");
        std::thread::yield_now();
    }
    let captured_rx_seq = i309_rx_wal_seq(&h, captured_rx);

    advance_until(&h, Duration::from_millis(100), "OpRunner 取得逾時 stdout 快照", |_| {
        snapshot_entered_rx.try_recv().is_ok()
    });

    let post_snapshot_rx = b"NOT-IN-STDOUT-SNAPSHOT\r\n";
    let data_before_post_snapshot_rx = h.actor_probe().data_items();
    h.dev.push_rx(post_snapshot_rx);
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= data_before_post_snapshot_rx {
        assert!(Instant::now() < deadline, "stdout 快照後 RX 尚未 dispatch");
        std::thread::yield_now();
    }
    let post_snapshot_rx_seq = i309_rx_wal_seq(&h, post_snapshot_rx);
    assert!(post_snapshot_rx_seq > captured_rx_seq);

    resume_snapshot_tx
        .send(())
        .expect("解除 OpRunner 終態 watermark 屏障");
    advance_until(&h, Duration::from_millis(1), "前景逾時 capture 收尾", |h| is_done(h, &id));

    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    let text = i309_tail_text(&tail);
    assert!(text.contains("CAPTURED-BEFORE-WATERMARK"), "回填 stdout 遺失：{tail:?}");
    assert!(!text.contains("NOT-IN-STDOUT-SNAPSHOT"), "快照後 RX 不應納入回填 chunks：{tail:?}");
    assert_eq!(tail["last_seq"], PyValue::from(captured_rx_seq));
    assert_eq!(tail["status"], PyValue::from("error"));

    let h = ActorRig::new(&profile).ready();
    let before_capture_rx = b"RX-BEFORE-CAPTURE-WINDOW\r\n";
    let data_before_old_rx = h.actor_probe().data_items();
    h.dev.push_rx(before_capture_rx);
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= data_before_old_rx {
        assert!(Instant::now() < deadline, "capture 窗口前 RX 尚未 dispatch");
        std::thread::yield_now();
    }
    let previous_rx_seq = i309_rx_wal_seq(&h, before_capture_rx);
    let command_without_visible_stdout = "i309-trimmed-stdout-last-rx-seq";
    let id = h.submit_with(command_without_visible_stdout, |req| req.timeout_s = 0.1);
    h.wait_running(&id);
    wait_tx(&h, format!("{command_without_visible_stdout}\n").as_bytes());
    let trimmed_rx = b"\r";
    let data_before_trimmed_rx = h.actor_probe().data_items();
    h.dev.push_rx(trimmed_rx);
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= data_before_trimmed_rx {
        assert!(Instant::now() < deadline, "會被 clean_text 清空的 RX 尚未 dispatch");
        std::thread::yield_now();
    }
    let trimmed_rx_seq = i309_rx_wal_seq(&h, trimmed_rx);
    assert!(trimmed_rx_seq > previous_rx_seq, "capture 內 RX WAL seq 應晚於前置 RX");
    advance_until(&h, Duration::from_millis(100), "清理後空 stdout 的前景逾時收尾", |h| {
        is_done(h, &id)
    });
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert!(i309_tail_text(&tail).is_empty(), "孤立 CR 經 clean_text 後應無 stdout：{tail:?}");
    assert_eq!(
        tail["last_seq"],
        PyValue::from(trimmed_rx_seq),
        "clean_text 清空 stdout 也不可漏掉 capture RX WAL seq，或回填窗口前 seq={previous_rx_seq}: {tail:?}"
    );

    let h = ActorRig::new(&profile).ready();
    let data_before_old_rx = h.actor_probe().data_items();
    h.dev.push_rx(before_capture_rx);
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= data_before_old_rx {
        assert!(Instant::now() < deadline, "無 RX capture case 的前置 RX 尚未 dispatch");
        std::thread::yield_now();
    }
    let command_without_capture_rx = "i309-no-rx-after-capture-start";
    let id = h.submit_with(command_without_capture_rx, |req| req.timeout_s = 0.1);
    h.wait_running(&id);
    wait_tx(&h, format!("{command_without_capture_rx}\n").as_bytes());
    advance_until(&h, Duration::from_millis(100), "capture 窗口無 RX 的前景逾時收尾", |h| {
        is_done(h, &id)
    });
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(
        tail["last_seq"],
        PyValue::from(0_i64),
        "capture 窗口內無 RX 時不得回填窗口前 session RX seq={previous_rx_seq}: {tail:?}"
    );
}

#[test]
fn bg_capture_count_evicts_finished_over_64() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let mut ids = Vec::new();
    for i in 0..64 {
        ids.push(harness_bg_done(&mut h, &format!("bg {i}")));
    }
    // quiet window 過後讀取一次 → 全部 finalize（done）。
    h.advance(Duration::from_secs(3));
    h.settle_pending_reader_finalize_for_test();
    for id in &ids {
        let r = h
            .rpc(SessionRequest::ResultTail {
                cmd_id: id.clone(),
                from_chunk: 0,
                limit: 1,
            })
            .unwrap();
        assert_eq!(r["status"], PyValue::from("done"));
    }
    let newest = harness_bg_done(&mut h, "bg 64");
    let first = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: ids[0].clone(),
            from_chunk: 0,
            limit: 1,
        })
        .unwrap();
    assert_eq!(
        first["error_code"],
        PyValue::from("CMD_NOT_FOUND"),
        "第 65 個建立時淘汰最舊已結束者"
    );
    let second = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: ids[1].clone(),
            from_chunk: 0,
            limit: 1,
        })
        .unwrap();
    assert_eq!(second["ok"], PyValue::Bool(true));
    let latest = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: newest,
            from_chunk: 0,
            limit: 1,
        })
        .unwrap();
    assert_eq!(latest["status"], PyValue::from("active"));
}

#[test]
fn evict_removes_session_background_cmd_ids() {
    // #45 D-94：capture 淘汰時同步移除 session 的 background_cmd_ids。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let mut ids = Vec::new();
    for i in 0..64 {
        ids.push(harness_bg_done(&mut h, &format!("bg {i}")));
    }
    h.advance(Duration::from_secs(3));
    h.settle_pending_reader_finalize_for_test();
    for id in &ids {
        let _ = h.rpc(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 0,
            limit: 1,
        });
    }
    assert!(h.core.background_cmd_ids_for_test().contains(&ids[0]));
    let _ = harness_bg_done(&mut h, "bg 64");
    let tracked = h.core.background_cmd_ids_for_test();
    assert!(
        !tracked.contains(&ids[0]),
        "被淘汰的 capture 不得留在 background_cmd_ids"
    );
    assert_eq!(tracked.len(), 64);
}

#[test]
fn bg_capture_marked_done_on_finish() {
    // #45 D-43／issue 309：背景 capture 在命令終態後 quiet window 到期由 actor 設 done；line 逾時亦同。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"bgcmd\n", b"bgcmd\r\nx\r\nroot@t:/# ");
    let id = h.submit_with("bgcmd", |r| r.mode = "bg".into());
    h.wait_done(&id);
    h.advance(Duration::from_secs(3));
    settle_pending_capture_finalize(&h);
    let r = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(r["status"], PyValue::from("done"));
    assert_eq!(r["error_code"], PyValue::Null);
}

#[test]
fn line_mode_terminates_existing_bg_capture() {
    // #45 D-44：同 session line 模式命令開始前終結既有 bg capture（quiet window 未到也立即 done）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"bgcmd\n", b"bgcmd\r\nx\r\nroot@t:/# ");
    h.dev
        .on_tx_reply(b"echo fg\n", b"echo fg\r\nfg\r\nroot@t:/# ");
    let bg = h.submit_with("bgcmd", |r| r.mode = "bg".into());
    h.wait_done(&bg);
    let before = h.request(SessionRequest::ResultTail {
        cmd_id: bg.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(before["status"], PyValue::from("active"));
    let fg = h.submit_ok("echo fg");
    h.wait_done(&fg);
    let after = h.request(SessionRequest::ResultTail {
        cmd_id: bg.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(after["status"], PyValue::from("done"));
    let PyValue::List(chunks) = after["chunks"].clone() else {
        panic!()
    };
    let joined: String = chunks.iter().filter_map(PyValue::as_str).collect();
    assert!(
        !joined.contains("fg"),
        "已終結的 capture 不得被後續命令汙染：{joined:?}"
    );
}

#[test]
fn result_tail_fallback_from_registry() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let _hold = h.start_foreground_command("sleep 9");
    let mut req = agent_submit("bgq");
    req.mode = "bg".into();
    let id = h.rpc(SessionRequest::Submit(req)).unwrap()["cmd_id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 3,
            limit: 200,
        })
        .unwrap();
    assert_eq!(
        keys(&r),
        vec![
            "ok",
            "cmd_id",
            "status",
            "error_code",
            "from_seq",
            "last_seq",
            "from_chunk",
            "next_chunk",
            "chunks"
        ]
    );
    assert_eq!(r["status"], PyValue::from("accepted"));
    assert_eq!(r["error_code"], PyValue::Null);
    assert_eq!(
        r["from_seq"],
        PyValue::Int(sw_proto::pyjson::PyInt::Small(0))
    );
    assert_eq!(
        r["from_chunk"],
        PyValue::Int(sw_proto::pyjson::PyInt::Small(3))
    );
    assert_eq!(
        r["next_chunk"],
        PyValue::Int(sw_proto::pyjson::PyInt::Small(3))
    );
    assert_eq!(r["chunks"], PyValue::List(vec![]));
    // 非 background 紀錄 → CMD_NOT_FOUND。
    let fg = h.rpc(SessionRequest::Submit(agent_submit("fgq"))).unwrap()["cmd_id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: fg,
            from_chunk: 0,
            limit: 1,
        })
        .unwrap();
    assert_eq!(r["error_code"], PyValue::from("CMD_NOT_FOUND"));
}

/// S2-GP-gpx ITEM 5：expect_reboot 與命令猜中 reboot 皆不建 background capture／id，result_tail 走 registry fallback。
/// Python `origin/main:sw_core/session_manager.py:6840-6880`；擁有者裁決 `origin/docs/parity-amendments:docs/rust-refactor/reviews/rulings/s2.md`（2026-11-12，第 1 點第 4 小點）。
#[test]
fn gpx_background_reboot_command_creates_no_capture() {
    for (command, expect_reboot) in [("sync && reboot", true), ("reboot", false)] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let mut req = agent_submit(command);
        req.mode = "background".into();
        req.expect_reboot = expect_reboot;
        let response = h.rpc(SessionRequest::Submit(req)).unwrap();
        let id = response["cmd_id"].as_str().expect("cmd_id").to_string();

        assert!(
            h.core.background_cmd_ids_for_test().is_empty(),
            "reboot 分流不建立 background_cmd_ids（command={command}, expect_reboot={expect_reboot})"
        );
        let tail = h
            .rpc(SessionRequest::ResultTail {
                cmd_id: id.clone(),
                from_chunk: 3,
                limit: 20,
            })
            .unwrap();
        assert_eq!(
            h.wire(&tail),
            format!(
                r#"{{"ok":true,"cmd_id":"{id}","status":"running","error_code":null,"from_seq":0,"last_seq":0,"from_chunk":3,"next_chunk":3,"chunks":[]}}"#
            ),
            "Python pre-capture fallback（command={command}, expect_reboot={expect_reboot})"
        );
    }
}

#[test]
fn result_tail_negative_limit_exception() {
    let mut cap = BackgroundCapture::new("c".into(), "s".into(), 1, 0, 2.0, "t".into(), 0, 1);
    for c in ["a", "b", "c", "d"] {
        cap.add_chunk(c, BG_CAPTURE_MAX_BYTES);
    }
    assert!(
        cap.result(0, -1).is_err(),
        "start + limit < 0 → islice ValueError"
    );
    let r = cap.result(3, -1).expect("start 3、stop 2 → 空");
    assert_eq!(r["ok"], PyValue::Bool(true));
    assert_eq!(r["chunks"], PyValue::List(vec![]));
    assert_eq!(
        r["next_chunk"],
        PyValue::Int(sw_proto::pyjson::PyInt::Small(3))
    );
}

// ---------------------------------------------------------------------------
// reboot（#55 端到端）
// ---------------------------------------------------------------------------

#[test]
fn reboot_agent_enters_recovering_expect_reboot() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_ok("reboot");
    wait_tx(&h, b"reboot\n");
    advance_until(&h, Duration::from_millis(200), "reboot 收尾", |h| {
        is_done(h, &id)
    });
    let rec = h.command_get(&id);
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["execution_mode"], PyValue::from("line"));
    assert_eq!(rec["stdout"], PyValue::from(""));
    assert_eq!(rec["partial"], PyValue::Bool(true));
    assert_eq!(rec["recovery_action"], PyValue::from("EXPECT_REBOOT"));
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("RECOVERING"));
    assert_eq!(s["recovering"], PyValue::Bool(true));
    assert_ne!(
        s["boot_quiet_remaining_s"],
        PyValue::Null,
        "reboot TX 結算後 arm quiet（#55）"
    );
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(true));
}

#[test]
fn reboot_arms_quiet_only_after_tx_settled_e2e() {
    // #55：真 actor＋OpRunner：reboot 出列後、TX 提交前 quiet 未 arm；TX 結算後 arm。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let id = h.submit_ok("reboot");
    assert!(
        h.dev.wait_paused(Duration::from_secs(2)),
        "reboot TX 應進入 PAL"
    );
    let s = h.get_state();
    assert_eq!(
        s["boot_quiet_remaining_s"],
        PyValue::Null,
        "TX 結算前不得 arm"
    );
    assert!(!h.fence.with(|f| f.quiet_active));
    h.dev.release_pause();
    // 審查 F14：fence 的 quiet 由 TxWriter 於 TX 臨界區同步設定，actor 隨後同步 QuietState——兩者都要等到。
    h.wait_for("TX 結算後 arm quiet", |h| {
        h.fence.with(|f| f.quiet_active) && h.get_state()["boot_quiet_remaining_s"] != PyValue::Null
    });
    advance_until(&h, Duration::from_millis(200), "reboot 收尾", |h| {
        is_done(h, &id)
    });
}

#[test]
fn reboot_not_submitted_does_not_arm_quiet_e2e() {
    // #55：TX 在提交點被拒（Cancelled → NotSubmitted）→ 不 arm、不進 RECOVERING。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let id = h.submit_ok("reboot");
    assert!(h.dev.wait_paused(Duration::from_secs(2)));
    // 審查 F35：先記下暫停點的 OS 提交數，最後斷言零新增（原斷言 `os_submits() == os_submits()` 恆真）。
    let submits = h.dev.os_submits();
    h.fence.with(|f| {
        // tombstone 上限 512、FIFO 淘汰（#38）：撤銷全部 rig 內可能的 op id（皆 < 512）。
        for n in 0..sw_core::tx_writer::CANCELLED_OPS_MAX as u64 {
            f.cancelled.insert(OpId(n));
        }
    });
    h.dev.release_pause();
    let rec = h.wait_done(&id);
    h.fence.with(|f| f.cancelled.clear());
    assert_eq!(rec["error_code"], PyValue::from("FLUSHED_BY_RECOVERY"));
    assert_eq!(h.dev.os_submits(), submits, "提交點被拒：零 OS 提交");
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"));
    assert_eq!(s["boot_quiet_remaining_s"], PyValue::Null);
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(false));
    assert!(!h.fence.with(|f| f.quiet_active));
    assert!(!wal_tx_has(&h, b"reboot\n"));
}

#[test]
fn reboot_recovery_waits_quiet_then_login_ready() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_ok("reboot");
    wait_tx(&h, b"reboot\n");
    advance_until(&h, Duration::from_millis(200), "reboot 收尾", |h| {
        is_done(h, &id)
    });
    h.wait_state("RECOVERING");
    let _ = h.dev.take_tx();
    let calls = h.dev.write_calls();
    // 開機訊息：quiet 期間不送任何 probe。
    h.inject_rx(BANNER);
    h.inject_rx(b"Starting kernel ...\r\n");
    h.advance(Duration::from_secs(5));
    assert_eq!(h.dev.write_calls(), calls, "quiet 期間不得送 probe");
    assert_eq!(state_of(&h), "RECOVERING");
    // prompt 出現解除 quiet；下一個 tick 以 ensure_ready 登入 → READY。
    h.dev.on_tx_reply(b"\n", b"\r\nroot@t:/# ");
    h.inject_rx(b"\r\nroot@t:/# ");
    advance_until(&h, Duration::from_millis(500), "恢復 READY", |h| {
        state_of(h) == "READY"
    });
    let s = h.get_state();
    assert_eq!(s["recovering"], PyValue::Bool(false));
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(false));
    assert_eq!(s["last_error"], PyValue::Null);
}

#[test]
fn reboot_recovery_timeout_to_attached() {
    // 硬上限 deadline_cap = start + 180 + hard_timeout(60)：板子持續吐 banner 使 quiet 不斷延長 → 到上限收尾。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_ok("reboot");
    wait_tx(&h, b"reboot\n");
    advance_until(&h, Duration::from_millis(200), "reboot 收尾", |h| {
        is_done(h, &id)
    });
    h.wait_state("RECOVERING");
    let start = h.clock.elapsed();
    let deadline = Instant::now() + Duration::from_secs(15);
    while state_of(&h) == "RECOVERING" {
        assert!(Instant::now() < deadline, "reboot recovery 未在上限收尾");
        h.inject_rx(BANNER);
        h.advance(Duration::from_secs(10));
    }
    let waited = (h.clock.elapsed() - start).as_secs_f64();
    assert!(
        waited >= 238.0 && waited <= 252.0,
        "應於 ~240 s 上限收尾，實際 {waited}"
    );
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("ATTACHED"));
    assert_eq!(s["last_error"], PyValue::from("RECOVERY_TIMEOUT"));
    assert_eq!(s["recovering"], PyValue::Bool(false));
}

#[test]
fn reboot_prompt_returns_quickly_ok_not_partial() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"reboot\n", b"reboot\r\nroot@t:/# ");
    let id = h.submit_ok("reboot");
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["partial"], PyValue::Bool(false));
    assert_eq!(rec["recovery_action"], PyValue::Null);
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"));
    assert_eq!(s["boot_quiet_remaining_s"], PyValue::Null, "quiet 清除");
    assert_eq!(
        s["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "#162 pending 保留"
    );
    assert!(!h.fence.with(|f| f.quiet_active));
    // pending 保留 → 下一個命令被 gate 擋下（AUTOBOOT_QUIET＋retry 5.0）。
    let next = h.request(SessionRequest::Submit(agent_submit("ls")));
    assert_eq!(next["error_code"], PyValue::from("AUTOBOOT_QUIET"));
    assert_eq!(next["retry_after_s"], PyValue::from(5.0));
}

#[test]
fn reboot_flushes_commands_queued_behind_it() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    // reboot 的 TX 停在提交前，確保 q1／q2 於 reboot 結算（quiet arm → RECOVERING）前已排入佇列；
    // 否則 reboot 已結算時 submit 即被 SESSION_RECOVERING 拒絕（測試競態，與受測語意無關）。
    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let reboot = h.submit_ok("reboot");
    assert!(h.dev.wait_paused(Duration::from_secs(5)), "reboot TX 應停在提交前");
    let q1 = h.submit_ok("echo a");
    let q2 = h.submit_ok("echo b");
    h.dev.release_pause();
    wait_tx(&h, b"reboot\n");
    advance_until(&h, Duration::from_millis(200), "reboot 收尾", |h| {
        is_done(h, &reboot)
    });
    assert_eq!(
        h.command_get(&q1)["error_code"],
        PyValue::from("FLUSHED_BY_RECOVERY")
    );
    assert_eq!(
        h.command_get(&q2)["error_code"],
        PyValue::from("FLUSHED_BY_RECOVERY")
    );
    assert!(!wal_tx_has(&h, b"echo a\n") && !wal_tx_has(&h, b"echo b\n"));
    let again = h.request(SessionRequest::Submit(agent_submit("ls")));
    assert_eq!(again["error_code"], PyValue::from("SESSION_RECOVERING"));
}

// ---------------------------------------------------------------------------
// WP5-6 第 5 項：非同步 reboot 開機證據等待的 reboot 接線與清除生命週期（G8，#243）
// Python：`origin/main:sw_core/session_manager.py:6409-6411`（新一輪 reboot 於送出前歸零舊期限）、
// `:6463-6466`（2 s 內 prompt 回來：只 `clear_boot_quiet()`＋`begin_boot_evidence_wait()`，不 `confirm_ready()`）、
// `:2704`（無 bridge 的 `_detach_session_locked` 歸零）。情境對照 `tests/test_async_reboot_evidence.py:74-372`
// 與 `tests/test_boot_quiet.py:735-758`。負向路徑一律以 PAL 寫入次數、OS 提交次數與 WAL TX 筆數三者斷言。
// ---------------------------------------------------------------------------

const WP56_PROMPT: &[u8] = b"\r\nroot@t:/# ";

/// PAL 寫入呼叫數、OS 提交數、WAL TX 筆數（零 TX 斷言用）。
fn wp56_tx_counts(h: &ActorRig) -> (usize, usize, usize) {
    (h.dev.write_calls(), h.dev.os_submits(), tx_rows(h).len())
}

/// 重新掛上「舊 shell」的 `\n`→prompt 應答（`on_tx_reply` 為一次性、比對累積 TX，故先 `take_tx` 清緩衝）。
/// 搭配 `ready()` 常駐的 nonce 應答替身，等同 Python `FakeBridge(prompt_within_2s=True)`：daemon 一旦送出確認
/// probe，舊 shell 就會成功應答——pending 能否被清完全取決於 daemon 有沒有送 probe。
fn wp56_arm_stale_shell(h: &ActorRig) {
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", WP56_PROMPT);
}

/// READY session 送出 reboot 類命令，替身立即重印 prompt（非同步 reboot，實機 TX 後 11 ms 即回 prompt）；
/// 回傳後 quiet 已清、pending 保留（#139／#162 不變），並預掛舊 shell 應答（`wp56_arm_stale_shell`）。
fn wp56_async_reboot(h: &ActorRig, cmd: &str, expect_reboot: bool) {
    wp56_async_reboot_unarmed(h, cmd, expect_reboot);
    wp56_arm_stale_shell(h);
}

/// 同 `wp56_async_reboot`，但不預掛 `\n` 應答（下一筆含 `\n` 的 TX 不會得到 prompt）。
fn wp56_async_reboot_unarmed(h: &ActorRig, cmd: &str, expect_reboot: bool) {
    let mut tx = cmd.as_bytes().to_vec();
    tx.push(b'\n');
    let mut reply = cmd.as_bytes().to_vec();
    reply.extend_from_slice(WP56_PROMPT);
    h.dev.on_tx_reply(&tx, &reply);
    let id = h.submit_with(cmd, |r| r.expect_reboot = expect_reboot);
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
    assert_eq!(rec["recovery_action"], PyValue::Null, "{rec:?}");
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"));
    assert_eq!(
        s["boot_quiet_remaining_s"],
        PyValue::Null,
        "TX 靜默維度已解除（#139）"
    );
    assert_eq!(
        s["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "#162 pending 保留"
    );
}

fn wp56_pending(h: &ActorRig) -> bool {
    h.get_state()["ready_reconfirm_pending"] == PyValue::Bool(true)
}

fn wp56_tx_contains(h: &ActorRig, needle: &[u8]) -> bool {
    h.wal_tx_payloads()
        .iter()
        .any(|p| p.windows(needle.len()).any(|w| w == needle))
}

/// 確認 READY 後 agent 命令實際送出並完成（`test_banner_then_boot_done_confirms_ready` 的 follow 段）。
fn wp56_follow_command_runs(h: &ActorRig) {
    h.dev
        .on_tx_reply(b"echo hi\n", b"echo hi\r\nhi\r\nroot@t:/# ");
    let id = h.submit_ok("echo hi");
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["stdout"], PyValue::from("hi"), "{rec:?}");
    assert!(wal_tx_has(h, b"echo hi\n"), "命令必須實際寫到 UART");
}

#[test]
fn wp56_async_reboot_stale_shell_cannot_confirm_ready() {
    // `test_wait_started_by_async_reboot`／`test_stale_shell_nonce_does_not_confirm_ready`／
    // `test_agent_command_gets_autoboot_quiet_before_banner`（`tests/test_async_reboot_evidence.py:74-104`）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    wp56_async_reboot(&h, "reboot", false);
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Float(60.0),
        "2 s 內 prompt 回來即起算 BOOT_EVIDENCE_GRACE_S（`:6466`）"
    );
    let before = wp56_tx_counts(&h);

    // RX 閒置超過 REPROBE_RX_IDLE_S（3 s）：實機 +3.1～+6.3 s 正是此刻送出 `\n`＋nonce，舊 shell 會應答。
    h.advance(Duration::from_secs(10));
    assert_eq!(
        wp56_tx_counts(&h),
        before,
        "banner 前不得送確認 probe（PAL 寫入／OS 提交／WAL TX 皆零新增）"
    );
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"));
    assert_eq!(
        s["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "pending 不得被舊 shell 的 nonce 清掉"
    );
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Float(50.0),
        "等待仍有效"
    );
    assert_eq!(s["reprobe_attempts"], PyValue::from(0));
    assert_eq!(s["next_reprobe_at"], PyValue::Null);
    assert_eq!(s["last_error"], PyValue::Null);

    // stale-READY 窗：agent 命令回 AUTOBOOT_QUIET（可重試），零 TX。
    let resp = h.request(SessionRequest::Submit(agent_submit(
        "cat /proc/sys/kernel/random/boot_id",
    )));
    assert_eq!(resp["ok"], PyValue::Bool(false));
    assert_eq!(resp["error_code"], PyValue::from("AUTOBOOT_QUIET"));
    assert_eq!(resp["retry_after_s"], PyValue::from(5.0));
    assert!(resp.get("cmd_id").is_none(), "gate 拒絕不配 cmd_id");
    match &resp["session"] {
        PyValue::Dict(session) => assert_eq!(
            session["boot_evidence_wait_remaining_s"],
            PyValue::Float(50.0),
            "回應帶出剩餘寬限（`TestSubmitTimeGateDuringWait`）"
        ),
        other => panic!("session 不是 object：{other:?}"),
    }
    assert_eq!(wp56_tx_counts(&h), before, "gate 拒絕必須零 TX 副作用");
}

#[test]
fn wp56_banner_then_prompt_restores_ready() {
    // `TestBannerReleasesWait`（`tests/test_async_reboot_evidence.py:144-187`）與
    // `test_confirm_probe_after_reboot_restores_execute`（`tests/test_boot_quiet.py:735-758`）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    wp56_async_reboot(&h, "reboot", false);
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Float(60.0)
    );

    // shutdown 訊息（含平台字串）不是開機證據：等待維持。
    h.inject_rx(b"EXT4-fs (flash-data): unmounting filesystem\r\nSMCOS: rebooting system...\r\n");
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Float(60.0)
    );

    // banner：解除等待、重臂 quiet（#130 不變），pending 仍在。
    h.inject_rx(BANNER);
    let s = h.get_state();
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "banner 即解除證據等待"
    );
    assert_eq!(
        s["boot_quiet_remaining_s"],
        PyValue::Float(180.0),
        "banner 重臂 quiet"
    );
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(true));
    let before = wp56_tx_counts(&h);
    h.advance(Duration::from_secs(5));
    assert_eq!(
        wp56_tx_counts(&h),
        before,
        "banner 後仍在 quiet：不送 probe"
    );
    assert!(wp56_pending(&h));

    // 開機完成（prompt）解除 quiet → RX 閒置後送確認 probe → nonce 實證 → confirm_ready。
    h.inject_rx(WP56_PROMPT);
    assert_eq!(
        h.get_state()["boot_quiet_remaining_s"],
        PyValue::Null,
        "prompt 解除 quiet"
    );
    advance_until(&h, Duration::from_millis(500), "確認 probe 成功", |h| {
        !wp56_pending(h)
    });
    assert!(wp56_tx_counts(&h).0 > before.0, "確認 probe 必須實際送出");
    assert!(
        wp56_tx_contains(&h, b"__READY__"),
        "WAL 記到 nonce probe TX"
    );
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"));
    assert_eq!(s["boot_evidence_wait_remaining_s"], PyValue::Null);
    assert_eq!(s["last_error"], PyValue::Null);
    wp56_follow_command_runs(&h);
}

#[test]
fn wp56_no_banner_resumes_after_sixty_seconds() {
    // `TestGraceExpiryDoesNotDeadlock::test_no_banner_confirms_after_grace`／
    // `test_grace_does_not_extend_ready_reconfirm_deadline`（`tests/test_async_reboot_evidence.py:190-232`）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    wp56_async_reboot(&h, "reboot", false);
    let s = h.get_state();
    assert_eq!(s["ready_reconfirm_remaining_s"], PyValue::Float(300.0));
    let before = wp56_tx_counts(&h);

    // 寬限內（59.9 s）零 probe；reconfirm 期限照原 deadline 遞減（寬限不延長 READY_RECONFIRM_MAX_S）。
    h.advance(Duration::from_secs(59));
    assert_eq!(wp56_tx_counts(&h), before, "寬限內零 probe");
    let s = h.get_state();
    assert_eq!(s["boot_evidence_wait_remaining_s"], PyValue::Float(1.0));
    assert_eq!(
        s["ready_reconfirm_remaining_s"],
        PyValue::Float(241.0),
        "原 deadline 不延長"
    );
    h.advance(Duration::from_millis(900));
    assert_eq!(wp56_tx_counts(&h), before, "59.9 s 仍在寬限內");
    assert!(wp56_pending(&h));

    // 到期（now >= until）後下一個 tick 照常送確認 probe，成功確認、不卡死。
    advance_until(
        &h,
        Duration::from_millis(100),
        "寬限到期後確認",
        |h| !wp56_pending(h),
    );
    assert!(
        wp56_tx_counts(&h).0 > before.0,
        "到期後確認 probe 必須實際送出"
    );
    assert!(wp56_tx_contains(&h, b"__READY__"));
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"));
    assert_eq!(s["boot_evidence_wait_remaining_s"], PyValue::Null);
    assert_eq!(s["ready_reconfirm_remaining_s"], PyValue::Null);
    assert_eq!(s["last_error"], PyValue::Null);
    wp56_follow_command_runs(&h);
}

#[test]
fn wp56_wait_ticks_preserve_reprobe_budget() {
    // `test_wait_does_not_burn_reprobe_attempts`（`tests/test_async_reboot_evidence.py:106-115`）：等待期間
    // 不排 probe——不累加 attempts、不排 backoff、不耗盡（`session_manager.py:2218-2223`）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    wp56_async_reboot(&h, "reboot", false);
    let before = wp56_tx_counts(&h);
    for round in 1..=5u32 {
        h.advance(Duration::from_secs(10));
        let s = h.get_state();
        assert_eq!(
            s["reprobe_attempts"],
            PyValue::from(0),
            "第 {round} 輪：不加 attempts"
        );
        assert_eq!(
            s["next_reprobe_at"],
            PyValue::Null,
            "第 {round} 輪：不排 backoff"
        );
        assert_eq!(
            s["reprobe_exhausted"],
            PyValue::Bool(false),
            "第 {round} 輪"
        );
        assert_eq!(
            s["ready_reconfirm_failed"],
            PyValue::Bool(false),
            "第 {round} 輪"
        );
        assert_eq!(
            s["ready_reconfirm_pending"],
            PyValue::Bool(true),
            "第 {round} 輪"
        );
        assert_eq!(
            s["boot_evidence_wait_remaining_s"],
            PyValue::Float(60.0 - 10.0 * f64::from(round)),
            "第 {round} 輪"
        );
    }
    assert_eq!(wp56_tx_counts(&h), before, "50 s 內 50 個 tick 皆零 TX");
}

#[test]
fn wp56_spontaneous_reboot_has_no_evidence_wait() {
    // `TestUnaffectedPaths::test_spontaneous_reboot_is_not_delayed`（`tests/test_async_reboot_evidence.py:264-277`）：
    // daemon 沒送 reboot → 沒有證據等待，banner → prompt → RX 閒置後立即確認（不等 60 s）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    wp56_arm_stale_shell(&h);
    h.inject_rx(BANNER);
    let s = h.get_state();
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(true));
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "自發重開機不起等待"
    );
    h.inject_rx(WP56_PROMPT);
    let before = wp56_tx_counts(&h);
    let start = h.clock.elapsed();
    advance_until(
        &h,
        Duration::from_millis(500),
        "自發重開機確認",
        |h| !wp56_pending(h),
    );
    let waited = (h.clock.elapsed() - start).as_secs_f64();
    assert!(
        waited < 10.0,
        "無證據等待：RX 閒置後即確認，實際 {waited} s"
    );
    assert!(wp56_tx_counts(&h).0 > before.0, "確認 probe 實際送出");
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Null
    );
}

#[test]
fn wp56_recovery_branch_clears_old_wait_without_starting_new_wait() {
    // `TestUnaffectedPaths::test_recovery_branch_does_not_start_wait`／`test_human_source_recovery_path_unchanged`
    // （`tests/test_async_reboot_evidence.py:279-302`）。

    // (1) agent reboot 2 s 內沒有 prompt → recovery 迴圈（EXPECT_REBOOT）：全程不起證據等待，恢復後仍無等待。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_ok("reboot");
    wait_tx(&h, b"reboot\n");
    advance_until(&h, Duration::from_millis(200), "reboot 收尾", |h| {
        is_done(h, &id)
    });
    assert_eq!(
        h.command_get(&id)["recovery_action"],
        PyValue::from("EXPECT_REBOOT")
    );
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("RECOVERING"));
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "recovery 分支不起等待"
    );
    wp56_arm_stale_shell(&h);
    h.inject_rx(BANNER);
    h.inject_rx(WP56_PROMPT);
    advance_until(&h, Duration::from_millis(500), "恢復 READY", |h| {
        state_of(h) == "READY"
    });
    let s = h.get_state();
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(false));
    assert_eq!(s["boot_evidence_wait_remaining_s"], PyValue::Null);

    // (2) 上一輪非同步 reboot 殘留等待時，新一輪 reboot 於送出命令前即歸零（`:6409-6411`），不延後到 TX 結算；
    // 2 s 內沒有 prompt 也不起新等待。等待期間 pending 擋 agent，故以可信 human（不受 agent gate 擋）送第二輪；
    // 不預掛 `\n` 應答，第二輪命令得不到 prompt。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    wp56_async_reboot_unarmed(&h, "reboot", false);
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Float(60.0)
    );
    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let submits = h.dev.os_submits();
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.expect_reboot = true;
        r.trusted_human = true;
        r.source = "human:cid-7".into();
    });
    assert!(
        h.dev.wait_paused(Duration::from_secs(2)),
        "第二輪 reboot TX 應停在提交前"
    );
    assert_eq!(h.dev.os_submits(), submits, "尚未 OS 提交");
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "送出前即歸零舊等待"
    );
    h.dev.release_pause();
    wait_tx(&h, b"echo a && reboot\n");
    advance_until(
        &h,
        Duration::from_millis(200),
        "第二輪 reboot 收尾",
        |h| is_done(h, &id),
    );
    let rec = h.command_get(&id);
    assert_eq!(
        rec["partial"],
        PyValue::Bool(true),
        "走 2 s 無 prompt 的 recovery 分支：{rec:?}"
    );
    assert!(rec["recovery_action"].as_str().is_some(), "{rec:?}");
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "recovery 分支不起新等待"
    );
}

#[test]
fn wp56_detach_clears_evidence_wait() {
    // `TestUnaffectedPaths::test_detach_clears_wait`（`tests/test_async_reboot_evidence.py:338-343`）：
    // 無 bridge 的 `_detach_session_locked`（`session_manager.py:2704`）歸零等待；quiet／reconfirm 照既有規則保留。
    // 有 bridge 的 drain 收斂 `_complete_drain`（`:2884-2960`）不碰 `boot_evidence_wait_until`：保留到重掛後
    // 登入確認 `confirm_ready()`（`:718`）才清；新 attach 的 probe gate 只看 quiet（`_attach_by_id` `:5032`）。

    // (1) 有 worker：拔除 → drain 收斂 DETACHED，等待保留；接著無 worker 的 clear → 歸零。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    wp56_async_reboot(&h, "reboot", false);
    h.send_control(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    h.wait_state("DETACHED");
    let s = h.get_state();
    assert_eq!(s["last_error"], PyValue::from("DEVICE_REMOVED"));
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Float(60.0),
        "有 worker 的 drain 收斂不清等待（`_complete_drain`）"
    );
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(true));
    let r = h.request(SessionRequest::Clear);
    assert_eq!(r["ok"], PyValue::Bool(true), "{r:?}");
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("DETACHED"));
    assert_eq!(s["last_error"], PyValue::from("CLEARED"));
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "無 worker 的 detach 歸零等待（`_detach_session_locked`）"
    );
    assert_eq!(
        s["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "只清等待，reconfirm 保存規則不變"
    );

    // (2) 有 worker：drain 後重插 → 新 attach 照常送登入 probe（等待不擋），成功 confirm_ready 歸零。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    wp56_async_reboot(&h, "reboot", false);
    h.send_control(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    h.wait_state("DETACHED");
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Float(60.0)
    );
    let before = wp56_tx_counts(&h);
    let h = h.attach();
    h.wait_state("READY");
    assert!(
        wp56_tx_counts(&h).0 > before.0,
        "新 attach 實際送出登入 probe"
    );
    let s = h.get_state();
    assert_eq!(s["boot_evidence_wait_remaining_s"], PyValue::Null);
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(false));
}

/// async reboot（等待 60 s 起算）後以有 worker 的 clear 讓 session 進 Attaching、開埠在途，在此窗口送入 `queue` 的事件
/// （Rust `pending_open_stop`，即 Python attach op 在途、`session.bridge is None` 的窗口）。排程：暫停在 clear 的 drain
/// 回條（`WorkerStopped`）前，改掛「下一筆 Control」暫停後放行——`request_reattach` 的 `Effect::Reattach` 由替身回送
/// `DeviceAttached`，actor 停在它之前時排入 `queue`；放行後 `device_attached` 的 OpenBridge 於 actor thread 同步執行，
/// `BridgeOpened` 落在 control lane 末端，已排入的事件（safety lane 優先、control lane FIFO）因此在開埠收斂前處理。
/// `queue` 之後、放行之前呼叫 `before_resume`（例如讓開埠失敗）。回傳暫停前的 open 次數與 TX 計數。
fn wp56_stop_while_attaching(
    h: &ActorRig,
    queue: impl FnOnce(&ActorRig),
    before_resume: impl FnOnce(&ActorRig),
) -> (usize, (usize, usize, usize)) {
    wp56_async_reboot(h, "reboot", false);
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Float(60.0)
    );
    let opens = h.dev.open_count();
    let tx = wp56_tx_counts(h);
    let receipt = h.pause_before_event("WorkerStopped");
    let clear = h.request_async(SessionRequest::Clear);
    receipt
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("clear 應進入 drain 回條");
    let attached = h.pause_before_event("Control");
    receipt.resume.send(()).expect("放行 drain 回條");
    attached
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("Reattach 應回送 DeviceAttached");
    queue(h);
    // 送入的事件須在放行前已入列。
    std::thread::sleep(Duration::from_millis(30));
    before_resume(h);
    attached.resume.send(()).expect("放行 DeviceAttached");
    let r = clear
        .recv_timeout(Duration::from_secs(5))
        .expect("clear 應收斂")
        .expect("clear 不應丟例外");
    assert_eq!(r["ok"], PyValue::Bool(true), "{r:?}");
    (opens, tx)
}

#[test]
fn wp56_release_during_attaching_clears_evidence_wait() {
    // 審查 P8-21072a2-1：Python `_finish_attach_op`（`origin/main:sw_core/session_manager.py:4339-4344`）——attach op 在途
    // 收到 release，`release_request` 分支以 `_detach_session_locked`（`:2704`）同步 detach、歸零
    // `boot_evidence_wait_until`；quiet／READY reconfirm 照既有規則保留。Rust 對應：`pending_open_stop`（kind=Release）
    // 於開埠收斂時——成功走 `drain_opened_bridge`、失敗走 `finish_pending_open_stop`——都要歸零。

    // (1) 開埠成功：bridge 立即進 drain（`drain_opened_bridge`）→ RELEASED。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let release = RefCell::new(None);
    let (opens, tx) = wp56_stop_while_attaching(
        &h,
        |h| {
            *release.borrow_mut() = Some(h.request_async(SessionRequest::Release {
                source: "cli".into(),
                reason: PyValue::Null,
            }));
        },
        |_| {},
    );
    let r = release
        .into_inner()
        .unwrap()
        .recv_timeout(Duration::from_secs(5))
        .expect("release 應收斂")
        .expect("release 不應丟例外");
    assert_eq!(r["ok"], PyValue::Bool(true), "{r:?}");
    h.wait_state("RELEASED");
    assert_eq!(
        h.dev.open_count(),
        opens + 1,
        "clear 收斂後確實重開 bridge，release 落在開埠在途窗口（`drain_opened_bridge`）"
    );
    let s = h.get_state();
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "開埠在途的 release 同步 detach 歸零等待（`_finish_attach_op` → `_detach_session_locked`）"
    );
    assert_eq!(
        s["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "只清等待，reconfirm 保存規則不變"
    );
    assert_eq!(wp56_tx_counts(&h), tx, "整段零 TX（重開的 bridge 立即 drain、不登入不 probe）");

    // (2) 開埠失敗：`finish_pending_open_stop` → RELEASED。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let release = RefCell::new(None);
    let (opens, tx) = wp56_stop_while_attaching(
        &h,
        |h| {
            *release.borrow_mut() = Some(h.request_async(SessionRequest::Release {
                source: "cli".into(),
                reason: PyValue::Null,
            }));
        },
        |h| h.dev.remove(),
    );
    let r = release
        .into_inner()
        .unwrap()
        .recv_timeout(Duration::from_secs(5))
        .expect("release 應收斂")
        .expect("release 不應丟例外");
    assert_eq!(r["ok"], PyValue::Bool(true), "{r:?}");
    h.wait_state("RELEASED");
    assert_eq!(h.dev.open_count(), opens, "開埠失敗（NotFound），未接上新 bridge");
    let s = h.get_state();
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "開埠失敗的收斂同樣歸零等待（`_finish_attach_op` 於 open 例外後亦執行）"
    );
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(true));
    assert_eq!(wp56_tx_counts(&h), tx, "整段零 TX");
}

#[test]
fn wp56_removed_during_attaching_clears_evidence_wait() {
    // 審查 P8-21072a2-1 同一缺口的拔除面：Python `_detach_by_id`（`origin/main:sw_core/session_manager.py:4462-4470`）
    // 在 `session.bridge is None`（attach op 在途）時 `_begin_drain_locked` 回 None，改以 `_detach_session_locked`
    // 同步 detach、歸零 `boot_evidence_wait_until`。Rust 對應：`pending_open_stop`（kind=Removed）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let (opens, tx) = wp56_stop_while_attaching(
        &h,
        |h| {
            h.send_control(ControlEvent::DeviceDetached {
                by_id: DEVICE_BY_ID.into(),
                reason: sw_core::mailbox::DetachReason::Removed,
            })
        },
        |_| {},
    );
    h.wait_state("DETACHED");
    assert_eq!(
        h.dev.open_count(),
        opens + 1,
        "拔除落在 clear 重開 bridge 的開埠在途窗口"
    );
    let s = h.get_state();
    assert_eq!(s["last_error"], PyValue::from("DEVICE_REMOVED"));
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "bridge 尚未接上的拔除為同步 detach，歸零等待（`:4470` → `_detach_session_locked`）"
    );
    assert_eq!(
        s["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "只清等待，reconfirm 保存規則不變"
    );
    assert_eq!(wp56_tx_counts(&h), tx, "整段零 TX");
}

#[test]
fn wp56_plain_command_no_wait_and_chained_expect_reboot_starts_wait() {
    // `test_non_reboot_command_does_not_start_wait`／`test_execute_command_reboot_path_starts_wait`／
    // `test_chained_reboot_via_handler_starts_wait`（`tests/test_async_reboot_evidence.py:304-336`）：判定掛在 reboot
    // handler，`expect_reboot` 串接命令（命令文字猜不到）與單獨 `reboot` 走同一入口。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    wp56_follow_command_runs(&h);
    let s = h.get_state();
    assert_eq!(
        s["boot_evidence_wait_remaining_s"],
        PyValue::Null,
        "一般命令不起等待"
    );
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(false));

    assert!(!sw_core::quiet_gate::is_reboot_command("sync && reboot"));
    wp56_async_reboot(&h, "sync && reboot", true);
    assert_eq!(
        h.get_state()["boot_evidence_wait_remaining_s"],
        PyValue::Float(60.0),
        "expect_reboot 串接命令同樣起算等待"
    );
    let before = wp56_tx_counts(&h);
    h.advance(Duration::from_secs(10));
    assert_eq!(wp56_tx_counts(&h), before, "串接命令後同樣不送確認 probe");
    assert!(wp56_pending(&h));
}

// ---------------------------------------------------------------------------
// WP5-3 第 1 項：`expect_reboot` 執行路由（G3；Python `origin/main:sw_core/session_manager.py:6840-6868`）
// ---------------------------------------------------------------------------

/// 串接式重開命令：`is_reboot_command()` 不猜中（不擴大猜法），只能靠 `expect_reboot` 旗標分流。
const WP53_CHAINED: &str = "echo a && reboot";

/// 是否送出過救援鍵（`_recover_after_failure` 的 CTRL_C／CTRL_D；WAL 與 PAL 兩端都查）。
fn wp53_recover_keys_sent(h: &ActorRig) -> bool {
    let wal = tx_rows(h).iter().any(|row| {
        row.get("source").and_then(PyValue::as_str) == Some("system:recover")
            || matches!(b64(row).as_slice(), b"\x03" | b"\x04")
    });
    wal || h.dev.take_tx().iter().any(|b| matches!(b, 0x03 | 0x04))
}

/// WAL 內帶 `completion_regex` 欄位的 META（Python `test_flag_wins_over_completion_regex` 斷言其不存在）。
fn wp53_completion_metas(h: &ActorRig) -> Vec<PyDict> {
    h.wal_meta_events()
        .into_iter()
        .filter(|meta| meta.get("completion_regex").is_some())
        .collect()
}

/// 對照 `tests/test_expect_reboot.py::test_flag_routes_chained_command_to_reboot_handler`：Python
/// `if expect_reboot or guessed_reboot: return self._handle_reboot_command(...)`——旗標不受命令文字限制。
/// 短 timeout、DUT 不回 prompt → reboot 分支結算為 `EXPECT_REBOOT`（partial），不得走一般逾時救援送 Ctrl-C／Ctrl-D。
#[test]
fn wp53_route_flag_uses_reboot_handler() {
    assert!(
        !sw_core::quiet_gate::is_reboot_command(WP53_CHAINED),
        "串接命令不得被猜中（不擴大猜法）"
    );
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = 1.0;
        r.expect_reboot = true;
    });
    wait_tx(&h, b"echo a && reboot\n");
    advance_until(&h, Duration::from_millis(100), "旗標命令收尾", |h| {
        is_done(h, &id)
    });
    let rec = h.command_get(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["execution_mode"], PyValue::from("line"), "{rec:?}");
    assert_eq!(rec["stdout"], PyValue::from(""), "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(true), "{rec:?}");
    assert_eq!(
        rec["recovery_action"],
        PyValue::from("EXPECT_REBOOT"),
        "{rec:?}"
    );
    assert_eq!(rec["error_code"], PyValue::Null, "{rec:?}");
    assert_eq!(rec["expect_reboot"], PyValue::Bool(true), "{rec:?}");
    assert!(
        !wp53_recover_keys_sent(&h),
        "旗標命令走 reboot 分支，不得送救援鍵"
    );
}

/// 對照 `tests/test_expect_reboot.py::test_flag_wins_over_completion_regex`：reboot 分流位於 completion pattern
/// 與 `command_completion` META 之前。假 DUT 只回 `DONE`、不回 prompt：不得因 `DONE` 正常完成，
/// 也不得寫出帶 `completion_regex` 的 META，結算為 reboot recovery。
#[test]
fn wp53_route_flag_wins_over_completion_regex() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"echo a && reboot\n", b"echo a && reboot\r\na\r\nDONE\r\n");
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = 1.0;
        r.expect_reboot = true;
        r.completion_regex = Some("(?m)^DONE\\r?$".into());
    });
    wait_tx(&h, b"echo a && reboot\n");
    advance_until(&h, Duration::from_millis(100), "旗標命令收尾", |h| {
        is_done(h, &id)
    });
    let rec = h.command_get(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(
        rec["partial"],
        PyValue::Bool(true),
        "不得依 completion_regex 正常完成：{rec:?}"
    );
    assert_eq!(
        rec["recovery_action"],
        PyValue::from("EXPECT_REBOOT"),
        "{rec:?}"
    );
    assert_eq!(rec["stdout"], PyValue::from(""), "{rec:?}");
    assert!(
        wp53_completion_metas(&h).is_empty(),
        "reboot 分流先於 command_completion META：{:?}",
        wp53_completion_metas(&h)
    );
    assert!(!wp53_recover_keys_sent(&h), "不得送救援鍵");
}

/// 無旗標對照（`tests/test_expect_reboot.py::test_without_flag_chained_command_keeps_old_behaviour`）：
/// 串接命令不被猜中 → 維持一般命令路徑；逾時走 `_recover_after_failure` 送 CTRL_C。
#[test]
fn wp53_route_without_flag_keeps_timeout_recovery() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let id = h.submit_with(WP53_CHAINED, |r| r.timeout_s = 1.0);
    wait_tx(&h, b"echo a && reboot\n");
    advance_until(&h, Duration::from_millis(100), "逾時救援收尾", |h| {
        is_done(h, &id)
    });
    let rec = h.command_get(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["error_code"], PyValue::Null, "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(true), "{rec:?}");
    assert_eq!(rec["recovery_action"], PyValue::from("CTRL_C"), "{rec:?}");
    assert_eq!(rec["expect_reboot"], PyValue::Bool(false), "{rec:?}");
    assert!(wal_tx_has(&h, b"\x03"), "一般路徑逾時送 CTRL_C");
    assert_eq!(state_of(&h), "READY");
}

/// 無旗標對照：串接命令帶 `completion_regex` 時仍依 regex 正常完成，並寫出 `command_completion` META。
#[test]
fn wp53_route_without_flag_completion_regex_completes() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"echo a && reboot\n", b"echo a && reboot\r\na\r\nDONE\r\n");
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = 1.0;
        r.completion_regex = Some("(?m)^DONE\\r?$".into());
    });
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
    assert_eq!(rec["recovery_action"], PyValue::Null, "{rec:?}");
    assert_eq!(rec["stdout"], PyValue::from("a\nDONE"), "{rec:?}");
    let metas = wp53_completion_metas(&h);
    assert_eq!(metas.len(), 1, "{metas:?}");
    assert_eq!(metas[0]["event"], PyValue::from("command_completion"));
    assert!(!wp53_recover_keys_sent(&h));
    assert_eq!(state_of(&h), "READY");
}

// ---------------------------------------------------------------------------
// WP5-3 第 2 項：reboot prompt 等待時間（G3；Python `origin/main:sw_core/session_manager.py:6394`、
// `:6448-6449`、`:6860-6864`）。旗標且非猜中 → `max(timeout_s, expected_duration_s or 0.0)`；
// 其餘（猜中的單獨 reboot）→ `min(timeout_s, 2.0)`。
// ---------------------------------------------------------------------------

const WP53_PROMPT: &[u8] = b"\r\nroot@t:/# ";

/// 送出命令後讓 OpRunner 進入 prompt 等待（期限以 FakeClock 起算，此期間時鐘不動），回傳等待起點。
fn wp53_wait_started(h: &ActorRig, tx: &[u8]) -> Duration {
    wait_tx(h, tx);
    std::thread::sleep(Duration::from_millis(150));
    h.clock.elapsed()
}

/// 以 250 ms FakeClock 步進（每步讓出 80 ms 實時，長於 RX 等待的 50 ms 時鐘切片，確保 OpRunner 觀察到每一步），
/// 直到 `cond` 成立或自 `start` 起推進滿 `limit_s`；回傳成立時距 `start` 的 FakeClock 秒數（未成立為 `None`）。
fn wp53_step_until(
    h: &ActorRig,
    start: Duration,
    limit_s: f64,
    mut cond: impl FnMut(&ActorRig) -> bool,
) -> Option<f64> {
    loop {
        let waited = (h.clock.elapsed() - start).as_secs_f64();
        if cond(h) {
            return Some(waited);
        }
        if waited >= limit_s {
            return None;
        }
        h.clock.advance(Duration::from_millis(250));
        h.send_control(ControlEvent::Tick);
        std::thread::sleep(Duration::from_millis(80));
    }
}

/// 旗標串接命令：前段 3 s 後 prompt 才回來（`timeout_s`／`expected_duration_s` 依參數）→ 正常完成。
fn wp53_assert_chained_prompt_at_three_seconds(timeout_s: f64, expected_duration_s: Option<f64>) {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"echo a && reboot\n", b"echo a && reboot\r\na\r\n");
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = timeout_s;
        r.expected_duration_s = expected_duration_s;
        r.expect_reboot = true;
    });
    let start = wp53_wait_started(&h, b"echo a && reboot\n");
    let early = wp53_step_until(&h, start, 3.0, |h| is_done(h, &id));
    assert_eq!(
        early,
        None,
        "prompt 等待期限應為 max(timeout {timeout_s}, expected {expected_duration_s:?})，不得在 3 s 前結算：{:?}",
        h.command_get(&id)
    );
    h.inject_rx(WP53_PROMPT);
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
    assert_eq!(
        rec["recovery_action"],
        PyValue::Null,
        "不得進 EXPECT_REBOOT：{rec:?}"
    );
    assert_eq!(rec["error_code"], PyValue::Null, "{rec:?}");
    assert_eq!(rec["stdout"], PyValue::from("a"), "{rec:?}");
    assert_eq!(rec["expect_reboot"], PyValue::Bool(true), "{rec:?}");
    let s = h.get_state();
    assert_eq!(
        s["state"],
        PyValue::from("READY"),
        "不得進 RECOVERING：{s:?}"
    );
    assert_eq!(s["recovering"], PyValue::Bool(false), "{s:?}");
    assert!(!wp53_recover_keys_sent(&h), "不得送救援鍵");
}

/// 對照 `tests/test_expect_reboot.py::test_chained_command_prompt_after_pre_segment_is_not_treated_as_recovery`
/// 與 `::test_pty_chained_reboot_with_flag`：timeout 6 s、prompt 3 s 後回來（> 舊的固定 2 s）仍判成功。
#[test]
fn wp53_wait_chained_prompt_after_three_seconds() {
    wp53_assert_chained_prompt_at_three_seconds(6.0, None);
}

/// `max(timeout_s, expected_duration_s)`：timeout 1 s、expected 5 s → 期限 5 s，3 s 回 prompt 仍成功
/// （對照 `::test_flag_routes_chained_command_to_reboot_handler` 的 `prompt_wait_s == 30.0`）。
#[test]
fn wp53_wait_expected_duration_extends_timeout() {
    wp53_assert_chained_prompt_at_three_seconds(1.0, Some(5.0));
}

/// `max(timeout_s, expected_duration_s)`：timeout 5 s、expected 1 s → timeout 為下限，3 s 回 prompt 仍成功。
#[test]
fn wp53_wait_timeout_remains_lower_bound() {
    wp53_assert_chained_prompt_at_three_seconds(5.0, Some(1.0));
}

/// 超出 `Duration` 範圍的期限（RPC `float(expected_duration_s)` 不設上限）：Python `deadline = monotonic() + 1e300`
/// 實質無限等待、不拋例外（`uart_io.py:2635-2648`）。Rust 須飽和而非 panic；prompt 回來即正常完成。
#[test]
fn wp53_wait_huge_expected_duration_saturates() {
    for expected in [1e300, f64::INFINITY] {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let id = h.submit_with(WP53_CHAINED, |r| {
            r.timeout_s = 1.0;
            r.expected_duration_s = Some(expected);
            r.expect_reboot = true;
        });
        let start = wp53_wait_started(&h, b"echo a && reboot\n");
        assert_eq!(
            wp53_step_until(&h, start, 3.0, |h| is_done(h, &id)),
            None,
            "expected {expected}：期限飽和為無限，不得提早結算：{:?}",
            h.command_get(&id)
        );
        h.inject_rx(WP53_PROMPT);
        let rec = h.wait_done(&id);
        assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
        assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
        assert_eq!(rec["recovery_action"], PyValue::Null, "{rec:?}");
        assert_eq!(state_of(&h), "READY");
    }
}

/// 單獨 `reboot` 帶旗標、DUT 不回 prompt：等待時間（自 prompt 等待起點起算的 FakeClock 秒數）與結算紀錄。
fn wp53_plain_reboot_flag_settle_s(timeout_s: f64) -> f64 {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_with("reboot", |r| {
        r.timeout_s = timeout_s;
        r.expected_duration_s = Some(30.0);
        r.expect_reboot = true;
    });
    let start = wp53_wait_started(&h, b"reboot\n");
    let settled = wp53_step_until(&h, start, 10.0, |h| is_done(h, &id))
        .expect("單獨 reboot 應在 10 s 內結算");
    let rec = h.command_get(&id);
    assert_eq!(rec["partial"], PyValue::Bool(true), "{rec:?}");
    assert_eq!(
        rec["recovery_action"],
        PyValue::from("EXPECT_REBOOT"),
        "{rec:?}"
    );
    assert_eq!(state_of(&h), "RECOVERING");
    settled
}

/// 對照 `tests/test_expect_reboot.py::test_flag_with_plain_reboot_keeps_two_second_prompt_wait`：猜中的單獨 reboot
/// 帶旗標時 `prompt_wait_s is None` → `min(timeout_s, 2.0)`；timeout 10 s、expected 30 s 仍約 2 s 進 recovery。
#[test]
fn wp53_wait_plain_reboot_flag_keeps_two_seconds() {
    let settled = wp53_plain_reboot_flag_settle_s(10.0);
    assert!(
        (2.0..3.0).contains(&settled),
        "單獨 reboot 維持 min(timeout, 2 s)，實際 {settled}"
    );
}

/// 同上，timeout 小於 2 s 時取 timeout（`min(1.0, 2.0)`），不受 expected 30 s 影響。
#[test]
fn wp53_wait_plain_reboot_flag_short_timeout_uses_timeout() {
    let settled = wp53_plain_reboot_flag_settle_s(1.0);
    assert!(
        (1.0..2.0).contains(&settled),
        "timeout < 2 s 時取 timeout，實際 {settled}"
    );
}

/// 對照 `tests/test_expect_reboot.py::test_chained_command_without_prompt_still_falls_to_recovery`：旗標串接命令
/// 一直沒有 prompt → 等滿 `timeout_s`（3 s，`bridge.waits == [3.0]`）才回 `EXPECT_REBOOT`，不送救援鍵。
#[test]
fn wp53_wait_chained_without_prompt_waits_full_deadline() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = 3.0;
        r.expect_reboot = true;
    });
    let start = wp53_wait_started(&h, b"echo a && reboot\n");
    let settled = wp53_step_until(&h, start, 10.0, |h| is_done(h, &id))
        .expect("旗標串接命令應在 10 s 內結算");
    assert!(
        (3.0..4.0).contains(&settled),
        "旗標串接命令應等滿 timeout 3 s，實際 {settled}"
    );
    let rec = h.command_get(&id);
    assert_eq!(rec["partial"], PyValue::Bool(true), "{rec:?}");
    assert_eq!(
        rec["recovery_action"],
        PyValue::from("EXPECT_REBOOT"),
        "{rec:?}"
    );
    assert_eq!(state_of(&h), "RECOVERING");
    assert!(!wp53_recover_keys_sent(&h), "reboot 分支不得送救援鍵");
}

/// 無旗標對照：串接命令不被猜中 → 一般命令路徑，依一般 timeout（3 s，silence 上限 min(3, 30)）送 CTRL_C，
/// 不得誤套固定兩秒的 reboot 等待。
#[test]
fn wp53_wait_chained_without_flag_uses_command_timeout() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let id = h.submit_with(WP53_CHAINED, |r| r.timeout_s = 3.0);
    let start = wp53_wait_started(&h, b"echo a && reboot\n");
    let rescued = wp53_step_until(&h, start, 10.0, |h| wal_tx_has(h, b"\x03"))
        .expect("應在 10 s 內送出 CTRL_C");
    assert!(
        (3.0..4.0).contains(&rescued),
        "無旗標串接命令依一般 timeout 3 s 救援，實際 {rescued}"
    );
    let rec = h.wait_done(&id);
    assert_eq!(rec["recovery_action"], PyValue::from("CTRL_C"), "{rec:?}");
    assert_eq!(rec["expect_reboot"], PyValue::Bool(false), "{rec:?}");
    assert_eq!(state_of(&h), "READY");
}

/// 裁決 s2 D2：passthrough 1:1 沿用 Python——`guessed_reboot = not passthrough and _is_reboot_command(...)`，
/// 故 passthrough 的 `reboot` 文字帶旗標屬「旗標且非猜中」，使用完整期限 `max(timeout_s, expected or 0)`（4 s），
/// 不是單獨 reboot 的兩秒。
#[test]
fn wp53_wait_passthrough_reboot_flag_uses_full_deadline() {
    let h = passthrough_ready(UBOOT_PASSTHROUGH_PROFILE);
    let id = h.submit_with("reboot", |r| {
        r.timeout_s = 4.0;
        r.expect_reboot = true;
    });
    let start = wp53_wait_started(&h, b"reboot\n");
    let settled = wp53_step_until(&h, start, 10.0, |h| is_done(h, &id))
        .expect("passthrough 旗標 reboot 應在 10 s 內結算");
    assert!(
        (4.0..5.0).contains(&settled),
        "passthrough 旗標 reboot 應等滿 timeout 4 s，實際 {settled}"
    );
    let rec = h.command_get(&id);
    assert_eq!(rec["partial"], PyValue::Bool(true), "{rec:?}");
    assert_eq!(
        rec["recovery_action"],
        PyValue::from("EXPECT_REBOOT"),
        "{rec:?}"
    );
    assert!(!wp53_recover_keys_sent(&h), "passthrough 不送救援鍵");
}

// ---------------------------------------------------------------------------
// WP5-3 第 3 項：旗標命令取得 actor reboot arming 與完成後 gate（G3；Python
// `origin/main:sw_core/session_manager.py:6412-6447`、`:6462-6473`）。`_handle_reboot_command` 不分旗標或猜中：
// 送出前 `invalidate_deferred("reboot")`；TX 已提交（confirmed > 0 或 unknown）後於同一寫入鎖內 `arm_boot_quiet()`；
// prompt 回來只 `clear_boot_quiet()`，不 confirm ready（#162）。
// ---------------------------------------------------------------------------

/// 旗標串接命令的 TX 停在提交前：quiet／reconfirm 不得提前 arm；放行並實際提交後兩者都成立（fence 與公開狀態）。
#[test]
fn wp53_arm_flag_after_tx_submission() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = 1.0;
        r.expect_reboot = true;
    });
    assert!(
        h.dev.wait_paused(Duration::from_secs(2)),
        "旗標命令 TX 應進入 PAL"
    );
    let s = h.get_state();
    assert_eq!(
        s["boot_quiet_remaining_s"],
        PyValue::Null,
        "TX 提交前不得 arm quiet：{s:?}"
    );
    assert_eq!(
        s["ready_reconfirm_pending"],
        PyValue::Bool(false),
        "TX 提交前不得 arm reconfirm：{s:?}"
    );
    assert!(!h.fence.with(|f| f.quiet_active || f.reconfirm_pending));
    h.dev.release_pause();
    // 審查 F14：fence 由 TxWriter 於提交的同一次 Fence 臨界區設定，actor 隨後同步 QuietState——兩者都要等到。
    h.wait_for("旗標命令 TX 提交後 arm quiet 與 reconfirm", |h| {
        let s = h.get_state();
        h.fence.with(|f| f.quiet_active && f.reconfirm_pending)
            && s["boot_quiet_remaining_s"] != PyValue::Null
            && s["ready_reconfirm_pending"] == PyValue::Bool(true)
    });
    assert!(wal_tx_has(&h, b"echo a && reboot\n"));
    advance_until(&h, Duration::from_millis(100), "旗標命令收尾", |h| {
        is_done(h, &id)
    });
    let rec = h.command_get(&id);
    assert_eq!(
        rec["recovery_action"],
        PyValue::from("EXPECT_REBOOT"),
        "{rec:?}"
    );
    assert_eq!(state_of(&h), "RECOVERING");
}

/// 對照 `tests/test_expect_reboot.py::test_chained_command_prompt_after_pre_segment_is_not_treated_as_recovery`：
/// 旗標串接命令 3 s 後 prompt 回來 → 正常完成，但只清 TX 靜默維度、`ready_reconfirm_pending` 保留（#162）；
/// 下一筆 shell agent 命令被 gate 擋為 `AUTOBOOT_QUIET`（retry 5.0），零新增 UART TX。
#[test]
fn wp53_arm_flag_prompt_keeps_reconfirm() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"echo a && reboot\n", b"echo a && reboot\r\na\r\n");
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = 6.0;
        r.expect_reboot = true;
    });
    let start = wp53_wait_started(&h, b"echo a && reboot\n");
    let early = wp53_step_until(&h, start, 3.0, |h| is_done(h, &id));
    assert_eq!(early, None, "prompt 未回不得結算：{:?}", h.command_get(&id));
    h.inject_rx(WP53_PROMPT);
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
    assert_eq!(rec["recovery_action"], PyValue::Null, "{rec:?}");
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"), "{s:?}");
    assert_eq!(s["boot_quiet_remaining_s"], PyValue::Null, "quiet 清除：{s:?}");
    assert_eq!(
        s["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "#162：prompt 回來不是 READY 再確認證據，pending 保留：{s:?}"
    );
    assert!(!h.fence.with(|f| f.quiet_active), "TX 靜默維度清除");
    assert!(h.fence.with(|f| f.reconfirm_pending), "fence reconfirm 保留");

    let submits = h.dev.os_submits();
    let _ = h.dev.take_tx();
    let next = h.request(SessionRequest::Submit(agent_submit("ls")));
    assert_eq!(next["error_code"], PyValue::from("AUTOBOOT_QUIET"), "{next:?}");
    assert_eq!(next["retry_after_s"], PyValue::from(5.0), "{next:?}");
    assert!(next.get("cmd_id").is_none(), "{next:?}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(h.dev.os_submits(), submits, "被 gate 擋下：零新增 OS 提交");
    assert!(h.dev.take_tx().is_empty(), "被 gate 擋下：零新增 UART TX");
    assert!(!wal_tx_has(&h, b"ls\n"));
}

/// 對照（`reboot_not_submitted_does_not_arm_quiet_e2e` 的旗標版）：旗標串接命令的 TX 在提交點被撤銷、零 OS 提交 →
/// 不 arm quiet／reconfirm、不進 RECOVERING（Python 只在 `confirmed > 0 or outcome == "unknown"` 時 arm）。
#[test]
fn wp53_arm_flag_not_submitted_does_not_arm() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = 1.0;
        r.expect_reboot = true;
    });
    assert!(h.dev.wait_paused(Duration::from_secs(2)));
    let submits = h.dev.os_submits();
    h.fence.with(|f| {
        // tombstone 上限 512、FIFO 淘汰（#38）：撤銷全部 rig 內可能的 op id（皆 < 512）。
        for n in 0..sw_core::tx_writer::CANCELLED_OPS_MAX as u64 {
            f.cancelled.insert(OpId(n));
        }
    });
    h.dev.release_pause();
    let rec = h.wait_done(&id);
    h.fence.with(|f| f.cancelled.clear());
    assert_eq!(rec["error_code"], PyValue::from("FLUSHED_BY_RECOVERY"), "{rec:?}");
    assert_eq!(h.dev.os_submits(), submits, "提交點被拒：零 OS 提交");
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"), "{s:?}");
    assert_eq!(s["boot_quiet_remaining_s"], PyValue::Null, "{s:?}");
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(false), "{s:?}");
    assert!(!h.fence.with(|f| f.quiet_active || f.reconfirm_pending));
    assert!(!wal_tx_has(&h, b"echo a && reboot\n"));
}

/// 出列決策（sans-IO）：旗標串接命令與猜中的 `reboot` 同樣在送出前失效 deferred 輸入（BC-02 `RebootCommand`）、
/// 登記 `reboot_arm_op`，TX 結算後再失效一次（`QuietRearm`），reboot 在途的 human 按鍵不得回放；
/// 無旗標的同一命令三者皆不發生。
#[test]
fn wp53_arm_flag_invalidates_deferred_and_registers_arm_op() {
    use sw_core::op_runner::OpSpec;

    for flag in [true, false] {
        let case = format!("expect_reboot={flag}");
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        h.attach_pty_console("c1", true);
        let e0 = h.core.generations().input_epoch;
        let mut req = agent_submit(WP53_CHAINED);
        req.expect_reboot = flag;
        let (resp, effects) = h.rpc_full(SessionRequest::Submit(req));
        assert_eq!(resp.expect("submit")["ok"], PyValue::Bool(true), "{case}");
        let op_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::StartOp {
                    grant,
                    spec: OpSpec::Command(_),
                } => Some(grant.op_id),
                _ => None,
            })
            .expect("READY 空佇列應立即出列");
        let bumped = u64::from(flag);
        assert_eq!(
            h.core.generations().input_epoch,
            e0 + bumped,
            "{case}：送出前失效（RebootCommand）"
        );
        assert_eq!(
            h.fence.with(|f| f.reboot_arm_op),
            flag.then_some(op_id),
            "{case}：TxWriter 提交點 arming 登記"
        );
        h.input("c1", b"k");
        assert_eq!(h.deferred_len("c1"), 1, "{case}：agent 命令期間按鍵進 deferred");
        let epoch = h.epoch();
        h.feed(ControlEvent::UartTxCompleted {
            epoch,
            op_id,
            confirmed_bytes: WP53_CHAINED.len() + 1,
            unknown: false,
        });
        assert_eq!(
            h.core.generations().input_epoch,
            e0 + 2 * bumped,
            "{case}：TX 結算 arm quiet 為第二個失效點"
        );
        assert_eq!(
            h.deferred_len("c1"),
            if flag { 0 } else { 1 },
            "{case}：reboot 在途期間的按鍵被清掉"
        );
        assert_eq!(
            h.public()["ready_reconfirm_pending"],
            PyValue::Bool(flag),
            "{case}"
        );
    }
}

// ---------------------------------------------------------------------------
// WP5-3 第 4 項：passthrough 旗標命令與 SC-35 的底層 TX gate（G3；裁決 s2 D2）。Python
// `origin/main:sw_core/session_manager.py:814-826` 的 `agent_gate_active()` 對 passthrough 固定回 False，
// `_push_tx_gate()`（`:778-785`）以此值發布 bridge 的 `_gate_quiet`（`uart_io.py:640` 只擋 `agent`）：
// 旗標命令照常走 `_handle_reboot_command` 並 `arm_boot_quiet()`（quiet／`ready_reconfirm_pending` 照記），
// 但 quiet／pending 不擋 passthrough 後續合法 agent TX。
// ---------------------------------------------------------------------------

/// U-Boot 的重開命令（`reset`）帶旗標：回 `=> ` 完成後，reboot 的 reconfirm 記錄仍保留（fence 與公開狀態，
/// 不以清空假裝完成 SC-35）；下一筆合法 agent 命令必須真正寫入 UART 並成功，不只是 submit accepted。
#[test]
fn wp53_passthrough_flag_followup_tx_not_gated() {
    let h = passthrough_ready(UBOOT_PASSTHROUGH_PROFILE);
    h.dev
        .on_tx_reply(b"reset\n", b"reset\r\nresetting ...\r\n=> ");
    let id = h.submit_with("reset", |r| {
        r.timeout_s = 6.0;
        r.expect_reboot = true;
    });
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
    assert_eq!(rec["recovery_action"], PyValue::Null, "{rec:?}");
    assert!(wal_tx_has(&h, b"reset\n"), "旗標命令本身已寫出");
    // Python `arm_boot_quiet()` 不分 platform：pending 由 False 翻 True；prompt 回來只 `clear_boot_quiet()`。
    assert!(
        h.fence.with(|f| f.reconfirm_pending),
        "fence 保留 reboot 的 reconfirm 記錄"
    );
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"), "{s:?}");
    assert_eq!(s["ready_reconfirm_pending"], PyValue::Bool(true), "{s:?}");

    let submits = h.dev.os_submits();
    let _ = h.dev.take_tx();
    h.dev
        .on_tx_reply(b"printenv\n", b"printenv\r\nbootcmd=x\r\n=> ");
    let next = h.submit_ok("printenv");
    let rec = h.wait_done(&next);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["error_code"], PyValue::Null, "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
    assert_eq!(rec["stdout"], PyValue::from("bootcmd=x"), "{rec:?}");
    assert!(
        h.dev.os_submits() > submits,
        "後續 agent 命令必須真正提交到 OS"
    );
    assert_eq!(
        h.dev.take_tx(),
        b"printenv\n".to_vec(),
        "UART 實際寫出後續命令"
    );
    assert!(wal_tx_has(&h, b"printenv\n"), "WAL 記錄後續命令 TX");
    assert!(!wp53_recover_keys_sent(&h), "passthrough 不送救援鍵");
    assert_eq!(state_of(&h), "READY");
}

/// 文字為 `reboot` 的旗標命令在 passthrough 不屬「猜中」（`guessed_reboot = not passthrough and ...`），
/// 等待期限為 `max(timeout_s, expected or 0)` = 6 s：prompt 3 s 後才回來仍正常完成，不得套兩秒規則。
#[test]
fn wp53_passthrough_plain_reboot_flag_uses_full_wait() {
    let h = passthrough_ready(UBOOT_PASSTHROUGH_PROFILE);
    h.dev.on_tx_reply(b"reboot\n", b"reboot\r\n");
    let id = h.submit_with("reboot", |r| {
        r.timeout_s = 6.0;
        r.expect_reboot = true;
    });
    let start = wp53_wait_started(&h, b"reboot\n");
    let early = wp53_step_until(&h, start, 3.0, |h| is_done(h, &id));
    assert_eq!(
        early,
        None,
        "prompt 未回不得結算（兩秒規則不適用 passthrough）：{:?}",
        h.command_get(&id)
    );
    h.inject_rx(b"\r\n=> ");
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    assert_eq!(rec["error_code"], PyValue::Null, "{rec:?}");
    assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
    assert_eq!(rec["recovery_action"], PyValue::Null, "{rec:?}");
    assert!(!wp53_recover_keys_sent(&h), "passthrough 不送救援鍵");
    assert_eq!(state_of(&h), "READY");
}

/// `adopt_opened_bridge` 每次 adopt 都以目前 profile 明確覆寫 fence 的 `bridge_passthrough`（Python
/// `_push_tx_gate` 每次發布都重算 `agent_gate_active()`）：passthrough 為 true；shell 即使 fence 殘留 true 也覆寫為 false。
#[test]
fn wp53_passthrough_adopt_publishes_bridge_flag() {
    let mut h = CoreHarness::new(UBOOT_PASSTHROUGH_PROFILE);
    assert!(!h.fence.with(|f| f.bridge_passthrough), "預設 false");
    h.attach_device();
    h.bridge_ok();
    assert!(
        h.fence.with(|f| f.bridge_passthrough),
        "passthrough adopt 發布 true"
    );

    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.fence.with(|f| f.bridge_passthrough = true);
    h.attach_device();
    h.bridge_ok();
    assert!(
        !h.fence.with(|f| f.bridge_passthrough),
        "shell adopt 明確覆寫為 false"
    );
}

// ---------------------------------------------------------------------------
// WP5-3 第 5 項：`command_expect_reboot` WAL META（G3；Python `origin/main:sw_core/session_manager.py:6842-6851`、
// 契約 `contracts/wal_meta_events.schema.json:63-85`）。只在旗標 true 時寫，位置在 reboot 分流與命令 UART TX 之前；
// 不分命令文字是否猜中、也不排除 passthrough（裁決 s2 D2）。
// ---------------------------------------------------------------------------

/// WAL 紀錄中隨時間變動的欄位（`seq`／`mono_ts_ns`／`wall_ts`）；其餘欄位逐位元組比對。
const WP53_DYNAMIC_WAL_KEYS: [&str; 3] = ["seq", "mono_ts_ns", "wall_ts"];

fn wp53_seq(row: &PyDict) -> i64 {
    row.get("seq")
        .and_then(PyValue::as_i64)
        .unwrap_or_else(|| panic!("WAL 紀錄缺 seq：{row:?}"))
}

/// 去除動態欄位後以 RPC_WIRE 序列化（WAL 落盤為 sort_keys，載回的鍵順序即落盤順序）。
fn wp53_static_row(row: &PyDict) -> String {
    let pairs = row
        .0
        .iter()
        .filter(|(k, _)| !WP53_DYNAMIC_WAL_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    sw_proto::pyjson::dumps(
        &PyValue::Dict(PyDict::from_pairs(pairs)),
        &sw_proto::pyjson::RPC_WIRE,
    )
}

/// 契約 `command_expect_reboot` 的完整外層紀錄（去除動態欄位）：`dir=META`、`source=system`、非 null `cmd_id`、
/// 空 payload（`len=0`、空 payload 的 CRC32 `00000000`）、`meta={"event":"command_expect_reboot","expect_reboot":true}`。
fn wp53_expected_meta_row(cmd_id: &str) -> String {
    format!(
        "{{\"cmd_id\":\"{cmd_id}\",\"com\":\"COM0\",\"crc32\":\"00000000\",\"dir\":\"META\",\"len\":0,\
         \"loss_flag\":false,\"meta\":{{\"event\":\"command_expect_reboot\",\"expect_reboot\":true}},\
         \"payload_b64\":\"\",\"source\":\"system\"}}"
    )
}

fn wp53_meta_event(row: &PyDict) -> Option<String> {
    match row.get("meta") {
        Some(PyValue::Dict(m)) => m.get("event").and_then(PyValue::as_str).map(str::to_string),
        _ => None,
    }
}

/// WAL 內 `event == command_expect_reboot` 的 META 紀錄（整筆外層紀錄）。
fn wp53_expect_reboot_rows(h: &ActorRig) -> Vec<PyDict> {
    h.wal_all_rows()
        .into_iter()
        .filter(|r| r.get("dir").and_then(PyValue::as_str) == Some("META"))
        .filter(|r| wp53_meta_event(r).as_deref() == Some("command_expect_reboot"))
        .collect()
}

/// WAL 內屬於 `cmd_id` 的紀錄（任何 dir），依寫入順序。
fn wp53_cmd_rows(h: &ActorRig, cmd_id: &str) -> Vec<PyDict> {
    h.wal_all_rows()
        .into_iter()
        .filter(|r| r.get("cmd_id").and_then(PyValue::as_str) == Some(cmd_id))
        .collect()
}

/// 旗標命令恰有一筆契約形狀的 `command_expect_reboot` META，且它是本 cmd_id 的第一筆 WAL 紀錄，
/// seq 小於本命令 TX 的 seq（送 UART 前寫入）。
fn assert_wp53_meta_before_tx(h: &ActorRig, case: &str, cmd_id: &str, tx: &[u8]) {
    let metas = wp53_expect_reboot_rows(h);
    assert_eq!(metas.len(), 1, "{case}：旗標命令恰一筆 META：{metas:?}");
    assert_eq!(
        wp53_static_row(&metas[0]),
        wp53_expected_meta_row(cmd_id),
        "{case}：META 外層紀錄須符合契約"
    );
    let rows = wp53_cmd_rows(h, cmd_id);
    let tx_rows: Vec<&PyDict> = rows
        .iter()
        .filter(|r| r.get("dir").and_then(PyValue::as_str) == Some("TX") && b64(r) == tx)
        .collect();
    assert_eq!(tx_rows.len(), 1, "{case}：本命令 TX 恰一筆：{rows:?}");
    assert!(
        wp53_seq(&metas[0]) < wp53_seq(tx_rows[0]),
        "{case}：META seq {} 須小於命令 TX seq {}",
        wp53_seq(&metas[0]),
        wp53_seq(tx_rows[0])
    );
    assert_eq!(
        wp53_seq(&rows[0]),
        wp53_seq(&metas[0]),
        "{case}：META 為本 cmd_id 的第一筆 WAL 紀錄：{rows:?}"
    );
}

/// 對照 `tests/test_expect_reboot.py::test_flag_routes_chained_command_to_reboot_handler` 的
/// `any(event == "command_expect_reboot")`：Python 於 `if expect_reboot or guessed_reboot` 分流之前寫 META，
/// 不看命令文字是否猜中，也不排除 passthrough。三個獨立 rig：串接命令、單獨 `reboot`（猜中＋旗標）、
/// passthrough 的 `reset`。
#[test]
fn wp53_meta_before_command_tx() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = 1.0;
        r.expect_reboot = true;
    });
    wait_tx(&h, b"echo a && reboot\n");
    advance_until(&h, Duration::from_millis(100), "串接旗標命令收尾", |h| {
        is_done(h, &id)
    });
    assert_eq!(
        h.command_get(&id)["recovery_action"],
        PyValue::from("EXPECT_REBOOT")
    );
    assert_wp53_meta_before_tx(&h, "串接命令", &id, b"echo a && reboot\n");

    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_with("reboot", |r| {
        r.timeout_s = 10.0;
        r.expect_reboot = true;
    });
    wait_tx(&h, b"reboot\n");
    advance_until(&h, Duration::from_millis(100), "單獨 reboot 旗標命令收尾", |h| {
        is_done(h, &id)
    });
    assert_wp53_meta_before_tx(&h, "單獨 reboot", &id, b"reboot\n");

    let h = passthrough_ready(UBOOT_PASSTHROUGH_PROFILE);
    h.dev
        .on_tx_reply(b"reset\n", b"reset\r\nresetting ...\r\n=> ");
    let id = h.submit_with("reset", |r| {
        r.timeout_s = 6.0;
        r.expect_reboot = true;
    });
    let rec = h.wait_done(&id);
    assert_eq!(rec["partial"], PyValue::Bool(false), "{rec:?}");
    assert_wp53_meta_before_tx(&h, "passthrough reset", &id, b"reset\n");
}

/// 對照 `tests/test_expect_reboot.py::test_flag_wins_over_completion_regex`：旗標＋合法 `completion_regex` 時
/// 只寫 `command_expect_reboot`，不得寫 `command_completion`（Python 的 completion META 在 reboot 分流之後）。
#[test]
fn wp53_meta_flag_suppresses_completion_meta() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"echo a && reboot\n", b"echo a && reboot\r\na\r\nDONE\r\n");
    let id = h.submit_with(WP53_CHAINED, |r| {
        r.timeout_s = 1.0;
        r.expect_reboot = true;
        r.completion_regex = Some("(?m)^DONE\\r?$".into());
    });
    wait_tx(&h, b"echo a && reboot\n");
    advance_until(&h, Duration::from_millis(100), "旗標命令收尾", |h| {
        is_done(h, &id)
    });
    let events: Vec<Option<String>> = wp53_cmd_rows(&h, &id)
        .iter()
        .filter(|r| r.get("dir").and_then(PyValue::as_str) == Some("META"))
        .map(wp53_meta_event)
        .collect();
    assert_eq!(
        events,
        vec![Some("command_expect_reboot".to_string())],
        "本 cmd_id 的 META 只有 command_expect_reboot"
    );
    assert_wp53_meta_before_tx(&h, "旗標＋completion_regex", &id, b"echo a && reboot\n");
}

/// 無旗標對照（`tests/test_expect_reboot.py::test_without_flag_chained_command_keeps_old_behaviour`、
/// `::test_plain_reboot_without_flag_is_unchanged`）：串接命令與猜中的單獨 `reboot` 都不寫 expect-reboot META；
/// 一般 completion 命令維持原本恰一筆 `command_completion` META（鍵與值不變）。
#[test]
fn wp53_meta_absent_without_flag() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let id = h.submit_with(WP53_CHAINED, |r| r.timeout_s = 1.0);
    wait_tx(&h, b"echo a && reboot\n");
    advance_until(&h, Duration::from_millis(100), "無旗標串接命令收尾", |h| {
        is_done(h, &id)
    });
    assert_eq!(h.command_get(&id)["recovery_action"], PyValue::from("CTRL_C"));
    assert!(
        wp53_expect_reboot_rows(&h).is_empty(),
        "無旗標串接命令不寫 META：{:?}",
        wp53_expect_reboot_rows(&h)
    );

    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_with("reboot", |r| r.timeout_s = 10.0);
    wait_tx(&h, b"reboot\n");
    advance_until(&h, Duration::from_millis(100), "無旗標 reboot 收尾", |h| {
        is_done(h, &id)
    });
    assert_eq!(
        h.command_get(&id)["recovery_action"],
        PyValue::from("EXPECT_REBOOT"),
        "猜中的單獨 reboot 仍走 reboot 分支"
    );
    assert!(
        wp53_expect_reboot_rows(&h).is_empty(),
        "無旗標 reboot 不寫 META：{:?}",
        wp53_expect_reboot_rows(&h)
    );

    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev
        .on_tx_reply(b"runit\n", b"runit\r\nout\r\nRC=0\r\nroot@t:/# ");
    let id = h.submit_with("runit", |r| {
        r.completion_regex = Some("(?m)^RC=0\\r?$".into())
    });
    let rec = h.wait_done(&id);
    assert_eq!(rec["stdout"], PyValue::from("out\nRC=0"), "{rec:?}");
    let metas: Vec<PyDict> = wp53_cmd_rows(&h, &id)
        .into_iter()
        .filter(|r| r.get("dir").and_then(PyValue::as_str) == Some("META"))
        .collect();
    assert_eq!(metas.len(), 1, "{metas:?}");
    assert_eq!(
        wp53_static_row(&metas[0]),
        format!(
            "{{\"cmd_id\":\"{id}\",\"com\":\"COM0\",\"crc32\":\"00000000\",\"dir\":\"META\",\"len\":0,\
             \"loss_flag\":false,\"meta\":{{\"completion_regex\":\"(?m)^RC=0\\\\r?$\",\"event\":\"command_completion\"}},\
             \"payload_b64\":\"\",\"source\":\"system\"}}"
        ),
        "一般 completion META 不變"
    );
    assert!(wp53_expect_reboot_rows(&h).is_empty());
}

/// 被 submit-time gate（尚未 READY）或 execute-time gate（agent interactive lease）拒絕的旗標命令不寫 META，且零 TX
/// （Python META 位於 `execute_command` 的 gate（`session_manager.py:6561-6592`）與 `_execute_command_inner` 的
/// operation 檢查之後）。
#[test]
fn wp53_meta_not_written_when_gated() {
    // 假 DUT 不回 prompt：登入 probe 卡住，session 停在 READY 之前（ATTACHING／ATTACHED 皆回 SESSION_NOT_READY）。
    let h = ActorRig::new(SHELL_PROFILE).attach();
    let mut req = agent_submit(WP53_CHAINED);
    req.expect_reboot = true;
    let resp = h.request(SessionRequest::Submit(req));
    assert_eq!(resp["error_code"], PyValue::from("SESSION_NOT_READY"), "{resp:?}");
    assert!(wp53_expect_reboot_rows(&h).is_empty(), "submit-time 拒絕不寫 META");
    assert!(!wal_tx_has(&h, b"echo a && reboot\n"), "submit-time 拒絕零 TX");

    let h = ActorRig::new(SHELL_PROFILE).ready();
    let open = h.request(SessionRequest::InteractiveOpen {
        owner: "agent:wp53".into(),
        timeout_s: 20.0,
        command: String::new(),
        allow_attached: false,
    });
    let iid = open["interactive_id"].as_str().unwrap().to_string();
    let id = h.submit_with(WP53_CHAINED, |r| r.expect_reboot = true);
    let rec = h.wait_done(&id);
    assert_eq!(
        rec["error_code"],
        PyValue::from("SESSION_INTERACTIVE_BUSY"),
        "{rec:?}"
    );
    assert!(wp53_expect_reboot_rows(&h).is_empty(), "execute-time 拒絕不寫 META");
    assert!(wp53_cmd_rows(&h, &id).is_empty(), "execute-time 拒絕零 WAL 紀錄");
    assert!(!wal_tx_has(&h, b"echo a && reboot\n"), "execute-time 拒絕零 TX");
    let close = h.request(SessionRequest::InteractiveClose {
        interactive_id: iid,
    });
    assert_eq!(close["ok"], PyValue::Bool(true));
}

// ---------------------------------------------------------------------------
// recover
// ---------------------------------------------------------------------------

#[test]
fn recover_ready_path_returns_prompt_timeout_recovered() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let r = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(
        keys(&r),
        vec!["ok", "error_code", "stdout", "partial", "recovery_action"]
    );
    assert_eq!(r["ok"], PyValue::Bool(true));
    assert_eq!(r["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"));
    assert_eq!(r["partial"], PyValue::Bool(true));
    assert_eq!(r["recovery_action"], PyValue::from("CTRL_C"));
    assert_eq!(r["stdout"], PyValue::from("^C"));
    assert_eq!(state_of(&h), "READY");
}

#[test]
fn recover_keys_wal_source_system_recover() {
    let profile = shell_profile_with_two_recovery_keys();
    let h = ActorRig::new(&profile).ready();
    h.dev.on_tx_reply(b"\x04", b"\r\nroot@t:/# ");
    let r = request_advancing(
        &h,
        SessionRequest::Recover {
            timeout_s: 2.0,
            force: false,
        },
        Duration::from_millis(200),
    )
    .expect("recover");
    assert_eq!(r["recovery_action"], PyValue::from("CTRL_D"));
    let rows = tx_rows(&h);
    for key in [b"\x03".as_slice(), b"\x04".as_slice()] {
        let row = rows
            .iter()
            .find(|r| b64(r) == key)
            .expect("救援鍵應有 TX WAL");
        assert_eq!(row["source"], PyValue::from("system:recover"));
    }
    // self-test probe TX：source system:self_test。
    let st = h.request(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    assert_eq!(st["classification"], PyValue::from("OK"));
    assert!(
        tx_rows(&h)
            .iter()
            .any(|r| r["source"] == PyValue::from("system:self_test"))
    );

    // ensure_ready 的密碼 TX：source system:secret、log=false → WAL 無該行。
    const LOGIN_ENV: &str = "profiles:\n  e:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: e, act_no: 1, alias: e+1, device_by_id: /s/by-id/usb-A}\n";
    let l = ActorRig::new(LOGIN_ENV);
    l.set_env("SW_T_U", "root");
    l.set_env("SW_T_P", "s3cret");
    l.dev.on_tx_reply(b"\n", b"\r\nlogin: ");
    l.dev.on_tx_reply(b"root\n", b"root\r\nPassword: ");
    l.dev.on_tx_reply(b"s3cret\n", b"\r\nroot@t:/# ");
    l.dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            format!("__READY__{token}\r\nroot@t:/# ").into_bytes()
        }),
    );
    let l = l.attach();
    l.wait_state("READY");
    let rows = tx_rows(&l);
    assert!(
        !rows.iter().any(|r| b64(r) == b"s3cret\n"),
        "密碼 TX 不得寫入 WAL"
    );
    assert!(
        !rows
            .iter()
            .any(|r| r["source"] == PyValue::from("system:secret"))
    );
    assert!(rows.iter().any(|r| b64(r) == b"root\n"));
}

#[test]
fn recover_force_timeout_after_10s() {
    // ATTACHED（nonce 未回）＋force → clear＋reattach，10 s 內未 READY → FORCE_RECOVER_TIMEOUT。
    let h = ActorRig::new(SHELL_PROFILE);
    h.dev.on_tx_reply(b"\n", b"\r\nroot@t:/# ");
    let h = h.attach();
    h.wait_state("ATTACHED");
    let r = request_advancing(
        &h,
        SessionRequest::Recover {
            timeout_s: 2.0,
            force: true,
        },
        Duration::from_millis(500),
    )
    .expect("recover");
    assert_eq!(
        keys(&r),
        vec!["ok", "error_code", "action", "recovered", "session"]
    );
    assert_eq!(r["ok"], PyValue::Bool(false));
    assert_eq!(r["error_code"], PyValue::from("FORCE_RECOVER_TIMEOUT"));
    assert_eq!(r["action"], PyValue::from("FORCE_CLEAR_REATTACH"));
    assert_eq!(r["recovered"], PyValue::Bool(false));
}

#[test]
fn recover_released() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let rel = h.request(SessionRequest::Release {
        source: "cli".into(),
        reason: PyValue::Null,
    });
    assert_eq!(rel["ok"], PyValue::Bool(true));
    h.wait_state("RELEASED");
    let r = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: true,
    });
    assert_eq!(
        keys(&r),
        vec!["ok", "released", "recommended_action", "session"]
    );
    assert_eq!(r["released"], PyValue::Bool(true));
    assert_eq!(r["recommended_action"], PyValue::from("device_attach"));
}

#[test]
fn recover_no_bridge_reattach() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(5, "Input/output error"))),
    });
    assert_eq!(pget(&h.public(), "state"), PyValue::from("DETACHED"));
    let (r, effects) = h.rpc_full(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    let r = r.unwrap();
    assert_eq!(keys(&r), vec!["ok", "recovering", "action", "session"]);
    assert_eq!(r["recovering"], PyValue::Bool(false));
    assert_eq!(r["action"], PyValue::from("REATTACH"));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::OpenBridge { .. }))
    );
}

#[test]
fn recover_attached_reprobe_not_recovered_last_error_field() {
    // SC-34：REPROBE 未恢復 → error_code SESSION_NOT_READY（不得等於 last_error）＋頂層 last_error／detail。
    let h = ActorRig::new(SHELL_PROFILE);
    h.dev.on_tx_reply(b"\n", b"\r\nroot@t:/# ");
    let h = h.attach();
    h.wait_state("ATTACHED");
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", b"\r\nroot@t:/# ");
    let r = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(
        keys(&r),
        vec![
            "ok",
            "recovering",
            "action",
            "recovered",
            "session",
            "error_code",
            "last_error",
            "last_error_detail"
        ]
    );
    assert_eq!(r["ok"], PyValue::Bool(true));
    assert_eq!(r["recovered"], PyValue::Bool(false));
    assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert_ne!(r["error_code"], PyValue::from("READY_NONCE_TIMEOUT"));
    assert_eq!(r["last_error"], PyValue::from("READY_NONCE_TIMEOUT"));
    let PyValue::Dict(session) = r["session"].clone() else {
        panic!()
    };
    assert_eq!(r["last_error_detail"], session["last_error_detail"]);
}

#[test]
fn recover_attached_reprobe_bootloader_classification() {
    let h = ActorRig::new(SHELL_PROFILE);
    h.dev.on_tx_reply(b"\n", b"\r\n=> ");
    let h = h.attach();
    h.wait_state("ATTACHED");
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", b"\r\n=> ");
    let r = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert_eq!(
        keys(&r),
        vec![
            "ok",
            "recovering",
            "action",
            "recovered",
            "session",
            "error_code",
            "last_error",
            "last_error_detail",
            "classification",
            "recommended_action",
            "matched_prompt"
        ]
    );
    assert_eq!(r["classification"], PyValue::from("BOOTLOADER"));
    assert_eq!(
        r["recommended_action"],
        PyValue::from("recover_interactive")
    );
    assert_eq!(r["matched_prompt"], PyValue::from("^=> $"));
}

#[test]
fn recover_ready_path_force_fallbacks() {
    // (a) 救援鍵皆失敗 → ATTACHED → force clear＋reattach → READY → PROMPT_TIMEOUT_FORCE_RECOVERED。
    let profile = shell_profile_with_two_recovery_keys();
    let h = ActorRig::new(&profile).ready();
    let _ = h.dev.take_tx();
    let rx = h.request_async(SessionRequest::Recover {
        timeout_s: 1.0,
        force: false,
    });
    advance_until(&h, Duration::from_millis(100), "CTRL_D 送出", |h| {
        wal_tx_has(h, b"\x04")
    });
    // 重新 attach 時的 login probe 回 prompt。
    h.dev.on_tx_reply(b"\n", b"\r\nroot@t:/# ");
    let got: RefCell<Option<Result<PyDict, PyErr>>> = RefCell::new(None);
    advance_until(&h, Duration::from_millis(100), "force 收尾", |_| {
        if let Ok(v) = rx.try_recv() {
            *got.borrow_mut() = Some(v);
        }
        got.borrow().is_some()
    });
    let r = got.into_inner().unwrap().unwrap();
    assert_eq!(
        keys(&r),
        vec!["ok", "error_code", "partial", "recovery_action", "session"]
    );
    assert_eq!(r["ok"], PyValue::Bool(true));
    assert_eq!(
        r["error_code"],
        PyValue::from("PROMPT_TIMEOUT_FORCE_RECOVERED")
    );
    assert_eq!(r["recovery_action"], PyValue::from("FORCE_CLEAR_REATTACH"));
    assert_eq!(state_of(&h), "READY");

    // (b) reattach 後 10 s 內未 READY → 回 PROMPT_TIMEOUT／NONE（L3921 附近 fall-through）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let r = request_advancing(
        &h,
        SessionRequest::Recover {
            timeout_s: 1.0,
            force: true,
        },
        Duration::from_millis(250),
    )
    .expect("recover");
    assert_eq!(
        r,
        sw_proto::pydict! { "ok" => false, "error_code" => "PROMPT_TIMEOUT", "partial" => true, "recovery_action" => "NONE" }
    );
}

#[test]
fn recover_key_refused_frozen_maps_flushed_by_recovery() {
    // #34：READY recover 的救援鍵在提交點被 Frozen／StaleEpoch／Cancelled 拒絕 → FLUSHED_BY_RECOVERY；其他 → EXCEPTION。
    type Inject = fn(&mut sw_core::tx_writer::FenceState);
    let cases: [(&str, Inject); 3] = [
        ("frozen", |f| f.frozen = true),
        ("stale", |f| f.active_epoch = Some(u64::MAX)),
        ("cancelled", |f| {
            // tombstone 上限 512、FIFO 淘汰（#38）：撤銷全部 rig 內可能的 op id（皆 < 512）。
            for n in 0..sw_core::tx_writer::CANCELLED_OPS_MAX as u64 {
                f.cancelled.insert(OpId(n));
            }
        }),
    ];
    for (name, inject) in cases {
        let h = ActorRig::new(SHELL_PROFILE).ready();
        let saved = h.fence.with(|f| f.active_epoch);
        h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
        let rx = h.request_async(SessionRequest::Recover {
            timeout_s: 1.0,
            force: false,
        });
        assert!(
            h.dev.wait_paused(Duration::from_secs(2)),
            "{name}：救援鍵應進入 PAL"
        );
        h.fence.with(inject);
        let submits = h.dev.os_submits();
        h.dev.release_pause();
        let r = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("回覆")
            .expect("ok 回應");
        assert_eq!(
            r,
            sw_proto::pydict! { "ok" => false, "error_code" => "FLUSHED_BY_RECOVERY" },
            "{name}"
        );
        assert_eq!(h.dev.os_submits(), submits, "{name}：零 TX");
        h.fence.with(|f| {
            f.frozen = false;
            f.active_epoch = saved;
            f.cancelled.clear();
        });
    }
    // 其他拒絕（WAL unhealthy）→ Python 例外穿出（framing EXCEPTION）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let rx = h.request_async(SessionRequest::Recover {
        timeout_s: 1.0,
        force: false,
    });
    assert!(h.dev.wait_paused(Duration::from_secs(2)));
    h.fence.with(|f| f.wal_unhealthy = true);
    h.dev.release_pause();
    let r = rx.recv_timeout(Duration::from_secs(5)).expect("回覆");
    let err = r.expect_err("wal_unhealthy 應為例外");
    assert!(err.message.contains("wal_unhealthy"), "{}", err.message);
}

// ---------------------------------------------------------------------------
// passthrough（SC-35；#94）
// ---------------------------------------------------------------------------

#[test]
fn passthrough_completion_regex_producer() {
    let h = passthrough_ready(OTHERS_PASSTHROUGH_PROFILE);
    h.dev.on_tx_reply(b"run\n", b"run\r\nout\r\n__RC__=0\r\n");
    let id = h.submit_with("run", |r| {
        r.completion_regex = Some("(?m)^__RC__=0\\r*$".into())
    });
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["partial"], PyValue::Bool(false));
    assert_eq!(
        rec["stdout"],
        PyValue::from(clean_text("run\r\nout\r\n__RC__=0\r"))
    );
    assert_eq!(h.dev.take_tx(), b"run\n".to_vec(), "只有命令本身的 TX");
}

#[test]
fn passthrough_usable_prompt_completion() {
    let h = passthrough_ready(UBOOT_PASSTHROUGH_PROFILE);
    h.dev
        .on_tx_reply(b"printenv\n", b"printenv\r\nbootcmd=x\r\n=> ");
    let id = h.submit_ok("printenv");
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("done"));
    assert_eq!(rec["partial"], PyValue::Bool(false));
    assert_eq!(rec["stdout"], PyValue::from("bootcmd=x"));
}

#[test]
fn passthrough_unusable_prompt_timeout_no_recovery() {
    let h = passthrough_ready(OTHERS_PASSTHROUGH_PROFILE);
    h.dev.on_tx_reply(b"ls\n", b"ls\r\nfoo\r\n");
    let id = h.submit_with("ls", |r| r.timeout_s = 1.0);
    wait_tx(&h, b"ls\n");
    advance_until(&h, Duration::from_millis(100), "逾時收尾", |h| {
        is_done(h, &id)
    });
    let rec = h.command_get(&id);
    assert_eq!(rec["error_code"], PyValue::from("PROMPT_TIMEOUT"));
    assert_eq!(rec["partial"], PyValue::Bool(true));
    assert_eq!(rec["recovery_action"], PyValue::from("NONE"));
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(
        tail["chunks"],
        PyValue::List(vec![PyValue::from(clean_text("ls\r\nfoo\r\n"))])
    );
    assert_eq!(tail["status"], PyValue::from("error"));
    assert_eq!(h.dev.take_tx(), b"ls\n".to_vec(), "不含 \\x03／\\x04");
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"));
    assert_eq!(s["last_error"], PyValue::Null);
    h.dev.on_tx_reply(b"run\n", b"run\r\n__RC__=0\r\n");
    let next = h.submit_with("run", |r| {
        r.completion_regex = Some("(?m)^__RC__=0\\r*$".into())
    });
    assert_eq!(
        h.wait_done(&next)["status"],
        PyValue::from("done"),
        "之後排隊命令照常執行"
    );
}

#[test]
fn i309_background_capture_waits_for_queued_rx_before_finalizing() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 1.0\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-tail-race";
    let reply = format!("{command}\r\nEARLY-RX\r\nroot@t:/# ");
    h.dev
        .on_tx_reply(format!("{command}\n").as_bytes(), reply.as_bytes());
    let id = h.submit_with(command, |req| req.mode = "background".to_string());
    assert_eq!(h.wait_done(&id)["status"], PyValue::from("done"));

    let initial = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(initial["status"], PyValue::from("active"));
    let initial_last_seq = initial["last_seq"].clone();
    let watermark_before = h.rx.watermark();
    let data_before = h.actor_probe().data_items();

    let pause = h.pause_before_event("Request");
    let barrier = h.request_async(SessionRequest::GetState);
    pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已停在 GetState dispatch 屏障");

    h.dev.push_rx(b"LATE-QUEUED-RX\r\n");
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.rx.watermark() <= watermark_before || h.data_backlog() == 0 {
        assert!(Instant::now() < deadline, "reader RX 尚未入列");
        std::thread::yield_now();
    }

    // Reader 已更新 watermark 並成功送入 data lane；FakeClock 越過 quiet window，
    // actor 恢復後會先處理到期 Tick。此交錯不得讓 Tick 封掉尚未結算的 RX。
    h.clock.advance(Duration::from_secs(2));
    pause.resume.try_send(()).expect("解除 actor dispatch 屏障");
    barrier
        .recv_timeout(Duration::from_secs(5))
        .expect("GetState 屏障已回覆")
        .expect("GetState RPC 成功");

    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= data_before {
        assert!(Instant::now() < deadline, "actor 尚未結算 reader RX");
        std::thread::yield_now();
    }

    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    let chunks = match &tail["chunks"] {
        PyValue::List(chunks) => chunks,
        other => panic!("result-tail chunks 應為 list：{other:?}"),
    };
    let text = chunks
        .iter()
        .map(|chunk| chunk.as_str().expect("capture chunk 為文字"))
        .collect::<String>();
    assert!(
        text.contains("LATE-QUEUED-RX"),
        "Tick 前已入列的 RX 必須先併入 capture：{tail:?}"
    );
    assert_eq!(tail["status"], PyValue::from("active"));
    assert_ne!(tail["last_seq"], initial_last_seq);
    let late_rx_seq = h
        .wal_all_rows()
        .into_iter()
        .find(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("RX")
                && b64(row) == b"LATE-QUEUED-RX\r\n"
        })
        .and_then(|row| row.get("seq").cloned())
        .expect("WAL 已記錄 late RX seq");
    assert_eq!(tail["last_seq"], late_rx_seq);

    h.advance(Duration::from_secs(2));
    let mut final_tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    if final_tail["status"] != PyValue::from("done") {
        assert!(
            h.rx
                .wait_for_reader_finalize_for_test(Duration::from_secs(5)),
            "reader 結束在途 read 後應喚醒 actor 收尾"
        );
        final_tail = h.request(SessionRequest::ResultTail {
            cmd_id: id,
            from_chunk: 0,
            limit: 10,
        });
    }
    assert_eq!(final_tail["status"], PyValue::from("done"));
    assert_eq!(final_tail["last_seq"], late_rx_seq);
}

#[test]
fn i309_background_capture_waits_for_rx_inflight_before_finalizing() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 1.0\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-inflight-race";
    let reply = format!("{command}\r\nEARLY-RX\r\nroot@t:/# ");
    h.dev
        .on_tx_reply(format!("{command}\n").as_bytes(), reply.as_bytes());
    let id = h.submit_with(command, |req| req.mode = "background".to_string());
    assert_eq!(h.wait_done(&id)["status"], PyValue::from("done"));

    let initial = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(initial["status"], PyValue::from("active"));
    let initial_last_seq = initial["last_seq"].clone();
    let initial_data_items = h.actor_probe().data_items();
    let late_bytes = b"LATE-INFLIGHT-RX\r\n";
    let (entered_tx, entered_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    h.rx
        .set_before_watermark_hook_for_test(Some(Arc::new(move |data| {
            if data
                .windows(b"LATE-INFLIGHT-RX".len())
                .any(|window| window == b"LATE-INFLIGHT-RX")
            {
                let _ = entered_tx.send(());
                let _ = resume_rx.recv_timeout(Duration::from_secs(5));
            }
        })));

    h.clock.advance(Duration::from_millis(900));
    h.dev.push_rx(late_bytes);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已在 WAL 寫入後、watermark 發布前暫停");
    let late_rx_row = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(row) = h.wal_all_rows().into_iter().find(|row| {
                row.get("dir").and_then(PyValue::as_str) == Some("RX")
                    && b64(row) == late_bytes
            }) {
                break row;
            }
            assert!(Instant::now() < deadline, "WAL 尚未記錄受控的 late RX");
            std::thread::yield_now();
        }
    };
    let late_rx_seq = late_rx_row
        .get("seq")
        .cloned()
        .expect("WAL 已記錄 late RX seq");

    h.clock.advance(Duration::from_millis(100));
    h.send_control(ControlEvent::Tick);
    let tick_tail_rx = h.request_async(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    let (shutdown_gate_tx, shutdown_gate_rx) = bounded(1);
    h.send_control(ControlEvent::ShutdownGate {
        reply: shutdown_gate_tx,
    });
    let tick_tail_before_release = tick_tail_rx
        .recv_timeout(Duration::from_secs(1))
        .ok()
        .and_then(Result::ok);
    let shutdown_gate_before_release = shutdown_gate_rx
        .recv_timeout(Duration::from_secs(1))
        .ok()
        .and_then(Result::ok);
    resume_tx.send(()).expect("解除 reader 的受控暫停");
    let tick_tail = match tick_tail_before_release.clone() {
        Some(tail) => tail,
        None => tick_tail_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reader 結算後 Tick 與 result-tail 完成")
            .expect("result-tail RPC 成功"),
    };
    let _shutdown_gate = shutdown_gate_before_release
        .clone()
        .or_else(|| {
            shutdown_gate_rx
                .recv_timeout(Duration::from_secs(5))
                .ok()
                .and_then(Result::ok)
        })
        .expect("reader 解除後 ShutdownGate 完成");

    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= initial_data_items {
        assert!(Instant::now() < deadline, "actor 尚未結算 late RX");
        std::thread::yield_now();
    }
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    let chunks = match &tail["chunks"] {
        PyValue::List(chunks) => chunks,
        other => panic!("result-tail chunks 應為 list：{other:?}"),
    };
    let text = chunks
        .iter()
        .map(|chunk| chunk.as_str().expect("capture chunk 為文字"))
        .collect::<String>();
    assert!(
        tick_tail_before_release.is_some(),
        "reader 暫停期間 result-tail 必須仍可由 actor 回覆"
    );
    assert!(
        shutdown_gate_before_release.is_some(),
        "reader 暫停期間 ShutdownGate 必須仍可由 actor 回覆"
    );
    assert_eq!(
        tick_tail["status"],
        PyValue::from("active"),
        "截止時的 Tick 不得在 reader 接收中封口"
    );
    assert!(text.contains("LATE-INFLIGHT-RX"), "capture 遺漏 late RX：{tail:?}");
    assert_ne!(tail["last_seq"], initial_last_seq);
    assert_eq!(tail["last_seq"], PyValue::from(late_rx_seq.as_i64().unwrap()));
    assert_eq!(tail["status"], PyValue::from("active"));

    h.clock.advance(Duration::from_millis(900));
    h.send_control(ControlEvent::Tick);
    let before_extended_deadline = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(
        before_extended_deadline["status"],
        PyValue::from("active"),
        "late RX 必須把 quiet window 延長至其接收時間後 1 秒"
    );
    h.clock.advance(Duration::from_millis(200));
    h.send_control(ControlEvent::Tick);
    let mut after_extended_deadline = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    if after_extended_deadline["status"] != PyValue::from("done") {
        assert!(
            h.rx
                .wait_for_reader_finalize_for_test(Duration::from_secs(5)),
            "reader 結束在途 read 後應喚醒 actor 收尾"
        );
        after_extended_deadline = h.request(SessionRequest::ResultTail {
            cmd_id: id,
            from_chunk: 0,
            limit: 10,
        });
    }
    assert_eq!(after_extended_deadline["status"], PyValue::from("done"));
    assert_eq!(
        after_extended_deadline["last_seq"],
        PyValue::from(late_rx_seq.as_i64().unwrap())
    );
}

#[test]
fn i309_zero_quiet_window_keeps_rx_received_before_terminal_while_watermark_is_paused() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 0.0\n",
    );
    assert_eq!(profile_of(&profile).template.quiet_window_s, 0.0);
    let h = ActorRig::new(&profile).ready();
    let command = "i309-zero-quiet-window";
    let wait_start = h.rx.regex_wait_starts_for_test();
    let id = h.submit_with(command, |req| {
        req.mode = "background".to_string();
        req.timeout_s = 0.1;
    });
    h.wait_running(&id);
    wait_tx(&h, format!("{command}\n").as_bytes());
    h.wait_for("背景命令開始等待 prompt", |h| {
        h.rx.regex_wait_starts_for_test() > wait_start
    });

    let rx_bytes = b"RX-BEFORE-TERMINAL\r\n";
    let (entered_tx, entered_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    h.rx
        .set_before_watermark_hook_for_test(Some(Arc::new(move |data| {
            if data.windows(b"RX-BEFORE-TERMINAL".len())
                .any(|window| window == b"RX-BEFORE-TERMINAL")
            {
                let _ = entered_tx.send(());
                let _ = resume_rx.recv_timeout(Duration::from_secs(5));
            }
        })));

    h.dev.push_rx(rx_bytes);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已在 WAL 寫入後、watermark 發布前暫停");
    let received_at = h.clock.mono_ns();
    let rx_seq = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(row) = h.wal_all_rows().into_iter().find(|row| {
                row.get("dir").and_then(PyValue::as_str) == Some("RX") && b64(row) == rx_bytes
            }) {
                break row
                    .get("seq")
                    .and_then(PyValue::as_i64)
                    .expect("WAL 已記錄 RX seq");
            }
            assert!(Instant::now() < deadline, "WAL 尚未記錄受控 RX");
            std::thread::yield_now();
        }
    };

    advance_until(&h, Duration::from_millis(100), "背景命令逾時 OpFinished", |h| {
        is_done(h, &id)
    });
    let command_result = h.command_get(&id);
    assert_ne!(command_result["done_at"], PyValue::Null, "OpFinished 已處理");
    let terminal_tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(terminal_tail["status"], PyValue::from("active"));

    let data_before_release = h.actor_probe().data_items();
    resume_tx.send(()).expect("解除 reader 的受控暫停");
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= data_before_release {
        assert!(Instant::now() < deadline, "actor 尚未 dispatch 受控 RX");
        std::thread::yield_now();
    }

    let before_due_tick = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    let chunks = match &before_due_tick["chunks"] {
        PyValue::List(chunks) => chunks,
        other => panic!("result-tail chunks 應為 list：{other:?}"),
    };
    let text = chunks
        .iter()
        .map(|chunk| chunk.as_str().expect("capture chunk 為文字"))
        .collect::<String>();
    assert!(
        text.contains("RX-BEFORE-TERMINAL"),
        "終態前 reader 已接收的 RX 必須保留：{before_due_tick:?}"
    );
    assert_eq!(before_due_tick["last_seq"], PyValue::from(rx_seq));
    assert!(received_at < h.clock.mono_ns(), "受控 RX 時間早於 OpFinished");

    h.advance(Duration::from_millis(1));
    settle_pending_capture_finalize(&h);
    let after_due_tick = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(
        after_due_tick["status"],
        PyValue::from("error"),
        "quiet window 到期後 capture 應收尾；command={command_result:?}, tail={after_due_tick:?}"
    );
    assert_eq!(after_due_tick["last_seq"], PyValue::from(rx_seq));
}

#[test]
fn i309_zero_quiet_window_keeps_rx_with_terminal_timestamp_while_watermark_is_paused() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 0.0\n",
    );
    assert_eq!(profile_of(&profile).template.quiet_window_s, 0.0);
    let h = ActorRig::new(&profile).ready();
    let command = "i309-zero-quiet-window-same-time";
    let finished_pause = h.pause_before_event("OpFinished");
    let id = h.submit_with(command, |req| {
        req.mode = "background".to_string();
        req.timeout_s = 0.0;
    });
    h.wait_running(&id);
    wait_tx(&h, format!("{command}\n").as_bytes());
    finished_pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已暫停在 OpFinished 分派前");

    let rx_bytes = b"RX-SAME-TIME-BEFORE-TERMINAL\r\n";
    let (entered_tx, entered_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    h.rx
        .set_before_watermark_hook_for_test(Some(Arc::new(move |data| {
            if data
                .windows(b"RX-SAME-TIME-BEFORE-TERMINAL".len())
                .any(|window| window == b"RX-SAME-TIME-BEFORE-TERMINAL")
            {
                let _ = entered_tx.send(());
                let _ = resume_rx.recv_timeout(Duration::from_secs(5));
            }
        })));

    h.dev.push_rx(rx_bytes);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已在 WAL 寫入後、watermark 發布前暫停");
    let received_at = h.clock.mono_ns();
    let rx_wal_seq = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(row) = h.wal_all_rows().into_iter().find(|row| {
                row.get("dir").and_then(PyValue::as_str) == Some("RX") && b64(row) == rx_bytes
            }) {
                break row
                    .get("seq")
                    .and_then(PyValue::as_i64)
                    .expect("WAL 已記錄 RX seq");
            }
            assert!(Instant::now() < deadline, "WAL 尚未記錄受控 RX");
            std::thread::yield_now();
        }
    };

    finished_pause.resume.send(()).expect("解除 actor 的受控暫停");
    let command_result = h.wait_done(&id);
    assert_eq!(h.clock.mono_ns(), received_at, "OpFinished 與 RX 使用同一單調時間");
    assert_ne!(command_result["done_at"], PyValue::Null, "OpFinished 已處理");
    let terminal_tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(terminal_tail["status"], PyValue::from("active"));

    let data_before_release = h.actor_probe().data_items();
    resume_tx.send(()).expect("解除 reader 的受控暫停");
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items() <= data_before_release {
        assert!(Instant::now() < deadline, "actor 尚未 dispatch 受控 RX");
        std::thread::yield_now();
    }

    let included_tail = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    let chunks = match &included_tail["chunks"] {
        PyValue::List(chunks) => chunks,
        other => panic!("result-tail chunks 應為 list：{other:?}"),
    };
    let text = chunks
        .iter()
        .map(|chunk| chunk.as_str().expect("capture chunk 為文字"))
        .collect::<String>();
    assert!(
        text.contains("RX-SAME-TIME-BEFORE-TERMINAL"),
        "與 OpFinished 同一時間、但在終態前已記錄的 RX 必須保留：{included_tail:?}"
    );
    assert_eq!(included_tail["last_seq"], PyValue::from(rx_wal_seq));
    assert_eq!(included_tail["status"], PyValue::from("active"));

    h.advance(Duration::from_millis(1));
    settle_pending_capture_finalize(&h);
    let terminal_capture = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(terminal_capture["status"], PyValue::from("error"));
    assert_eq!(terminal_capture["last_seq"], PyValue::from(rx_wal_seq));
}

#[test]
fn i309_zero_quiet_window_keeps_rx_sequence_issued_before_wal_and_terminal_snapshot() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 0.0\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-receipt-seq-before-wal";
    let finished_pause = h.pause_before_event("OpFinished");
    let id = h.submit_with(command, |req| {
        req.mode = "background".to_string();
        req.timeout_s = 0.0;
    });
    h.wait_running(&id);
    wait_tx(&h, format!("{command}\n").as_bytes());
    finished_pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已停在 OpFinished 分派前");

    let rx_bytes = b"RX-SEQ-BEFORE-WAL-AND-TERMINAL\r\n";
    let sequence_before_rx = h.rx.received_sequence_for_test();
    let data_before = h.actor_probe().data_items();
    let (entered_tx, entered_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    h.rx
        .set_before_wal_hook_for_test(Some(Arc::new(move |data| {
            if data == rx_bytes {
                let _ = entered_tx.send(());
                let _ = resume_rx.recv_timeout(Duration::from_secs(5));
            }
        })));
    h.dev.push_rx(rx_bytes);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已在接收後、WAL append 前暫停");
    let sequence_before_wal = h.rx.received_sequence_for_test();

    finished_pause
        .resume
        .send(())
        .expect("解除 actor 的 OpFinished 屏障");
    let command_result = h.wait_done(&id);
    assert_ne!(command_result["done_at"], PyValue::Null, "命令已進入終態");
    resume_tx.send(()).expect("解除 reader 的 WAL 屏障");

    let tail = i309_tail_after_reader_dispatch(&h, &id, data_before);
    let text = i309_tail_text(&tail);
    let rx_wal_seq = i309_rx_wal_seq(&h, rx_bytes);
    assert!(text.contains("RX-SEQ-BEFORE-WAL-AND-TERMINAL"), "RX 遺失：{tail:?}");
    assert_eq!(tail["last_seq"], PyValue::from(rx_wal_seq));
    assert_eq!(tail["status"], PyValue::from("error"));
    assert_eq!(sequence_before_wal, sequence_before_rx + 1);
}

#[test]
fn i309_zero_quiet_window_uses_rx_sequence_snapshot_after_terminal_time() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 0.0\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-terminal-time-before-rx-snapshot";
    let finished_pause = h.pause_before_event("OpFinished");
    let id = h.submit_with(command, |req| {
        req.mode = "background".to_string();
        req.timeout_s = 0.0;
    });
    h.wait_running(&id);
    wait_tx(&h, format!("{command}\n").as_bytes());
    finished_pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已停在 OpFinished 分派前");

    let (terminal_entered_tx, terminal_entered_rx) = bounded(1);
    let (terminal_resume_tx, terminal_resume_rx) = bounded(1);
    h.rx
        .set_before_terminal_snapshot_hook_for_test(Some(Arc::new(move || {
            let _ = terminal_entered_tx.send(());
            let _ = terminal_resume_rx.recv_timeout(Duration::from_secs(5));
        })));
    finished_pause
        .resume
        .send(())
        .expect("解除 actor 的 OpFinished 分派屏障");
    terminal_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已取得終態時間並停在接收序號快照前");
    let terminal_at = h.clock.mono_ns();
    h.clock.advance(Duration::from_millis(1));

    let rx_bytes = b"RX-AFTER-TERMINAL-TIME-BEFORE-SNAPSHOT\r\n";
    let sequence_before_rx = h.rx.received_sequence_for_test();
    let data_before = h.actor_probe().data_items();
    let (entered_tx, entered_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    h.rx
        .set_before_wal_hook_for_test(Some(Arc::new(move |data| {
            if data == rx_bytes {
                let _ = entered_tx.send(());
                let _ = resume_rx.recv_timeout(Duration::from_secs(5));
            }
        })));
    h.dev.push_rx(rx_bytes);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已取得 RX 序號並在 WAL append 前暫停");
    let sequence_before_snapshot = h.rx.received_sequence_for_test();
    assert!(h.clock.mono_ns() > terminal_at, "受控 RX 時間晚於終態時間");

    terminal_resume_tx
        .send(())
        .expect("解除 actor 的終態序號快照屏障");
    let command_result = h.wait_done(&id);
    assert_ne!(command_result["done_at"], PyValue::Null, "命令已進入終態");
    resume_tx.send(()).expect("解除 reader 的 WAL 屏障");

    let tail = i309_tail_after_reader_dispatch(&h, &id, data_before);
    let text = i309_tail_text(&tail);
    let rx_wal_seq = i309_rx_wal_seq(&h, rx_bytes);
    assert!(text.contains("RX-AFTER-TERMINAL-TIME-BEFORE-SNAPSHOT"), "RX 遺失：{tail:?}");
    assert_eq!(tail["last_seq"], PyValue::from(rx_wal_seq));
    assert_eq!(tail["status"], PyValue::from("error"));
    assert_eq!(sequence_before_snapshot, sequence_before_rx + 1);
}

#[test]
fn i309_zero_quiet_window_excludes_same_time_rx_issued_after_terminal_snapshot() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 0.0\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-same-time-after-terminal-snapshot";
    let id = h.submit_with(command, |req| {
        req.mode = "background".to_string();
        req.timeout_s = 0.0;
    });
    h.wait_running(&id);
    wait_tx(&h, format!("{command}\n").as_bytes());
    let command_result = h.wait_done(&id);
    assert_ne!(command_result["done_at"], PyValue::Null, "命令已進入終態");
    // 此 capture 在終態前沒有納入任何 RX；last_seq 使用無 RX 的 0 sentinel，不能引用 TX WAL。
    let terminal_last_seq = 0_i64;
    let terminal_at = h.clock.mono_ns();

    let rx_bytes = b"RX-SAME-TIME-AFTER-TERMINAL-SNAPSHOT\r\n";
    let sequence_before_rx = h.rx.received_sequence_for_test();
    let data_before = h.actor_probe().data_items();
    let (entered_tx, entered_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    h.rx
        .set_before_wal_hook_for_test(Some(Arc::new(move |data| {
            if data == rx_bytes {
                let _ = entered_tx.send(());
                let _ = resume_rx.recv_timeout(Duration::from_secs(5));
            }
        })));
    h.dev.push_rx(rx_bytes);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已在接收後、WAL append 前暫停");
    let sequence_after_terminal = h.rx.received_sequence_for_test();
    assert_eq!(h.clock.mono_ns(), terminal_at, "受控 RX 與終態時間相同");
    resume_tx.send(()).expect("解除 reader 的 WAL 屏障");

    let tail = i309_tail_after_reader_dispatch(&h, &id, data_before);
    let text = i309_tail_text(&tail);
    assert!(!text.contains("RX-SAME-TIME-AFTER-TERMINAL-SNAPSHOT"), "終態後 RX 不得收入：{tail:?}");
    assert_eq!(tail["last_seq"], PyValue::from(terminal_last_seq));
    assert_eq!(tail["status"], PyValue::from("error"));
    assert_eq!(sequence_after_terminal, sequence_before_rx + 1);
}

#[test]
fn i309_terminal_snapshot_waits_for_rx_publication() {
    fn snapshot_before_sequence_excludes_previously_timestamped_rx() {
        let profile = SHELL_PROFILE.replace(
            "    timeout_s: 2.0\n",
            "    timeout_s: 2.0\n    quiet_window_s: 0.0\n",
        );
        let h = ActorRig::new(&profile).ready();
        let command = "i309-snapshot-before-sequence";
        let finished_pause = h.pause_before_event("OpFinished");
        let id = h.submit_with(command, |req| {
            req.mode = "background".to_string();
            req.timeout_s = 0.0;
        });
        h.wait_running(&id);
        wait_tx(&h, format!("{command}\n").as_bytes());
        finished_pause
            .entered
            .recv_timeout(Duration::from_secs(5))
            .expect("actor 已停在 OpFinished 分派前");

        let rx_bytes = b"RX-TIME-BEFORE-SNAPSHOT-SEQUENCE\r\n";
        let (reader_entered_tx, reader_entered_rx) = bounded(1);
        let (resume_reader_tx, resume_reader_rx) = bounded(1);
        h.rx
            .set_before_receive_sequence_hook_for_test(Some(Arc::new(move |data| {
                if data == rx_bytes {
                    let _ = reader_entered_tx.send(());
                    let _ = resume_reader_rx.recv_timeout(Duration::from_secs(5));
                }
            })));
        let (terminal_entered_tx, terminal_entered_rx) = bounded(1);
        let (resume_terminal_tx, resume_terminal_rx) = bounded(1);
        h.rx
            .set_before_terminal_snapshot_hook_for_test(Some(Arc::new(move || {
                let _ = terminal_entered_tx.send(());
                let _ = resume_terminal_rx.recv_timeout(Duration::from_secs(5));
            })));
        let (snapshot_entered_tx, snapshot_entered_rx) = bounded(1);
        let (resume_snapshot_tx, resume_snapshot_rx) = bounded(1);
        h.rx
            .set_after_terminal_snapshot_hook_for_test(Some(Arc::new(move || {
                let _ = snapshot_entered_tx.send(());
                let _ = resume_snapshot_rx.recv_timeout(Duration::from_secs(5));
            })));

        let sequence_before_rx = h.rx.received_sequence_for_test();
        let data_before = h.actor_probe().data_items();
        h.dev.push_rx(rx_bytes);
        reader_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reader 已取得時間並停在接收序號前");
        let received_at = h.clock.mono_ns();
        h.clock.advance(Duration::from_millis(1));
        finished_pause
            .resume
            .send(())
            .expect("解除 actor 的 OpFinished 屏障");
        terminal_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reader 仍停在接收序號前時，actor 已到終態快照");
        let terminal_at = h.clock.mono_ns();
        resume_terminal_tx
            .send(())
            .expect("允許 actor 在 reader 發出序號前取得快照");

        let snapshot_taken_while_reader_paused =
            snapshot_entered_rx.recv_timeout(Duration::from_millis(250)).is_ok();
        if !snapshot_taken_while_reader_paused {
            resume_reader_tx
                .send(())
                .expect("修前路徑需先放行 reader，避免快照等待造成測試掛住");
            snapshot_entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("reader 放行後 actor 應完成終態快照");
        }

        let terminal_receive_seq = h.rx.received_sequence_for_test();
        // 受控 RX 尚未取得接收序號，沒有 RX 被 capture 收錄。
        let terminal_last_seq = 0_i64;
        resume_snapshot_tx
            .send(())
            .expect("解除 actor 的終態快照屏障");
        let command_result = h.wait_done(&id);
        assert_ne!(command_result["done_at"], PyValue::Null, "命令已進入終態");
        if snapshot_taken_while_reader_paused {
            resume_reader_tx
                .send(())
                .expect("解除 reader 的接收序號屏障");
        }

        let tail = i309_tail_after_reader_dispatch(&h, &id, data_before);
        let text = i309_tail_text(&tail);
        let rx_wal_seq = i309_rx_wal_seq(&h, rx_bytes);
        assert!(received_at < terminal_at, "受控 RX 時間早於終態時間");
        assert!(
            snapshot_taken_while_reader_paused,
            "非阻塞終態快照應在 reader 停於接收序號前時完成"
        );
        assert_eq!(
            terminal_receive_seq, sequence_before_rx,
            "快照先於 reader 發出 RX 序號"
        );
        assert!(
            !text.contains("RX-TIME-BEFORE-SNAPSHOT-SEQUENCE"),
            "零秒窗口應排除時間早於終態、但序號晚於快照的 RX：{tail:?}"
        );
        assert_eq!(tail["last_seq"], PyValue::from(terminal_last_seq));
        assert!(rx_wal_seq > terminal_last_seq, "排除 RX 的 WAL seq 應晚於最後納入的 RX");
        assert_ne!(tail["last_seq"], PyValue::from(rx_wal_seq));
        assert_eq!(tail["status"], PyValue::from("error"));
    }

    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 0.0\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-time-before-sequence";
    let finished_pause = h.pause_before_event("OpFinished");
    let id = h.submit_with(command, |req| {
        req.mode = "background".to_string();
        req.timeout_s = 0.0;
    });
    h.wait_running(&id);
    wait_tx(&h, format!("{command}\n").as_bytes());
    finished_pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已停在 OpFinished 分派前");

    let rx_bytes = b"RX-TIME-BEFORE-TERMINAL-SEQUENCE\r\n";
    let received_at = h.clock.mono_ns();
    let wal_pause = h.pause_next_wal_write_for_test();
    let (terminal_attempt_tx, terminal_attempt_rx) = bounded(1);
    let (resume_terminal_tx, resume_terminal_rx) = bounded(1);
    let (snapshot_entered_tx, snapshot_entered_rx) = bounded(1);
    let (resume_snapshot_tx, resume_snapshot_rx) = bounded(1);
    h.rx
        .set_before_terminal_snapshot_hook_for_test(Some(Arc::new(move || {
            let _ = terminal_attempt_tx.send(());
            let _ = resume_terminal_rx.recv_timeout(Duration::from_secs(5));
        })));
    h.rx
        .set_after_terminal_snapshot_hook_for_test(Some(Arc::new(move || {
            let _ = snapshot_entered_tx.send(());
            let _ = resume_snapshot_rx.recv_timeout(Duration::from_secs(5));
        })));

    let sequence_before_rx = h.rx.received_sequence_for_test();
    let data_before = h.actor_probe().data_items();
    h.dev.push_rx(rx_bytes);
    assert!(
        wal_pause.wait_paused(Duration::from_secs(5)),
        "reader 已在 WAL 成功寫入後、append 返回前暫停"
    );
    let sequence_before_snapshot = h.rx.received_sequence_for_test();
    let rx_wal_seq = i309_rx_wal_seq(&h, rx_bytes);
    h.clock.advance(Duration::from_millis(1));
    finished_pause
        .resume
        .send(())
        .expect("解除 actor 的 OpFinished 屏障");
    terminal_attempt_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 停在 WAL append 時，actor 已進入終態快照");
    let terminal_at = h.clock.mono_ns();
    resume_terminal_tx
        .send(())
        .expect("允許 actor 讀取終態接收序號");
    let snapshot_taken_while_wal_paused =
        snapshot_entered_rx.recv_timeout(Duration::from_millis(250)).is_ok();
    let state_response_rx = h.request_async(SessionRequest::GetState);
    resume_snapshot_tx
        .send(())
        .expect("解除 actor 的終態 snapshot 屏障");
    let state_response_while_wal_paused =
        state_response_rx.recv_timeout(Duration::from_millis(250)).ok();
    let actor_progressed_while_wal_paused = snapshot_taken_while_wal_paused
        && state_response_while_wal_paused.is_some()
        && is_done(&h, &id);
    if !actor_progressed_while_wal_paused {
        wal_pause.release();
    }
    let state_response = match state_response_while_wal_paused {
        Some(response) => response,
        None => state_response_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("WAL append 放行後 GetState RPC 應完成"),
    };
    state_response.expect("GetState RPC 成功");
    assert_ne!(h.wait_done(&id)["done_at"], PyValue::Null, "命令已進入終態");
    wal_pause.release();

    let tail = i309_tail_after_reader_dispatch(&h, &id, data_before);
    let text = i309_tail_text(&tail);
    assert_eq!(
        sequence_before_snapshot, sequence_before_rx + 1,
        "reader 在 WAL append 前已發出受控接收序號"
    );
    assert!(snapshot_taken_while_wal_paused, "actor 應在 WAL append 暫停時完成快照");
    assert!(
        actor_progressed_while_wal_paused,
        "WAL append 暫停時 actor 仍須結算命令並處理其他請求"
    );
    assert!(received_at < terminal_at, "受控 RX 時間早於終態");
    assert!(
        text.contains("RX-TIME-BEFORE-TERMINAL-SEQUENCE"),
        "終態 snapshot 前完成發布的 RX 必須收入 capture：{tail:?}"
    );
    assert_eq!(tail["last_seq"], PyValue::from(rx_wal_seq));
    assert_eq!(tail["status"], PyValue::from("error"));

    snapshot_before_sequence_excludes_previously_timestamped_rx();
}

#[test]
fn i309_terminal_snapshot_last_seq_excludes_post_snapshot_rx() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 0.0\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-last-seq-snapshot-boundary";
    let finished_pause = h.pause_before_event("OpFinished");
    let id = h.submit_with(command, |req| {
        req.mode = "background".to_string();
        req.timeout_s = 0.0;
    });
    h.wait_running(&id);
    wait_tx(&h, format!("{command}\n").as_bytes());
    finished_pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已停在 OpFinished 分派前");

    let (snapshot_entered_tx, snapshot_entered_rx) = bounded(1);
    let (resume_snapshot_tx, resume_snapshot_rx) = bounded(1);
    h.rx
        .set_after_terminal_snapshot_hook_for_test(Some(Arc::new(move || {
            let _ = snapshot_entered_tx.send(());
            let _ = resume_snapshot_rx.recv_timeout(Duration::from_secs(5));
        })));
    finished_pause
        .resume
        .send(())
        .expect("解除 actor 的 OpFinished 屏障");
    snapshot_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已取得終態接收序號快照");

    let terminal_receive_seq = h.rx.received_sequence_for_test();
    // 終態 snapshot 前沒有 capture RX；全域 WAL 最高值可能是命令 TX，不能成為 last_seq。
    let terminal_last_seq = 0_i64;
    let rx_bytes = b"RX-WAL-AFTER-TERMINAL-SNAPSHOT\r\n";
    let data_before = h.actor_probe().data_items();
    h.dev.push_rx(rx_bytes);

    let deadline = Instant::now() + Duration::from_secs(5);
    let rx_wal_seq = loop {
        if let Some(seq) = h
            .wal_all_rows()
            .into_iter()
            .find(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX") && b64(row) == rx_bytes)
            .and_then(|row| row.get("seq").and_then(PyValue::as_i64))
        {
            break seq;
        }
        assert!(Instant::now() < deadline, "WAL 尚未記錄 snapshot 後 RX");
        std::thread::yield_now();
    };
    assert_eq!(
        h.rx.received_sequence_for_test(),
        terminal_receive_seq + 1,
        "受控 RX 序號晚於終態 snapshot"
    );
    assert!(rx_wal_seq > terminal_last_seq, "受控 RX 的 WAL seq 晚於最後納入的 RX");

    resume_snapshot_tx
        .send(())
        .expect("解除 actor 的終態 snapshot 屏障");
    assert_ne!(h.wait_done(&id)["done_at"], PyValue::Null, "命令已進入終態");
    let tail = i309_tail_after_reader_dispatch(&h, &id, data_before);
    let text = i309_tail_text(&tail);
    assert!(
        !text.contains("RX-WAL-AFTER-TERMINAL-SNAPSHOT"),
        "零秒窗口排除終態 snapshot 後 RX：{tail:?}"
    );
    assert_eq!(tail["last_seq"], PyValue::from(terminal_last_seq));
    assert_ne!(tail["last_seq"], PyValue::from(rx_wal_seq));
    assert_eq!(tail["status"], PyValue::from("error"));
}

#[test]
fn i309_background_capture_excludes_rx_received_after_quiet_deadline() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 1.0\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-received-at-cutoff";
    let reply = format!("{command}\r\nCOMMAND-RX\r\nroot@t:/# ");
    h.dev
        .on_tx_reply(format!("{command}\n").as_bytes(), reply.as_bytes());
    let id = h.submit_with(command, |req| req.mode = "background".to_string());
    assert_eq!(h.wait_done(&id)["status"], PyValue::from("done"));

    let initial = h.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 10,
    });
    assert_eq!(initial["status"], PyValue::from("active"));
    let initial_last_seq = initial["last_seq"].clone();
    let initial_watermark = h.rx.watermark();
    let data_before = h.actor_probe().data_items();

    let pause = h.pause_before_event("Request");
    let barrier = h.request_async(SessionRequest::GetState);
    pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已停在 GetState dispatch 屏障");

    h.clock.advance(Duration::from_millis(200));
    h.dev.push_rx(b"BEFORE-CUTOFF-RX\r\n");
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.rx.watermark() <= initial_watermark || h.data_backlog() == 0 {
        assert!(Instant::now() < deadline, "截止前 RX 尚未入列");
        std::thread::yield_now();
    }
    let before_cutoff_watermark = h.rx.watermark();

    h.clock.advance(Duration::from_millis(4_800));
    h.dev.push_rx(b"AFTER-CUTOFF-RX\r\n");
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.rx.watermark() <= before_cutoff_watermark || h.data_backlog() < 2 {
        assert!(Instant::now() < deadline, "截止後 RX 尚未入列");
        std::thread::yield_now();
    }
    let after_cutoff_watermark = h.rx.watermark();

    pause.resume.try_send(()).expect("解除 actor dispatch 屏障");
    barrier
        .recv_timeout(Duration::from_secs(5))
        .expect("GetState 屏障已回覆")
        .expect("GetState RPC 成功");

    let deadline = Instant::now() + Duration::from_secs(5);
    while h.actor_probe().data_items()
        < data_before + (after_cutoff_watermark.1 - initial_watermark.1)
    {
        assert!(Instant::now() < deadline, "actor 尚未處理截止前後 RX");
        std::thread::yield_now();
    }

    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 10,
    });
    let chunks = match &tail["chunks"] {
        PyValue::List(chunks) => chunks,
        other => panic!("result-tail chunks 應為 list：{other:?}"),
    };
    let text = chunks
        .iter()
        .map(|chunk| chunk.as_str().expect("capture chunk 為文字"))
        .collect::<String>();
    let seq_for = |payload: &[u8]| {
        h.wal_all_rows()
            .into_iter()
            .find(|row| {
                row.get("dir").and_then(PyValue::as_str) == Some("RX") && b64(row) == payload
            })
            .and_then(|row| row.get("seq").cloned())
            .expect("WAL 已記錄指定 RX seq")
    };
    let before_cutoff_seq = seq_for(b"BEFORE-CUTOFF-RX\r\n");
    let after_cutoff_seq = seq_for(b"AFTER-CUTOFF-RX\r\n");

    assert!(text.contains("BEFORE-CUTOFF-RX"), "截止前 RX 必須保留：{tail:?}");
    assert!(!text.contains("AFTER-CUTOFF-RX"), "截止後 RX 不得收入 capture：{tail:?}");
    assert_eq!(tail["status"], PyValue::from("done"));
    assert_ne!(tail["last_seq"], initial_last_seq);
    assert_eq!(tail["last_seq"], before_cutoff_seq);
    assert_ne!(tail["last_seq"], after_cutoff_seq);
}

#[test]
fn i309_background_capture_queued_earlier_rx_does_not_rewind_terminal_time() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 1.0\n",
    );
    assert_eq!(profile_of(&profile).template.quiet_window_s, 1.0);
    let mut h = CoreHarness::new(&profile);
    h.to_ready();
    let id = harness_bg_done(&mut h, "i309-terminal-time-order");

    // OpFinished 已 dispatch；下一筆 RX 的 reader 時間早於終態，但它較晚才 dispatch。
    let terminal_at = h.clock.mono_ns();
    let epoch = h.epoch();
    let queued_at = terminal_at.saturating_sub(1_000_000_000);
    let queued_bytes = b"QUEUED-BEFORE-TERMINAL-DISPATCH\r\n";
    h.rx.append(queued_bytes, queued_at, epoch, 1);
    h.data(DataEvent::UartRxChunk {
        epoch,
        rx_seq: 1,
        received_at: queued_at,
        wal_seq: 41,
        bytes: queued_bytes.to_vec(),
    });

    // 終態後 0.5 秒仍在 quiet window 內，這筆 RX 必須被 capture。
    h.clock.advance(Duration::from_millis(500));
    let after_queued_before_window_tick = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 0,
            limit: 10,
        })
        .expect("result-tail after queued earlier RX and tick");
    assert_eq!(
        after_queued_before_window_tick["status"],
        PyValue::from("active")
    );
    let within_window_bytes = b"WITHIN-TERMINAL-QUIET-WINDOW\r\n";
    let within_window_at = h.clock.mono_ns();
    h.rx.append(within_window_bytes, within_window_at, epoch, 2);
    h.data(DataEvent::UartRxChunk {
        epoch,
        rx_seq: 2,
        received_at: within_window_at,
        wal_seq: 42,
        bytes: within_window_bytes.to_vec(),
    });
    let before_deadline = h
        .rpc(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 0,
            limit: 10,
        })
        .expect("result-tail before deadline");
    assert_eq!(before_deadline["status"], PyValue::from("active"));
    assert_eq!(before_deadline["last_seq"], PyValue::from(42));
    let PyValue::List(chunks) = &before_deadline["chunks"] else {
        panic!("chunks 應為 list：{before_deadline:?}");
    };
    let text = chunks
        .iter()
        .map(|chunk| chunk.as_str().expect("chunk 為文字"))
        .collect::<String>();
    assert!(text.contains("QUEUED-BEFORE-TERMINAL-DISPATCH"));
    assert!(text.contains("WITHIN-TERMINAL-QUIET-WINDOW"));
}

#[test]
fn passthrough_timeout_no_rescue_keys_no_downgrade() {
    // #94（Python oracle tests/test_p1oc_sc35_commands.py）：逾時不送救援鍵、不轉 ATTACHED、不 force recover、不 flush。
    let h = passthrough_ready(OTHERS_PASSTHROUGH_PROFILE);
    let id = h.submit_with("hang", |r| r.timeout_s = 1.0);
    let queued = h.submit_with("hang2", |r| r.timeout_s = 1.0);
    wait_tx(&h, b"hang\n");
    advance_until(&h, Duration::from_millis(100), "逾時收尾", |h| {
        is_done(h, &id)
    });
    assert_eq!(
        h.command_get(&id)["error_code"],
        PyValue::from("PROMPT_TIMEOUT")
    );
    assert_ne!(
        h.command_get(&queued)["error_code"],
        PyValue::from("FLUSHED_BY_RECOVERY")
    );
    advance_until(&h, Duration::from_millis(100), "第二筆收尾", |h| {
        is_done(h, &queued)
    });
    let tx = h.dev.take_tx();
    assert!(
        !tx.contains(&0x03) && !tx.contains(&0x04),
        "passthrough 不得送救援鍵：{tx:?}"
    );
    assert_eq!(state_of(&h), "READY");
    assert_eq!(
        h.get_state()["bridge_generation"],
        PyValue::Int(sw_proto::pyjson::PyInt::Small(1)),
        "未 force recover"
    );
}

#[test]
fn passthrough_reboot_is_plain_line() {
    let h = passthrough_ready(OTHERS_PASSTHROUGH_PROFILE);
    let id = h.submit_with("reboot", |r| r.timeout_s = 1.0);
    wait_tx(&h, b"reboot\n");
    let s = h.get_state();
    assert_eq!(
        s["boot_quiet_remaining_s"],
        PyValue::Null,
        "passthrough reboot 不 arm quiet"
    );
    advance_until(&h, Duration::from_millis(100), "逾時收尾", |h| {
        is_done(h, &id)
    });
    let rec = h.command_get(&id);
    assert_eq!(rec["error_code"], PyValue::from("PROMPT_TIMEOUT"));
    assert_eq!(rec["recovery_action"], PyValue::from("NONE"));
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("READY"));
    assert_eq!(s["recovering"], PyValue::Bool(false));
}

#[test]
fn passthrough_recover_no_probe() {
    // ATTACHED：REPROBE 不 probe、零 TX、SESSION_NOT_READY＋last_error null。
    let h = ActorRig::new(OTHERS_PASSTHROUGH_PROFILE).attach();
    h.wait_state("ATTACHED");
    h.advance(Duration::from_secs(10));
    let r = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(h.dev.write_calls(), 0);
    assert_eq!(
        keys(&r),
        vec![
            "ok",
            "recovering",
            "action",
            "recovered",
            "session",
            "error_code",
            "last_error",
            "last_error_detail"
        ]
    );
    assert_eq!(r["ok"], PyValue::Bool(true));
    assert_eq!(r["recovering"], PyValue::Bool(false));
    assert_eq!(r["action"], PyValue::from("REPROBE"));
    assert_eq!(r["recovered"], PyValue::Bool(false));
    assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert_eq!(r["last_error"], PyValue::Null);
    assert_eq!(r["last_error_detail"], PyValue::Null);
    // READY：Python `recover_session` 走 `_recover_after_failure` 的 passthrough 分支 → PROMPT_TIMEOUT／NONE、零 TX。
    h.advance(Duration::from_secs(21));
    h.wait_state("READY");
    let r = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(
        r,
        sw_proto::pydict! { "ok" => false, "error_code" => "PROMPT_TIMEOUT", "partial" => true, "recovery_action" => "NONE" }
    );
    assert_eq!(h.dev.write_calls(), 0);
    assert_eq!(state_of(&h), "READY");
}

// ---------------------------------------------------------------------------
// R1-F8：TX 帳本有界
// ---------------------------------------------------------------------------

#[test]
fn tx_ledger_bounded_over_long_session_without_reconnect() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_match(
        r"echo [0-9]+$",
        Box::new(|line: &[u8]| {
            // 同一行前可能殘留無換行的 lease TX／救援鍵（FakeDevice 以完整行比對）。
            let text = String::from_utf8_lossy(line).trim().to_string();
            let n = text.rsplit("echo ").next().unwrap_or("").to_string();
            format!("echo {n}\r\n{n}\r\nroot@t:/# ").into_bytes()
        }),
    );
    let generation = h.get_state()["bridge_generation"].clone();
    let max_live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sample = |h: &ActorRig| {
        let live = h.tx_ledger_gauge().live_ops;
        max_live.fetch_max(live, std::sync::atomic::Ordering::Relaxed);
    };
    for i in 0..700 {
        let id = h.submit_ok(&format!("echo {i}"));
        let rec = h.wait_done(&id);
        assert_eq!(rec["status"], PyValue::from("done"), "echo {i}");
        sample(&h);
        if i % 35 == 0 {
            let open = h.request(SessionRequest::InteractiveOpen {
                owner: "agent:ledger".into(),
                timeout_s: 30.0,
                command: String::new(),
                allow_attached: false,
            });
            let iid = open["interactive_id"].as_str().unwrap().to_string();
            let sent = h.request(SessionRequest::InteractiveSend {
                interactive_id: iid.clone(),
                data: "x\n".into(),
                encoding: "plain".into(),
            });
            assert_eq!(sent["ok"], PyValue::Bool(true));
            let closed = h.request(SessionRequest::InteractiveClose {
                interactive_id: iid,
            });
            assert_eq!(closed["ok"], PyValue::Bool(true));
            sample(&h);
        }
        if i % 140 == 0 {
            let st = h.request(SessionRequest::SelfTest {
                timeout_s: 2.0,
                strict_human_lock: false,
            });
            assert_eq!(st["classification"], PyValue::from("OK"));
            sample(&h);
        }
        if i == 350 {
            h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
            let slow = h.submit_with("sleep 5", |r| r.timeout_s = 1.0);
            wait_tx(&h, b"sleep 5\n");
            advance_until(&h, Duration::from_millis(100), "救援", |h| {
                is_done(h, &slow)
            });
            assert_eq!(
                h.command_get(&slow)["recovery_action"],
                PyValue::from("CTRL_C")
            );
            sample(&h);
        }
    }
    assert_eq!(h.get_state()["bridge_generation"], generation, "全程未重連");
    h.wait_for("帳本收斂", |h| h.tx_ledger_gauge().live_ops == 0);
    let gauge = h.tx_ledger_gauge();
    assert!(
        max_live.load(std::sync::atomic::Ordering::Relaxed) <= 2,
        "live_ops 上限"
    );
    assert!(!gauge.saturated);
    assert_eq!(gauge.settle_dropped, 0);
}

#[test]
fn command_cancel_running_revokes_tx_op() {
    // 審查 F13／#52：`command.cancel` 在途命令 → Python `revoke_tx_op` 撤銷其 permit；gate 外等待中的尾段不得交 OS。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let _ = h.dev.take_tx();
    let submits = h.dev.os_submits();
    h.dev.script_write(vec![FakeWriteStep::AcceptThenWouldBlock(3)]);
    let id = h.submit_ok("echo hello");
    assert!(h.dev.wait_paused(Duration::from_secs(5)), "命令 TX 未進入 gate 外等待");
    let rep = h.request(SessionRequest::CancelQueued { cmd_id: id.clone() });
    assert_eq!(pget(&rep, "ok"), PyValue::Bool(true));
    h.dev.release_pause();
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.dev.os_submits() == submits {
        assert!(Instant::now() < deadline, "首段未提交");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(h.dev.os_submits(), submits + 1, "撤銷後尾段不得再交 OS");
    assert_eq!(h.dev.take_tx(), b"ech".to_vec());
}

// ---------------------------------------------------------------------------
// 審查 F25（High，8b8a40f）／F27（Medium）：Python `recover_session`／`self_test` 不看 `foreground_busy`——
// READY 且前景命令仍在等 prompt 時，recover 照送 `\x03`／`\x04`、self-test 照送 nonce probe；兩者都不是
// Python 的前景 operation，不設 `foreground_busy`、不擋 agent log RX。Rust 0.5.1 起 self-test 依 BC-13
// 在前景忙碌時被動回報；recover 仍照 F25 行為送救援鍵。
// ---------------------------------------------------------------------------

const PRPL_BOOT_DONE_PROFILE: &str = "profiles:\n  r:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    boot_done_regex: 'Please press Enter to activate this console'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}\n";

fn ready_prpl_with_boot_done() -> ActorRig {
    ready_prpl_with_boot_done_profile(PRPL_BOOT_DONE_PROFILE)
}

/// issue 308（BC-09）把逾時救援的語言層預設改為 `[CTRL_C]`；需要沿用舊的 Ctrl-C→Ctrl-D 情境時明列兩鍵。
fn ready_prpl_with_boot_done_two_recovery_keys() -> ActorRig {
    ready_prpl_with_boot_done_profile(&PRPL_BOOT_DONE_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    timeout_recovery_keys: [CTRL_C, CTRL_D]\n",
    ))
}

fn ready_prpl_with_boot_done_profile(profile: &str) -> ActorRig {
    let h = ActorRig::new(profile);
    h.dev.on_tx_reply(b"\n", b"root@prplOS:~# ");
    h.dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            format!("__READY__{token}\r\nroot@prplOS:~# ").into_bytes()
        }),
    );
    let h = h.attach();
    h.wait_state("READY");
    h
}

fn ready_with_hung_command() -> (ActorRig, String) {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let id = h.submit_ok("sleep 20");
    h.wait_running(&id);
    wait_tx(&h, b"sleep 20\n");
    (h, id)
}

#[test]
fn recover_while_foreground_command_sends_recover_keys() {
    let (h, _id) = ready_with_hung_command();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let r = h
        .request_async(SessionRequest::Recover {
            timeout_s: 2.0,
            force: false,
        })
        .recv_timeout(Duration::from_secs(10))
        .expect("recover 回覆")
        .expect("recover ok");
    assert_ne!(r["error_code"], PyValue::from("SESSION_BUSY"), "{r:?}");
    assert_eq!(r["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"));
    assert_eq!(r["recovery_action"], PyValue::from("CTRL_C"));
    assert!(wal_tx_has(&h, b"\x03"), "救援鍵應寫出");
}

#[test]
fn self_test_while_foreground_command_sends_probe() {
    // `sends_probe` 是歷史名稱；依 BC-13，這個忙碌情境現在必須被動回覆。
    let (h, _id) = ready_with_hung_command();
    h.wait_for("前景命令 TX 完整提交", |h| {
        h.dev.os_submits() > 0 && h.dev.tx_since(0).ends_with(b"sleep 20\n")
    });
    let before_bytes = h.dev.tx_len();
    let before_writes = h.dev.write_calls();
    let before_submits = h.dev.os_submits();
    let before_wal_tx = tx_rows(&h).len();
    h.dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text.split("__READY__").nth(1).unwrap_or("").trim().to_string();
            format!("__READY__{token}\r\nroot@t:/# ").into_bytes()
        }),
    );
    let r = h
        .request_async(SessionRequest::SelfTest {
            timeout_s: 2.0,
            strict_human_lock: false,
        })
        .recv_timeout(Duration::from_secs(10))
        .expect("self-test 回覆")
        .expect("self-test busy");
    assert_eq!(r["classification"], PyValue::from("SESSION_BUSY"));
    assert_eq!(r["recommended_action"], PyValue::from("wait"));
    assert!(r.get("probe_ok").is_none(), "{r:?}");
    assert_eq!(h.dev.tx_len(), before_bytes, "前景命令在途時不得新增 UART bytes");
    assert_eq!(h.dev.write_calls(), before_writes, "前景命令在途時不得新增 UART write");
    assert_eq!(h.dev.os_submits(), before_submits, "前景命令在途時不得新增 OS submit");
    assert_eq!(tx_rows(&h).len(), before_wal_tx, "前景命令在途時不得新增 WAL TX");
}

#[test]
fn self_test_during_recover_after_boot_done_is_passive() {
    let h = ready_prpl_with_boot_done_two_recovery_keys();
    h.dev.on_tx_reply(b"\x03", BANNER);
    h.dev.on_tx_reply(b"\x04", b"\r\nroot@prplOS:~# ");

    let recover = h.request_async(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    h.wait_for("Recover Ctrl-C 後 U-Boot quiet 已 arm", |h| {
        tx_rows(h)
            .iter()
            .any(|row| b64(row) == b"\x03" && row["source"] == "system:recover")
            && h.get_state()
                .get("boot_quiet_remaining_s")
                .is_some_and(|remaining| !remaining.is_null())
    });

    h.inject_rx(b"\r\nPlease press Enter to activate this console\r\n");
    h.wait_for(
        "boot_done_regex 解除 quiet 且仍等待 READY 再確認",
        |h| {
            let session = h.get_state();
            session.get("boot_quiet_remaining_s") == Some(&PyValue::Null)
                && session.get("ready_reconfirm_pending") == Some(&PyValue::Bool(true))
        },
    );

    let before_bytes = h.dev.tx_len();
    let before_writes = h.dev.write_calls();
    let before_submits = h.dev.os_submits();
    let before_wal_tx = tx_rows(&h).len();
    let self_test = h.request_async(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    let passive_reply = self_test.recv_timeout(Duration::from_secs(1));
    let after_self_test = (
        h.dev.tx_len(),
        h.dev.write_calls(),
        h.dev.os_submits(),
        tx_rows(&h).len(),
    );

    // FakeClock 仍停在原時刻時，Recover 的首鍵等待不會自行逾時；推進後須照常送 Ctrl-D。
    h.advance(Duration::from_secs(2));
    let recovered = recover
        .recv_timeout(Duration::from_secs(5))
        .expect("Recover 回覆")
        .expect("Recover ok");
    assert_eq!(
        recovered["error_code"],
        PyValue::from("PROMPT_TIMEOUT_RECOVERED")
    );
    assert_eq!(recovered["recovery_action"], PyValue::from("CTRL_D"));
    assert!(wal_tx_has(&h, b"\x04"), "Recover 後續鍵 Ctrl-D 應照常送出");

    assert!(
        passive_reply.is_ok(),
        "self-test 必須在 Recover 後續鍵送出前被動回覆，實際為 {passive_reply:?}"
    );
    let result = passive_reply
        .expect("已收到被動 self-test 回覆")
        .expect("self-test ok");
    assert_eq!(result["classification"], PyValue::from("SESSION_BUSY"));
    assert_eq!(result["recommended_action"], PyValue::from("wait"));
    assert!(result.get("probe_ok").is_none(), "{result:?}");
    assert_eq!(
        after_self_test.0, before_bytes,
        "Recover 等待中 self-test 不得新增 UART bytes"
    );
    assert_eq!(
        after_self_test.1, before_writes,
        "Recover 等待中 self-test 不得新增 UART write"
    );
    assert_eq!(
        after_self_test.2, before_submits,
        "Recover 等待中 self-test 不得新增 OS submit"
    );
    assert_eq!(
        after_self_test.3, before_wal_tx,
        "Recover 等待中 self-test 不得新增 WAL TX"
    );
}

#[test]
fn self_test_during_recover_stays_busy_when_wal_health_recovers() {
    // WAL 暫時故障不撤銷仍有效的 Recover side-op；恢復寫入後不得讓既有 probe 競爭救援鍵。
    let h = ActorRig::new(&shell_profile_with_two_recovery_keys()).ready();
    h.dev.on_tx_reply(b"\x03", b"^C\r\n");
    h.dev.on_tx_reply(b"\x04", b"^D\r\nroot@t:/# ");

    let recover = h.request_async(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    h.wait_for("Recover 已送 Ctrl-C 並等待 prompt", |h| {
        tx_rows(h)
            .iter()
            .any(|row| b64(row) == b"\x03" && row["source"] == "system:recover")
    });

    h.fail_next_wal_write(PalError::io(28, "injected temporary WAL write failure"));
    assert!(
        !h.append_wal_for_test("RX", "test:wal-health", b"temporary failure"),
        "受控的 WAL append 必須失敗"
    );
    assert!(!h.wal_health().healthy, "失敗 append 應發布 WAL unhealthy");
    assert!(h.fence.with(|fence| fence.wal_unhealthy));

    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    h.dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            format!("__READY__{token}\r\n").into_bytes()
        }),
    );
    let before = (
        h.dev.tx_len(),
        h.dev.write_calls(),
        h.dev.os_submits(),
        tx_rows(&h)
            .iter()
            .filter(|row| row["source"] == "system:self_test")
            .count(),
    );
    let self_test = h.request_async(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });

    let passive_before_recovery = self_test.recv_timeout(Duration::from_millis(100)).ok();
    let probe_paused_before_recovery = h.dev.wait_paused(Duration::from_millis(100));
    assert!(
        h.append_wal_for_test("RX", "test:wal-health", b"recovered WAL"),
        "後續成功 append 應恢復 WAL health"
    );
    assert!(h.wal_health().healthy);
    assert!(!h.fence.with(|fence| fence.wal_unhealthy));
    h.dev.release_pause();

    let result = passive_before_recovery.unwrap_or_else(|| {
        self_test
            .recv_timeout(Duration::from_secs(5))
            .expect("self-test 回覆")
    });
    let result = result.expect("self-test RPC 成功");
    let after = (
        h.dev.tx_len(),
        h.dev.write_calls(),
        h.dev.os_submits(),
        tx_rows(&h)
            .iter()
            .filter(|row| row["source"] == "system:self_test")
            .count(),
    );

    h.advance(Duration::from_secs(2));
    let recovered = recover
        .recv_timeout(Duration::from_secs(5))
        .expect("Recover 回覆")
        .expect("Recover RPC 成功");

    assert!(
        !probe_paused_before_recovery,
        "仍有效 Recover 等待中，self-test 不得啟動 probe"
    );
    assert_eq!(result["classification"], PyValue::from("SESSION_BUSY"));
    assert_eq!(result["recommended_action"], PyValue::from("wait"));
    assert_eq!(after, before, "WAL health 恢復前後不得多送 self-test probe");
    assert_eq!(recovered["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"));
    assert_eq!(recovered["recovery_action"], PyValue::from("CTRL_D"));
    assert!(wal_tx_has(&h, b"\x04"), "Recover 後續 Ctrl-D 應照常送出");
}

#[test]
fn self_test_and_get_state_do_not_wait_for_recover_tx_fence() {
    // PauseInsideSubmit 持有 TX fence；self-test 與 actor 查詢都必須在 OS submit 返回前回覆。
    let h = ActorRig::new(&shell_profile_with_two_recovery_keys()).ready();
    h.dev.script_write(vec![FakeWriteStep::PauseInsideSubmit]);
    h.dev.on_tx_reply(b"\x03", b"^C\r\n");
    h.dev.on_tx_reply(b"\x04", b"^D\r\nroot@t:/# ");

    let recover = h.request_async(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert!(
        h.dev.wait_paused(Duration::from_secs(2)),
        "Recover 救援鍵應在持有 fence 的 OS 提交內暫停"
    );

    let before_self_test_tx = tx_rows(&h)
        .iter()
        .filter(|row| row["source"] == "system:self_test")
        .count();
    let self_test = h.request_async(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    let query = h.request_async(SessionRequest::GetState);
    let self_test_before_release = self_test.recv_timeout(Duration::from_millis(250)).ok();
    let query_before_release = query.recv_timeout(Duration::from_millis(250)).ok();
    let self_test_replied_before_release = self_test_before_release.is_some();
    let query_replied_before_release = query_before_release.is_some();

    h.dev.release_pause();
    let self_test_reply = self_test_before_release.unwrap_or_else(|| {
        self_test
            .recv_timeout(Duration::from_secs(5))
            .expect("self-test 回覆")
    });
    let query_reply = query_before_release.unwrap_or_else(|| {
        query
            .recv_timeout(Duration::from_secs(5))
            .expect("GetState 回覆")
    });
    let result = self_test_reply.expect("self-test RPC 成功");
    let query_result = query_reply.expect("GetState RPC 成功");

    h.wait_for("Recover Ctrl-C 提交完成", |h| {
        tx_rows(h)
            .iter()
            .any(|row| b64(row) == b"\x03" && row["source"] == "system:recover")
    });
    assert_eq!(
        result["classification"],
        PyValue::from("SESSION_BUSY"),
        "Recover 等待期間 self-test 應被動回覆：{result:?}"
    );
    assert!(
        self_test_replied_before_release && query_replied_before_release,
        "self-test 與 GetState 應在 fence 解鎖前回覆"
    );
    assert_eq!(result["recommended_action"], PyValue::from("wait"));
    assert!(query_result.get("session").is_some(), "GetState 應正常回覆");
    assert_eq!(
        tx_rows(&h)
            .iter()
            .filter(|row| row["source"] == "system:self_test")
            .count(),
        before_self_test_tx,
        "Recover 提交持鎖期間 self-test 不得新增 probe TX"
    );

    h.advance(Duration::from_secs(2));
    let recovered = recover
        .recv_timeout(Duration::from_secs(5))
        .expect("Recover 回覆")
        .expect("Recover RPC 成功");
    assert_eq!(recovered["error_code"], PyValue::from("PROMPT_TIMEOUT_RECOVERED"));
    assert_eq!(recovered["recovery_action"], PyValue::from("CTRL_D"));
}

#[test]
fn self_test_probe_in_flight_is_not_foreground_busy() {
    // F27：完整執行 probe 未獲回應時，仍在途且不計入 foreground_busy／outstanding_commands。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.clear_replies();
    let wait_start = h.rx.regex_wait_starts_for_test();
    let rx = h.request_async(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    h.wait_for("probe 已送出", |h| {
        tx_rows(h)
            .iter()
            .any(|r| String::from_utf8_lossy(&b64(r)).contains("__READY__"))
    });
    h.wait_for("self-test 等待 marker", |h| {
        h.rx.regex_wait_starts_for_test() > wait_start
    });
    assert!(rx.is_empty(), "probe 等待執行證據時 RPC 必須尚未完成");
    let s = h.get_state();
    assert_eq!(s["foreground_busy"], PyValue::Bool(false));
    assert_eq!(s["outstanding_commands"], PyValue::from(0));
    advance_until(&h, Duration::from_millis(200), "self-test 收尾", |_| {
        !rx.is_empty()
    });
}

#[test]
fn outstanding_commands_counts_background_ids() {
    // F27：Python `outstanding = len(background_cmd_ids) + (1 if foreground_busy else 0)`。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"echo bg", b"bg\r\nroot@t:/# ");
    let id = h.submit_with("echo bg", |r| r.mode = "background".into());
    h.wait_done(&id);
    let s = h.get_state();
    assert_eq!(s["foreground_busy"], PyValue::Bool(false));
    assert_eq!(s["outstanding_commands"], PyValue::from(1), "{s:?}");
}


#[test]
fn recover_key_other_reject_in_command_maps_aborted_in_flight() {
    // 審查 F26（Medium，8b8a40f）：命令逾時後送救援鍵，若救援鍵被 Frozen／StaleEpoch／Cancelled／Quiet 以外的原因
    // 拒絕（此處 WAL 不健康），Python `_recover_after_failure` 拋 TxIncompleteError → `execute_command` 以
    // `_map_aborted_result(cmd_id, exc)` 結算：`tx_account(cmd_id)` 已有命令本身的 9 bytes（`sleep 20\n`）→
    // META `{"event":"command_aborted_in_flight","confirmed_tx_bytes":9,"tx_outcome":"partial"}`＋
    // `{ok:false, error_code:"COMMAND_ABORTED_IN_FLIGHT"}`。舊 Rust：SEND_FAILED、無 META。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let slow = h.submit_with("sleep 20", |r| r.timeout_s = 1.0);
    wait_tx(&h, b"sleep 20\n");
    h.fence.with(|f| f.wal_unhealthy = true);
    advance_until(&h, Duration::from_millis(100), "命令結算", |h| is_done(h, &slow));
    let rec = h.wait_done(&slow);
    assert_eq!(rec["error_code"], PyValue::from("COMMAND_ABORTED_IN_FLIGHT"), "{rec:?}");
    let meta = h
        .wal_meta_events()
        .into_iter()
        .find(|m| m.get("event") == Some(&PyValue::from("command_aborted_in_flight")))
        .expect("應寫 command_aborted_in_flight META");
    assert_eq!(meta.get("confirmed_tx_bytes"), Some(&PyValue::from(9)));
    assert_eq!(meta.get("tx_outcome"), Some(&PyValue::from("partial")));
    assert!(!h.wal_tx_payloads().contains(&b"\x03".to_vec()), "救援鍵被拒，零 TX");
}

#[test]
fn global_background_capture_limit_evicts_oldest_across_sessions() {
    // 審查 F28（Medium，8b8a40f）：Python `SessionManager._background` 為 manager 層全域 dict，`BG_CAPTURE_MAX_COUNT`
    // （64）是整個 daemon 的上限，`_evict_background_locked` 依全域 `created_at` 淘汰最舊的已終結 capture（跨 session）。
    // 輸入：COM1 已有 64 筆已終結 capture（較舊），COM0 再完成 1 筆 background 命令 → 總數 65 → 淘汰 COM1 最舊的一筆。
    let index = sw_core::capture::BackgroundIndex::new();
    let evicted = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let sink = evicted.clone();
    index.set_remote_evictor(Arc::new(move |com: &str, id: &str| {
        sink.lock().unwrap().push((com.to_string(), id.to_string()));
    }));
    for i in 0..64 {
        let id = format!("old{i:02}");
        assert!(index.register(&id, "COM1", "2000-01-01T00:00:00").is_empty());
        index.set_active(&id, false);
    }
    let h = ActorRig::new_with_bg_index(SHELL_PROFILE, |_| {}, index.clone()).ready();
    h.dev.on_tx_reply(b"dmesg\n", b"dmesg\r\nline1\r\nroot@t:/# ");
    let id = h.submit_with("dmesg", |r| r.mode = "bg".into());
    h.wait_done(&id);
    assert_eq!(
        evicted.lock().unwrap().clone(),
        vec![("COM1".to_string(), "old00".to_string())],
        "應淘汰全域最舊的已終結 capture"
    );
    assert_eq!(index.len(), 64);
}

#[test]
fn evict_capture_event_drops_local_capture() {
    // 審查 F28：被全域淘汰的 capture 由擁有者丟棄，之後 `result_tail` 回 CMD_NOT_FOUND（Python `_background.pop`）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"dmesg\n", b"dmesg\r\nline1\r\nroot@t:/# ");
    let id = h.submit_with("dmesg", |r| r.mode = "bg".into());
    h.wait_done(&id);
    let before = h.request(SessionRequest::BackgroundResult {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 200,
    });
    assert_eq!(before["ok"], PyValue::Bool(true));
    h.send_control(ControlEvent::EvictCapture { cmd_id: id.clone() });
    let after = h.request(SessionRequest::BackgroundResult {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 200,
    });
    assert_eq!(after["error_code"], PyValue::from("CMD_NOT_FOUND"));
}

/// sol-backfill p5 #1：`command.submit {mode:"interactive"}` 的命令 TX 須帶原 `cmd_id` 寫 WAL（Python
/// `_send_command_with_permit(..., cmd_id=cmd_id)`）；未完整送出時依 `_map_aborted_result` 結算：已確認 >0 bytes
/// → `COMMAND_ABORTED_IN_FLIGHT`＋META `command_aborted_in_flight`（partial／unknown）。
fn interactive_tx_rows(h: &ActorRig) -> Vec<PyDict> {
    h.wal_rows()
        .into_iter()
        .filter(|r| r.get("dir").and_then(|v| v.as_str()) == Some("TX"))
        .collect()
}

#[test]
fn interactive_mode_command_tx_carries_cmd_id() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let before = interactive_tx_rows(&h).len();
    let id = h.submit_with("echo x", |r| r.mode = "interactive".into());
    let rec = h.wait_done(&id);
    assert_eq!(rec["status"], PyValue::from("interactive"), "{rec:?}");
    let rows = interactive_tx_rows(&h);
    let new_rows = &rows[before..];
    assert!(!new_rows.is_empty(), "interactive 命令應寫 TX");
    for row in new_rows {
        assert_eq!(row.get("cmd_id"), Some(&PyValue::from(id.as_str())), "{row:?}");
    }
}

#[test]
fn interactive_mode_command_partial_send_maps_aborted_in_flight() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::AcceptThenError(
        4,
        PalError::io(5, "[Errno 5] Input/output error"),
    )]);
    let id = h.submit_with("echo x", |r| r.mode = "interactive".into());
    let rec = h.wait_done(&id);
    assert_eq!(rec["error_code"], PyValue::from("COMMAND_ABORTED_IN_FLIGHT"), "{rec:?}");
    let meta = h
        .wal_meta_events()
        .into_iter()
        .find(|m| m.get("event") == Some(&PyValue::from("command_aborted_in_flight")))
        .expect("應寫 command_aborted_in_flight META");
    assert_eq!(meta.get("confirmed_tx_bytes"), Some(&PyValue::from(4)));
    assert_eq!(meta.get("tx_outcome"), Some(&PyValue::from("partial")));
}

#[test]
fn interactive_mode_command_unknown_send_maps_aborted_in_flight_unknown() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::Unknown {
        confirmed: 2,
        error: PalError::io(5, "[Errno 5] Input/output error"),
    }]);
    let id = h.submit_with("echo x", |r| r.mode = "interactive".into());
    let rec = h.wait_done(&id);
    assert_eq!(rec["error_code"], PyValue::from("COMMAND_ABORTED_IN_FLIGHT"), "{rec:?}");
    let meta = h
        .wal_meta_events()
        .into_iter()
        .find(|m| m.get("event") == Some(&PyValue::from("command_aborted_in_flight")))
        .expect("應寫 command_aborted_in_flight META");
    assert_eq!(meta.get("tx_outcome"), Some(&PyValue::from("unknown")));
}

// ---------------------------------------------------------------------------
// WP5-8 第 1 項（G11，S1X-a-1）：interactive 命令未完整送出時，只關閉本命令開啟的 lease。
// 基準 `origin/main:sw_core/session_manager.py:6790-6822`：送出拋例外或被拒時，僅在
// `session.interactive_session_id == lease.interactive_id` 時 `_close_interactive_locked`（非 expired、無 tombstone），
// 期間被換掉的 lease 不動；Python 回歸 `tests/test_s1x_a1_interactive_permit.py:130`、`:150`。
// ---------------------------------------------------------------------------

/// 本 session 目前的 `interactive_session_id`（`null` → `None`）。
fn wp58_lease_of(h: &ActorRig) -> Option<String> {
    h.get_state()["interactive_session_id"]
        .as_str()
        .map(str::to_string)
}

/// lease 已收回：後續 line 命令不得被遺留 lease 擋成 `SESSION_INTERACTIVE_BUSY`，interactive 命令照常送出。
fn wp58_assert_session_usable_after_failure(h: &ActorRig) {
    h.dev.on_tx_reply(b"echo ok\n", b"echo ok\r\nok\r\nroot@t:/# ");
    let line = h.submit_ok("echo ok");
    let rec = h.wait_done(&line);
    assert_ne!(
        rec.get("error_code"),
        Some(&PyValue::from("SESSION_INTERACTIVE_BUSY")),
        "遺留 lease 擋住後續命令：{rec:?}"
    );
    assert_eq!(rec["status"], PyValue::from("done"), "{rec:?}");
    let tx_before = h.dev.tx_len();
    let next = h.submit_with("top", |r| r.mode = "interactive".into());
    let rec = h.wait_done(&next);
    assert_eq!(rec["status"], PyValue::from("interactive"), "{rec:?}");
    assert_eq!(h.dev.tx_since(tx_before), b"top\n".to_vec());
    assert_eq!(
        wp58_lease_of(h),
        rec["interactive_session_id"].as_str().map(str::to_string),
        "新 interactive 命令的 lease 應為目前 lease"
    );
}

#[test]
fn wp58_g11_rejected_interactive_send_closes_opened_lease() {
    // Python `test_rejected_interactive_send_closes_opened_lease`：drain fence（`bridge._tx_frozen = True`）在提交點拒絕。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let tx_before = h.dev.tx_len();
    let rows_before = interactive_tx_rows(&h).len();
    h.fence.with(|f| f.frozen = true);
    let id = h.submit_with("top", |r| r.mode = "interactive".into());
    let rec = h.wait_done(&id);
    // 錯誤碼沿用既有 `lease_refused_command_code(Frozen)` 映射（本項不改）。
    assert_eq!(rec["error_code"], PyValue::from("FLUSHED_BY_RECOVERY"), "{rec:?}");
    assert_eq!(h.dev.tx_len(), tx_before, "被拒的 interactive 命令不得寫 UART");
    assert_eq!(interactive_tx_rows(&h).len(), rows_before, "被拒的 interactive 命令不得寫 TX WAL");
    assert_eq!(wp58_lease_of(&h), None, "送出被拒後不得遺留本命令開的 lease");
    h.fence.with(|f| f.frozen = false);
    wp58_assert_session_usable_after_failure(&h);
}

#[test]
fn wp58_g11_partial_interactive_send_closes_opened_lease() {
    // 部分寫入：錯誤碼與 META 沿用 `interactive_mode_command_partial_send_maps_aborted_in_flight`；lease 同樣收回
    // （Python `bridge.send_command` 拋 TxIncomplete → `except BaseException` 關 lease 後交 `_map_aborted_result`）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::AcceptThenError(
        4,
        PalError::io(5, "[Errno 5] Input/output error"),
    )]);
    let id = h.submit_with("echo x", |r| r.mode = "interactive".into());
    let rec = h.wait_done(&id);
    assert_eq!(rec["error_code"], PyValue::from("COMMAND_ABORTED_IN_FLIGHT"), "{rec:?}");
    let meta = h
        .wal_meta_events()
        .into_iter()
        .find(|m| m.get("event") == Some(&PyValue::from("command_aborted_in_flight")))
        .expect("應寫 command_aborted_in_flight META");
    assert_eq!(meta.get("confirmed_tx_bytes"), Some(&PyValue::from(4)));
    assert_eq!(meta.get("tx_outcome"), Some(&PyValue::from("partial")));
    assert_eq!(wp58_lease_of(&h), None, "部分寫入後不得遺留本命令開的 lease");
    wp58_assert_session_usable_after_failure(&h);
}

#[test]
fn wp58_g11_unknown_interactive_send_closes_opened_lease() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::Unknown {
        confirmed: 2,
        error: PalError::io(5, "[Errno 5] Input/output error"),
    }]);
    let id = h.submit_with("echo x", |r| r.mode = "interactive".into());
    let rec = h.wait_done(&id);
    assert_eq!(rec["error_code"], PyValue::from("COMMAND_ABORTED_IN_FLIGHT"), "{rec:?}");
    let meta = h
        .wal_meta_events()
        .into_iter()
        .find(|m| m.get("event") == Some(&PyValue::from("command_aborted_in_flight")))
        .expect("應寫 command_aborted_in_flight META");
    assert_eq!(meta.get("tx_outcome"), Some(&PyValue::from("unknown")));
    assert_eq!(wp58_lease_of(&h), None, "結果不明時不得遺留本命令開的 lease");
    wp58_assert_session_usable_after_failure(&h);
}

/// CoreHarness：出列一條非空 interactive 命令，回 `(cmd_id, InteractiveOpenCmd 的 grant, 本命令開的 lease id)`。
fn wp58_start_interactive(h: &mut CoreHarness, cmd: &str) -> (String, sw_core::session_core::OpGrant, String) {
    use sw_core::op_runner::OpSpec;
    let mut req = agent_submit(cmd);
    req.mode = "interactive".into();
    let (resp, fx) = h.rpc_full(SessionRequest::Submit(req));
    let resp = resp.expect("interactive 命令 admission 應成功");
    let cmd_id = resp["cmd_id"].as_str().expect("cmd_id").to_string();
    let grant = fx
        .iter()
        .find_map(|e| match e {
            Effect::StartOp {
                grant,
                spec: OpSpec::InteractiveOpenCmd { command, .. },
            } if command == cmd => Some(grant.clone()),
            _ => None,
        })
        .expect("非空 interactive 命令應產生 StartOp(InteractiveOpenCmd)");
    let lease = h.public()["interactive_session_id"]
        .as_str()
        .expect("送出前 lease 已開")
        .to_string();
    (cmd_id, grant, lease)
}

fn wp58_finish(h: &mut CoreHarness, grant: &sw_core::session_core::OpGrant, outcome: OpOutcome) -> Vec<Effect> {
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch,
        outcome,
        after_rx_seq: None,
    })
}

fn wp58_removed(ops: &[sw_core::session_core::LeaseIndexOp], id: &str) -> bool {
    ops.iter().any(|op| {
        matches!(op, sw_core::session_core::LeaseIndexOp::Remove { interactive_id } if interactive_id == id)
    })
}

#[test]
fn wp58_g11_rejected_send_preserves_replacement_lease() {
    // Python `test_rejected_send_does_not_close_lease_replaced_meanwhile`：送出失敗通知抵達前 lease 已被換掉，
    // 結算原命令時不得誤關現行 lease。換 lease 沿用既有流程：agent `interactive_close` 原 lease → human console
    // 接入開出 `human:c1` lease（`console.rs` 的 open-or-refresh）。
    use sw_core::tx_writer::FenceReject;
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (cmd_id, grant, original) = wp58_start_interactive(&mut h, "top");
    let closed = h
        .rpc(SessionRequest::InteractiveClose {
            interactive_id: original.clone(),
        })
        .expect("interactive_close");
    assert_eq!(closed["ok"], PyValue::Bool(true), "{closed:?}");
    h.attach_pty_console("c1", true);
    let replacement = h.public()["interactive_session_id"]
        .as_str()
        .expect("human console 應開出新 lease")
        .to_string();
    assert_ne!(replacement, original);
    let ops_before = h.lease_index_ops().len();
    wp58_finish(&mut h, &grant, OpOutcome::SendRefused(FenceReject::Frozen));
    let rec = h.reg.get(&cmd_id).expect("命令紀錄");
    assert_eq!(rec["error_code"], PyValue::from("FLUSHED_BY_RECOVERY"), "{rec:?}");
    assert_eq!(
        h.public()["interactive_session_id"],
        PyValue::from(replacement.clone()),
        "期間換入的 lease 必須保留"
    );
    assert!(
        !wp58_removed(&h.lease_index_ops()[ops_before..], &replacement),
        "不得自 LeaseIndex 移除現行 lease"
    );
}

#[test]
fn wp58_g11_non_sent_outcomes_close_only_own_lease() {
    // `SendRefused`／`SendFailed`／失敗的 `CommandResult` 皆關閉本命令開的 lease 並自 LeaseIndex 移除；`Sent` 保留。
    use sw_core::tx_writer::FenceReject;
    type MakeOutcome = fn() -> OpOutcome;
    let cases: [(&str, MakeOutcome, Option<&str>); 4] = [
        ("SendRefused", || OpOutcome::SendRefused(FenceReject::Frozen), Some("FLUSHED_BY_RECOVERY")),
        ("SendFailed", || OpOutcome::SendFailed, None),
        (
            "CommandResult",
            || {
                OpOutcome::CommandResult(sw_proto::pydict! {
                    "ok" => false,
                    "error_code" => "COMMAND_ABORTED_IN_FLIGHT",
                })
            },
            Some("COMMAND_ABORTED_IN_FLIGHT"),
        ),
        ("Sent", || OpOutcome::Sent { bytes: 4 }, None),
    ];
    for (case, outcome, code) in cases {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (cmd_id, grant, lease) = wp58_start_interactive(&mut h, "top");
        let ops_before = h.lease_index_ops().len();
        wp58_finish(&mut h, &grant, outcome());
        let rec = h.reg.get(&cmd_id).expect("命令紀錄");
        let removed = wp58_removed(&h.lease_index_ops()[ops_before..], &lease);
        if case == "Sent" {
            assert_eq!(rec["status"], PyValue::from("interactive"), "{case}：{rec:?}");
            assert_eq!(h.public()["interactive_session_id"], PyValue::from(lease.clone()), "{case}：lease 應保留");
            assert!(!removed, "{case}：不得移除 LeaseIndex");
            continue;
        }
        assert_ne!(rec["status"], PyValue::from("interactive"), "{case}：{rec:?}");
        if let Some(code) = code {
            assert_eq!(rec["error_code"], PyValue::from(code), "{case}：{rec:?}");
        }
        assert!(h.public()["interactive_session_id"].is_null(), "{case}：不得遺留本命令開的 lease");
        assert!(removed, "{case}：應自 LeaseIndex 移除本命令開的 lease");
        // 後續 line 命令照常出列（不被遺留 lease 擋成 SESSION_INTERACTIVE_BUSY）。
        let (resp, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("echo ok")));
        let next = resp.expect("line 命令 admission").get("cmd_id").and_then(PyValue::as_str).expect("cmd_id").to_string();
        let next_rec = h.reg.get(&next).expect("line 命令紀錄");
        assert_ne!(
            next_rec.get("error_code"),
            Some(&PyValue::from("SESSION_INTERACTIVE_BUSY")),
            "{case}：{next_rec:?}"
        );
        assert!(
            fx.iter().any(|e| matches!(e, Effect::StartOp { grant, .. } if grant.cmd_id.as_deref() == Some(next.as_str()))),
            "{case}：line 命令應進入執行"
        );
    }
}

// ---------------------------------------------------------------------------
// PR 237 承接（修正後語意，origin/fix/wrapped-echo-false-positive 34c3a84b）：長命令回顯被終端折行拆開時的剝除。
// 只接受「命令原文＋折行插入字元」：命令每個字元（含空白）依序出現，只有換行或多出的一個空白可跳過，
// 插入點彼此至少相隔 20 字元（第一個插入點以第一行欄位計、含殘留 prompt），第一個命令字元前不得插入，
// 回顯須從第一行開始並結束在行尾。期望值與 Python 修正版 tests/test_wrapped_echo_strip.py 相同。
// ---------------------------------------------------------------------------

const WRAP_PROMPT_RE: &str = "(?m)^root@prplOS:.*# ";
const WRAP_PROMPT: &str = "root@prplOS:~# ";

fn wrap_cmd96() -> String {
    format!("echo {} {}", "x".repeat(50), "y".repeat(40))
}

fn wrap_cmd200() -> String {
    format!("echo {} {} {}", "a".repeat(60), "b".repeat(60), "c".repeat(73))
}

fn wrap_extract(raw: &str, command: &str) -> String {
    let prompt = compile(WRAP_PROMPT_RE, PyFlags(0)).expect("prompt regex");
    extract_command_stdout(raw, command, &prompt, None)
}

#[test]
fn wrapped_echo_busybox_wrap_is_stripped() {
    let c = wrap_cmd96();
    let raw = format!("{}\r\r\n{}\r\nOUT\r\n{WRAP_PROMPT}", &c[..65], &c[65..]);
    assert_eq!(wrap_extract(&raw, &c), "OUT");
}

#[test]
fn wrapped_echo_three_line_wrap_is_stripped() {
    let c = wrap_cmd200();
    let raw = format!("{}\r\r\n{}\r\r\n{}\r\nOUT\r\n{WRAP_PROMPT}", &c[..65], &c[65..145], &c[145..]);
    assert_eq!(wrap_extract(&raw, &c), "OUT");
}

#[test]
fn wrapped_echo_readline_space_wrap_is_stripped() {
    let c = wrap_cmd96();
    let raw = format!("{} \r{}\r\nOUT\r\n{WRAP_PROMPT}", &c[..79], &c[79..]);
    assert_eq!(wrap_extract(&raw, &c), "OUT");
}

#[test]
fn wrapped_echo_prompt_prefix_on_first_echo_line() {
    let c = wrap_cmd96();
    let raw = format!("{WRAP_PROMPT}{}\r\r\n{}\r\nOUT\r\n{WRAP_PROMPT}", &c[..65], &c[65..]);
    assert_eq!(wrap_extract(&raw, &c), "OUT");
    // readline 折行＋prompt 前綴
    let raw = format!("{WRAP_PROMPT}{} \r{}\r\nOUT\r\n{WRAP_PROMPT}", &c[..64], &c[64..]);
    assert_eq!(wrap_extract(&raw, &c), "OUT");
}

#[test]
fn wrapped_echo_short_command_and_no_echo_unchanged() {
    let raw = format!("cut -d. -f1 /proc/uptime\r\n65\r\n{WRAP_PROMPT}");
    assert_eq!(wrap_extract(&raw, "cut -d. -f1 /proc/uptime"), "65");
    let raw = format!("line1\r\nline2\r\n{WRAP_PROMPT}");
    assert_eq!(wrap_extract(&raw, &wrap_cmd96()), "line1\nline2");
}

#[test]
fn wrapped_echo_not_starting_on_first_line_is_kept() {
    let c = wrap_cmd96();
    let raw = format!("header\r\n{}\r\n{}\r\n{WRAP_PROMPT}", &c[..65], &c[65..]);
    assert_eq!(wrap_extract(&raw, &c), format!("header\n{}\n{}", &c[..65], &c[65..]));
}

#[test]
fn wrapped_echo_single_line_echo_not_stripped_twice() {
    let c = wrap_cmd96();
    let raw = format!("{c}\r\n{}\r\n{}\r\n{WRAP_PROMPT}", &c[..65], &c[65..]);
    assert_eq!(wrap_extract(&raw, &c), format!("{}\n{}", &c[..65], &c[65..]));
}

#[test]
fn wrapped_echo_output_equal_to_command_without_spaces_is_kept() {
    // echo 關閉時 `cat file` 印出 `catfile`：不得被當成回顯。
    let raw = format!("catfile\r\n{WRAP_PROMPT}");
    assert_eq!(wrap_extract(&raw, "cat file"), "catfile");
}

#[test]
fn wrapped_echo_short_output_split_like_command_is_kept() {
    let raw = format!("ls -la\r\n/tmp\r\n{WRAP_PROMPT}");
    assert_eq!(wrap_extract(&raw, "ls -la /tmp"), "ls -la\n/tmp");
}

#[test]
fn wrapped_echo_long_output_missing_command_space_is_kept() {
    let squeezed = wrap_cmd96().replace(' ', "");
    let raw = format!("{}\r\n{}\r\n{WRAP_PROMPT}", &squeezed[..60], &squeezed[60..]);
    assert_eq!(
        wrap_extract(&raw, &wrap_cmd96()),
        format!("{}\n{}", &squeezed[..60], &squeezed[60..])
    );
}

#[test]
fn wrapped_echo_insertion_before_first_char_or_too_close_is_kept() {
    let c = wrap_cmd96();
    // 插入點距離不足 20 字元（第二段只有 10 字元就再折行）→ 不是終端折行。
    let raw = format!("{}\r\n{}\r\n{}\r\n{WRAP_PROMPT}", &c[..30], &c[30..40], &c[40..]);
    assert_eq!(wrap_extract(&raw, &c), format!("{}\n{}\n{}", &c[..30], &c[30..40], &c[40..]));
    // 回顯未結束在行尾（命令後同行還有其他字）→ 不剝。
    let raw = format!("{}\r\r\n{}TAIL\r\n{WRAP_PROMPT}", &c[..65], &c[65..]);
    assert_eq!(wrap_extract(&raw, &c), format!("{}\n{}TAIL", &c[..65], &c[65..]));
}

/// 以 readline 折行標記 `" \r"` 於 `cuts` 處切開 `command`（Python `" \r".join(parts)`）。
fn readline_wrapped(command: &str, cuts: &[usize]) -> String {
    let mut bounds = vec![0];
    bounds.extend_from_slice(cuts);
    bounds.push(command.len());
    bounds
        .windows(2)
        .map(|w| &command[w[0]..w[1]])
        .collect::<Vec<_>>()
        .join(" \r")
}

#[test]
fn wrapped_echo_plain_crlf_stdout_spelling_command_is_kept() {
    // sol P5-70f6ce7-1：echo 關閉時 `cat` 的檔案內容恰為命令兩段＋OUT；原始串流沒有 `\r\r\n`／`" \r"`
    // 折行證據，Python 基線全文保留（不得當成折行回顯刪掉有效 stdout）。
    let cmd = format!("cat /tmp/{}", "x".repeat(60));
    let raw = format!("{}\r\n{}\r\nOUT\r\n{WRAP_PROMPT}", &cmd[..40], &cmd[40..]);
    assert_eq!(wrap_extract(&raw, &cmd), format!("{}\n{}\nOUT", &cmd[..40], &cmd[40..]));
    // 普通換行切在命令空白處也一樣（Python `test_normal_newline_output_is_not_treated_as_terminal_wrap`）。
    let raw = format!("echo x \r\ny\r\n{WRAP_PROMPT}");
    assert_eq!(wrap_extract(&raw, "echo x y"), "echo x \ny");
}

#[test]
fn wrapped_echo_readline_wrap_before_command_space_is_stripped() {
    // sol P5-5cc4623-2（Python 842c014）：readline 折行點緊貼命令原有空白時，標記須優先於命令字元比對。
    let command = format!("echo {} {}", "x".repeat(74), "y".repeat(20));
    for prefix in ["\n", "\r\n"] {
        let raw = format!("{prefix}{}\r\nOUT\r\n{WRAP_PROMPT}", readline_wrapped(&command, &[30, 79]));
        assert_eq!(wrap_extract(&raw, &command), "OUT", "prefix={prefix:?}");
    }
}

#[test]
fn wrapped_echo_readline_python_golden_cases() {
    // Python `tests/test_wrapped_echo_strip.py`（主線 842c014）其餘 readline 案例逐案對照。
    let c200 = wrap_cmd200();
    for cuts in [&[79usize, 159][..], &[50, 100, 150][..]] {
        let raw = format!("{}\r\nOUT\r\n{WRAP_PROMPT}", readline_wrapped(&c200, cuts));
        assert_eq!(wrap_extract(&raw, &c200), "OUT", "cuts={cuts:?}");
    }
    for prefix in ["\n", "\r\n"] {
        for cuts in [&[79usize][..], &[79, 159][..]] {
            let raw = format!("{prefix}{}\r\nOUT\r\n{WRAP_PROMPT}", readline_wrapped(&c200, cuts));
            assert_eq!(wrap_extract(&raw, &c200), "OUT", "prefix={prefix:?} cuts={cuts:?}");
        }
    }
    // 標記距命令起點不足 20 字元（且首行無殘留 prompt）：不接受。
    let x60 = "x".repeat(60);
    let raw = format!("{}\r\nOUT\r\n{WRAP_PROMPT}", readline_wrapped(&x60, &[10]));
    assert_eq!(wrap_extract(&raw, &x60), format!("{} {}\nOUT", &x60[..10], &x60[10..]));
    // 原 842c014 主線「殘留 prompt 不計入距離」案依 rulings/p5.md P5-70f6ce7-1 改依修正 PR 語意
    // （第一個插入點以首行欄位計、含殘留 prompt）：見 `wrapped_echo_first_insertion_counts_first_line_column`。
}

/// rulings/p5.md P5-70f6ce7-1（修正 PR 34c3a84 語意）：第一個插入點以首行欄位計（含殘留 prompt）——
/// prompt 15 欄＋命令 10 字元＝第 25 欄折行，視為終端折行回顯而剝除。
#[test]
fn wrapped_echo_first_insertion_counts_first_line_column() {
    let x60 = "x".repeat(60);
    let raw = format!("{WRAP_PROMPT}{}\r\nOUT\r\n{WRAP_PROMPT}", readline_wrapped(&x60, &[10]));
    assert_eq!(wrap_extract(&raw, &x60), "OUT");
    let c = wrap_cmd96();
    let raw = format!("{WRAP_PROMPT}{}\r\r\n{}\r\nOUT\r\n{WRAP_PROMPT}", &c[..10], &c[10..]);
    assert_eq!(wrap_extract(&raw, &c), "OUT");
}

/// rulings/p5.md P5-70f6ce7-1：即使原始串流有 BusyBox `\r\r\n` 折行證據，插入點彼此（第一個以首行欄位計）
/// 不足 20 字元者不是終端折行，全文保留（842c014 主線只接合行、不檢查間距，會誤剝）。
#[test]
fn wrapped_echo_busybox_insertions_closer_than_20_are_kept() {
    let c = wrap_cmd96();
    let raw = format!("{}\r\r\n{}\r\nOUT\r\n{WRAP_PROMPT}", &c[..10], &c[10..]);
    assert_eq!(wrap_extract(&raw, &c), format!("{}\n{}\nOUT", &c[..10], &c[10..]));
    let raw = format!("{}\r\r\n{}\r\r\n{}\r\nOUT\r\n{WRAP_PROMPT}", &c[..30], &c[30..40], &c[40..]);
    assert_eq!(
        wrap_extract(&raw, &c),
        format!("{}\n{}\n{}\nOUT", &c[..30], &c[30..40], &c[40..])
    );
}

/// rulings/p5.md P5-70f6ce7-1：BusyBox 折行只插入換行；命令本身的空白不能少（換行取代命令空白者不是回顯）。
#[test]
fn wrapped_echo_busybox_newline_replacing_command_space_is_kept() {
    let c = wrap_cmd96();
    // 第 55 字元為命令原有空白：以 `\r\r\n` 取代它（而非插入）→ 少一個命令字元，不得剝除。
    assert_eq!(&c[55..56], " ");
    let raw = format!("{}\r\r\n{}\r\nOUT\r\n{WRAP_PROMPT}", &c[..55], &c[56..]);
    assert_eq!(wrap_extract(&raw, &c), format!("{}\n{}\nOUT", &c[..55], &c[56..]));
}

#[test]
fn wrapped_echo_whitespace_boundary_matrix() {
    let prompt = WRAP_PROMPT;
    let check = |raw: String, command: &str, expected: String| {
        let profile = SHELL_PROFILE.replace("(?m)^root@t:.*# ", WRAP_PROMPT_RE);
        let h = ActorRig::new_with_hub(&profile).ready_with_prompt(prompt.as_bytes());
        let tx = format!("{command}\n");
        h.dev.on_tx_reply(tx.as_bytes(), raw.as_bytes());
        let tx_count = h.wal_tx_payloads().len();
        let id = h.submit_ok(command);
        let record = h.wait_done(&id);
        assert_eq!(record["status"], PyValue::from("done"));
        assert_eq!(
            record["stdout"],
            PyValue::from(expected),
            "command={command:?} raw={raw:?}"
        );
        assert_eq!(wal_tx_bytes_since(&h, tx_count), tx.as_bytes());
    };

    // R4-01：命令原有空白緊接 BusyBox 折行；該空白既像 readline 標記，也必須保留為命令字元。
    let command = format!("echo {} {}", "x".repeat(40), "y".repeat(40));
    let cut = 5 + 40 + 1;
    check(
        format!("{}\r\r\n{}\r\nOUT\r\n{prompt}", &command[..cut], &command[cut..]),
        &command,
        "OUT".into(),
    );

    // readline 插入空白位於命令空白前後，以及連續兩個命令空白之間。
    let command = format!("echo {} {}", "x".repeat(74), "y".repeat(20));
    for cut in [5 + 74, 5 + 74 + 1] {
        let echo = readline_wrapped(&command, &[cut]);
        check(format!("{echo}\r\nOUT\r\n{prompt}"), &command, "OUT".into());
    }
    let command = format!("echo {}  {}", "x".repeat(40), "y".repeat(40));
    let echo = readline_wrapped(&command, &[5 + 40 + 1]);
    check(format!("{echo}\r\nOUT\r\n{prompt}"), &command, "OUT".into());

    // 同一 echo 內多次折行並混用 BusyBox 與 readline 標記。
    let command = format!("echo {} {} {}", "a".repeat(30), "b".repeat(35), "c".repeat(40));
    let echo = format!(
        "{}\r\r\n{} \r{}",
        &command[..25],
        &command[25..60],
        &command[60..]
    );
    check(
        format!("{echo}\r\nOUT\r\n{prompt}"),
        &command,
        format!("{}\n{} {}\nOUT", &command[..25], &command[25..60], &command[60..]),
    );

    // 折行標記不得出現在第一個命令字元之前，亦不得出現在命令完成後。
    let command = format!("echo {}", "z".repeat(40));
    check(
        format!(" \r{command}\r\nOUT\r\n{prompt}"),
        &command,
        format!(" {command}\nOUT"),
    );
    check(
        format!("\r\r\n{command}\r\nOUT\r\n{prompt}"),
        &command,
        format!("{command}\nOUT"),
    );
    check(
        format!("{command} \r\r\nOUT\r\n{prompt}"),
        &command,
        format!("{command} \nOUT"),
    );

    // BusyBox 的換行緊接完整命令，可作為 echo 的行尾。
    check(
        format!("{command}\r\r\nOUT\r\n{prompt}"),
        &command,
        "OUT".into(),
    );
}

// ---------------------------------------------------------------------------
// WP5-2 第 5 項：`expect_reboot`／`trusted_human` 經佇列送進 `OpSpec::Command`，且不繞過 gate
// ---------------------------------------------------------------------------

/// Python `tests/test_expect_reboot.py` 的 `CHAINED`。
const WP52_CHAINED: &str = "firstboot -y && reboot";

/// 出列的 `Effect::StartOp { spec: OpSpec::Command(..) }` 保留兩個提交旗標，`is_trusted_human()` 為明示欄位與
/// `HumanConsole` 來源取 OR（ITEM 1；Python `arbiter.py:411-416` 只在旗標成立時把 `expect_reboot`／`trusted_human`
/// 交給 `execute_command`）。只驗資料抵達執行入口；reboot 分支與 G7b 消費端屬後續工作包。
#[test]
fn wp52_start_op_command_keeps_submit_flags() {
    use sw_core::arbiter::SubmitOrigin;
    use sw_core::op_runner::OpSpec;

    let console = || SubmitOrigin::HumanConsole {
        client_id: "c1".into(),
    };
    for (expect_reboot, trusted_human, origin, source, trusted) in [
        (false, false, SubmitOrigin::Rpc, "agent", false),
        (true, false, SubmitOrigin::Rpc, "agent", false),
        (false, true, SubmitOrigin::Rpc, "human:cli", true),
        (true, true, SubmitOrigin::Rpc, "human:cli", true),
        (true, false, console(), "human:c1", true),
        (false, true, console(), "human:c1", true),
    ] {
        let case = format!(
            "expect_reboot={expect_reboot} trusted_human={trusted_human} origin={origin:?}"
        );
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let mut req = agent_submit("echo wp52");
        req.source = source.into();
        req.expect_reboot = expect_reboot;
        req.trusted_human = trusted_human;
        req.origin = origin.clone();
        let (resp, effects) = h.rpc_full(SessionRequest::Submit(req));
        let resp = resp.expect("submit");
        assert_eq!(resp["ok"], PyValue::Bool(true), "{case}：{resp:?}");
        assert_eq!(
            resp.get("expect_reboot").cloned(),
            expect_reboot.then_some(PyValue::Bool(true)),
            "{case}：回聲"
        );
        let cmd_id = resp["cmd_id"].as_str().expect("cmd_id").to_string();
        let started: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::StartOp {
                    spec: OpSpec::Command(queued),
                    ..
                } => Some(queued),
                _ => None,
            })
            .collect();
        assert_eq!(started.len(), 1, "{case}：READY 空佇列應立即出列一次");
        let queued = started[0];
        assert_eq!(queued.cmd_id, cmd_id, "{case}");
        assert_eq!(queued.req.command, "echo wp52", "{case}");
        assert_eq!(queued.req.expect_reboot, expect_reboot, "{case}");
        assert_eq!(queued.req.trusted_human, trusted_human, "{case}");
        assert_eq!(queued.req.origin, origin, "{case}");
        assert_eq!(
            queued.req.is_trusted_human(),
            trusted,
            "{case}：可信來源 OR 判定"
        );
        assert_eq!(
            h.reg.get(&cmd_id).expect("registry").get("expect_reboot"),
            Some(&PyValue::Bool(expect_reboot)),
            "{case}：record 旗標"
        );
    }
}

/// 對照 `tests/test_expect_reboot.py::test_flag_does_not_bypass_autoboot_quiet_gate`：命令已入列（hold 佔住前景）
/// 後 banner 才武裝 quiet；agent＋true 的鏈式命令出列時仍被 execute-time gate 擋為 AUTOBOOT_QUIET，零 TX、
/// record 保留 true；提交時 gate 對帶旗標與不帶旗標的請求回應相同（同 `execute_time_gate_has_retry_after_sc03`）。
#[test]
fn wp52_flag_does_not_bypass_gates() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let hold = h.submit_with("sleep 60", |r| r.timeout_s = 120.0);
    h.wait_running(&hold);
    let queued = h.submit_with(WP52_CHAINED, |r| {
        r.source = "agent:t".into();
        r.expect_reboot = true;
    });
    h.inject_rx(BANNER);
    // hold 以 prompt 正常完成（只清 TX 靜默維度、reconfirm pending 保留，#162），queued 出列時仍被 gate 擋下。
    h.inject_rx(b"root@t:/# ");
    let _ = h.wait_done(&hold);
    let done = h.wait_done(&queued);
    // Python `arbiter.py:465-467`：結果 ok:false → status "error"＋error_code。
    assert_eq!(done["status"], PyValue::from("error"), "{done:?}");
    assert_eq!(
        done["error_code"],
        PyValue::from("AUTOBOOT_QUIET"),
        "{done:?}"
    );
    assert_eq!(done["expect_reboot"], PyValue::Bool(true));
    let tx = String::from_utf8_lossy(&h.dev.take_tx()).into_owned();
    assert!(
        !tx.contains(WP52_CHAINED),
        "被 gate 擋下的旗標命令不得寫出 TX：{tx:?}"
    );
    assert!(!wal_tx_has(&h, WP52_CHAINED.as_bytes()));

    let flagged = SessionRequest::Submit({
        let mut req = agent_submit(WP52_CHAINED);
        req.expect_reboot = true;
        req
    });
    let direct = h.request(flagged);
    let plain = h.request(SessionRequest::Submit(agent_submit(WP52_CHAINED)));
    assert_eq!(pget(&direct, "error_code"), PyValue::from("AUTOBOOT_QUIET"));
    assert_eq!(direct, plain, "旗標不改變提交時 gate 的回應");
    assert!(direct.get("cmd_id").is_none());
    assert!(h.dev.take_tx().is_empty(), "提交時拒絕零 TX");
}

// ---------------------------------------------------------------------------
// WP5-5 第 1 項：execute-time 可信來源判定（G7a、OD-74、rulings s2 D5）
// ---------------------------------------------------------------------------

/// 效果中是否含指定命令的 `Effect::StartOp { spec: OpSpec::Command(..) }`（命令實際進入執行）。
fn wp55_started(effects: &[Effect], cmd_id: &str) -> bool {
    use sw_core::op_runner::OpSpec;
    effects.iter().any(|effect| {
        matches!(
            effect,
            Effect::StartOp { spec: OpSpec::Command(queued), .. } if queued.cmd_id == cmd_id
        )
    })
}

/// 出列決策只看 `SubmitReq::is_trusted_human()`（`trusted_human` 旗標 OR `HumanConsole` 來源），永不看 `source` 字首。
///
/// 對照 Python `origin/main:sw_core/session_manager.py:6549`：`human = source.startswith("human:") if trusted_human is
/// None else trusted_human`，RPC 路徑一律帶明確布林（`arbiter.py:411-416` 只在旗標成立時傳 `trusted_human=True`，
/// 否則 `service.py` 的 `_send_cb` 帶 False），故 RPC 的 `human:` 字首不授權豁免；`:6573-6588` 的 quiet gate 與
/// lease 判斷共用同一個 `human`。
///
/// (A) quiet：前景佔住時命令入列，banner 才武裝 quiet，前景以正式 `OpFinished` 結束後待測命令出列——
///     可信者取得 `StartOp`；非可信者被 execute-time gate 以 `AUTOBOOT_QUIET` 終結且無 `StartOp`。
/// (B) quiet 關閉、已有 human lease：可信者回 `SESSION_INTERACTIVE_BUSY`；非可信者沿用 agent 判斷（Python
///     `suspend_human_interactive`），照常出列。
#[test]
fn wp55_execute_time_trust_matrix() {
    use sw_core::arbiter::SubmitOrigin;

    let console = || SubmitOrigin::HumanConsole {
        client_id: "c1".into(),
    };
    // (source, trusted_human, origin, 預期可信)
    let matrix = [
        // OD-74：RPC 依原始 source 判定的可信 human（`trusted_human=true`）。
        ("human:cli", true, SubmitOrigin::Rpc, true),
        // G7a：明寫 `human:` 字首、非可信的 RPC 一律以 agent 對待。
        ("human:cli", false, SubmitOrigin::Rpc, false),
        ("agent:x", false, SubmitOrigin::Rpc, false),
        // D5：HumanConsole 來源即使旗標為 false 仍可信（OR 語意）。
        ("human:c1", false, console(), true),
    ];

    for (source, trusted_human, origin, trusted) in matrix.clone() {
        let case =
            format!("(A) quiet source={source} trusted_human={trusted_human} origin={origin:?}");
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let hold = h.start_foreground_command("sleep 9");
        let mut req = agent_submit("echo wp55");
        req.source = source.into();
        req.trusted_human = trusted_human;
        req.origin = origin.clone();
        let (resp, effects) = h.rpc_full(SessionRequest::Submit(req));
        let resp = resp.expect("submit");
        assert_eq!(
            resp["ok"],
            PyValue::Bool(true),
            "{case}：quiet 前提交應通過：{resp:?}"
        );
        let cmd_id = resp["cmd_id"].as_str().expect("cmd_id").to_string();
        assert!(
            !wp55_started(&effects, &cmd_id),
            "{case}：前景佔用中不得出列"
        );
        assert_eq!(
            h.reg.get(&cmd_id).expect("registry")["status"],
            PyValue::from("accepted"),
            "{case}：命令應已入列"
        );

        h.rx(BANNER);
        assert!(
            h.fence.with(|f| f.quiet_active),
            "{case}：banner 應於命令入列後武裝 quiet"
        );
        assert_ne!(
            pget(&h.public(), "boot_quiet_remaining_s"),
            PyValue::Null,
            "{case}"
        );

        let epoch = h.epoch();
        let effects = h.feed(ControlEvent::OpFinished {
            op_id: hold.op_id,
            epoch,
            outcome: OpOutcome::CommandResult(sw_proto::pydict! {
                "ok" => true, "stdout" => "", "partial" => false,
            }),
            after_rx_seq: None,
        });
        assert_eq!(
            h.reg.get(&hold.cmd_id).expect("hold")["status"],
            PyValue::from("done"),
            "{case}：前景以正式 OpFinished 結束"
        );
        let rec = h.reg.get(&cmd_id).expect("registry");
        if trusted {
            assert!(
                wp55_started(&effects, &cmd_id),
                "{case}：可信 human 出列時應略過 quiet gate 並取得 StartOp：{rec:?}"
            );
            assert_eq!(rec["status"], PyValue::from("running"), "{case}：{rec:?}");
            assert_eq!(
                rec.get("error_code"),
                Some(&PyValue::Null),
                "{case}：{rec:?}"
            );
            assert_eq!(rec.get("done_at"), Some(&PyValue::Null), "{case}：{rec:?}");
        } else {
            assert!(
                !wp55_started(&effects, &cmd_id),
                "{case}：非可信命令不得取得 StartOp"
            );
            // Python `arbiter.py:465-467`：ok:false → status "error"＋error_code；`retry_after_s` 不在
            // `arbiter.py:455-462` 的複製清單，command.get 不含（同 `execute_time_gate_has_retry_after_sc03`）。
            assert_eq!(rec["status"], PyValue::from("error"), "{case}：{rec:?}");
            assert_eq!(
                rec["error_code"],
                PyValue::from("AUTOBOOT_QUIET"),
                "{case}：{rec:?}"
            );
            assert!(rec.get("retry_after_s").is_none(), "{case}：{rec:?}");
            // 同 source 直接提交：gate 回應本身帶 `retry_after_s`（SC-03），提交時拒絕不產生命令。
            let mut again = agent_submit("echo wp55");
            again.source = source.into();
            again.trusted_human = trusted_human;
            again.origin = origin.clone();
            let (direct, effects) = h.rpc_full(SessionRequest::Submit(again));
            let direct = direct.expect("submit");
            assert_eq!(
                pget(&direct, "error_code"),
                PyValue::from("AUTOBOOT_QUIET"),
                "{case}：{direct:?}"
            );
            assert!(
                matches!(pget(&direct, "retry_after_s"), PyValue::Float(_)),
                "{case}：{direct:?}"
            );
            assert!(direct.get("cmd_id").is_none(), "{case}");
            assert!(
                !effects.iter().any(|e| matches!(e, Effect::StartOp { .. })),
                "{case}：提交時拒絕不得出列"
            );
        }
    }

    for (source, trusted_human, origin, trusted) in matrix {
        let case = format!(
            "(B) human lease source={source} trusted_human={trusted_human} origin={origin:?}"
        );
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let open = h
            .rpc(SessionRequest::InteractiveOpen {
                owner: "human:operator".into(),
                timeout_s: 60.0,
                command: String::new(),
                allow_attached: false,
            })
            .expect("RPC");
        assert_eq!(pget(&open, "ok"), PyValue::Bool(true), "{case}：{open:?}");
        let iid = pget(&open, "interactive_id");
        assert!(!h.fence.with(|f| f.quiet_active), "{case}：quiet 關閉");
        let mut req = agent_submit("echo wp55");
        req.source = source.into();
        req.trusted_human = trusted_human;
        req.origin = origin.clone();
        let (resp, effects) = h.rpc_full(SessionRequest::Submit(req));
        let resp = resp.expect("submit");
        assert_eq!(resp["ok"], PyValue::Bool(true), "{case}：{resp:?}");
        let cmd_id = resp["cmd_id"].as_str().expect("cmd_id").to_string();
        let rec = h.reg.get(&cmd_id).expect("registry");
        if trusted {
            // Python `session_manager.py:6584-6588`：human 且 lease 存在 → SESSION_INTERACTIVE_BUSY，
            // `interactive_session_id` 在 `arbiter.py:455-462` 複製清單內。
            assert!(
                !wp55_started(&effects, &cmd_id),
                "{case}：可信 human 遇 human lease 不得出列執行"
            );
            assert_eq!(rec["status"], PyValue::from("error"), "{case}：{rec:?}");
            assert_eq!(
                rec["error_code"],
                PyValue::from("SESSION_INTERACTIVE_BUSY"),
                "{case}：{rec:?}"
            );
            assert_eq!(rec["interactive_session_id"], iid, "{case}：{rec:?}");
        } else {
            // Python `:6582-6583`：非 human 遇 human lease → suspend_human_interactive，照常執行。
            assert!(
                wp55_started(&effects, &cmd_id),
                "{case}：非可信命令沿用 agent 判斷照常出列：{rec:?}"
            );
            assert_eq!(rec["status"], PyValue::from("running"), "{case}：{rec:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// WP5-5 第 2 項：submit-time 可信來源判定（G7b、OD-74、rulings s2 D5）
// ---------------------------------------------------------------------------

/// submit-time gate 的三種武裝狀態（Python `service._resolve_session_id` 的三個拒絕分支）。
#[derive(Clone, Copy, Debug)]
enum Wp55Gate {
    /// banner 武裝 boot quiet（`boot_quiet_remaining_s` 非 None）。
    Quiet,
    /// prompt 清掉 quiet 但 READY 尚未經 nonce probe 再確認（`ready_reconfirm_pending`）。
    ReconfirmPending,
    /// 逾 `READY_RECONFIRM_MAX_S` 落有界化終態（`ready_reconfirm_failed`）。
    ReconfirmFailed,
}

/// 以前景命令佔住 worker 後建立指定 gate 狀態；回傳佔用命令的 cmd_id。
fn wp55_arm_gate(h: &mut CoreHarness, gate: Wp55Gate) -> String {
    h.to_ready();
    let hold = h.start_foreground_command("sleep 9");
    h.rx(BANNER);
    assert!(
        h.fence.with(|f| f.quiet_active),
        "{gate:?}：banner 應武裝 quiet"
    );
    match gate {
        Wp55Gate::Quiet => {}
        Wp55Gate::ReconfirmPending => {
            h.rx(b"\r\nroot@t:~# ");
        }
        Wp55Gate::ReconfirmFailed => {
            // 推到逾時前 1 秒（timer／Tick 照常投遞），最後 1 秒只推時鐘、不投 Tick：終態翻轉必定發生在
            // submit 的 `expire_reconfirm`（Python `get_session_state` 於 gate 前先 `expire_ready_reconfirm`）。
            h.advance(Duration::from_secs(299));
            h.clock.advance(Duration::from_secs(1));
        }
    }
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("READY"), "{gate:?}：{p:?}");
    assert_eq!(
        p["boot_quiet_remaining_s"] != PyValue::Null,
        matches!(gate, Wp55Gate::Quiet),
        "{gate:?}：{p:?}"
    );
    // 三態武裝當下皆為 pending、尚未落終態（ReconfirmFailed 的翻轉留給 submit，由呼叫端於提交後斷言）。
    assert_eq!(
        p["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "{gate:?}：{p:?}"
    );
    assert_eq!(
        p["ready_reconfirm_failed"],
        PyValue::Bool(false),
        "{gate:?}：{p:?}"
    );
    assert_eq!(
        h.reg.get(&hold.cmd_id).expect("hold")["status"],
        PyValue::from("running"),
        "{gate:?}：佔用命令仍在前景執行"
    );
    hold.cmd_id
}

/// 提交時的 quiet／reconfirm gate 只對非可信者生效：`SubmitReq::is_trusted_human()`（`trusted_human` 旗標 OR
/// `HumanConsole` 來源），永不看 `source` 字首，也不改 `quiet_gate::submit_gate_reject` 的輸出契約。
///
/// 對照 Python `origin/main:sw_core/service.py:1234-1250`（`trusted_human = source_check.is_bare_human` 傳入
/// `_resolve_session_id`）與 `:800-839`（`if not trusted_human and platform != "passthrough"` 才進三個拒絕分支）；
/// `tests/test_stage0_gate_codes.py:123-155`：bare `human` 於 reconfirm pending 時 `ok` 為 True，明寫
/// `human:cli`／`human:spoof` 回 `AUTOBOOT_QUIET`。
///
/// (A) 三種 gate 狀態 × 四種來源：可信者 admission 成功、取得 cmd_id 並以 `accepted` 入列（前景佔用中，不宣稱 TX
///     已放行）；非可信者回應逐鍵等於 Python 分支字面量，且沒有新命令紀錄、沒有入列、沒有 `StartOp`。
/// (B) 既有前置檢查（非 READY、ATTACHED、RECOVERING、FLASHING）不因可信標記而繞過：可信與非可信回應完全相同。
#[test]
fn wp55_submit_time_trust_matrix() {
    use sw_core::arbiter::SubmitOrigin;
    use sw_core::quiet_gate::READY_UNCONFIRMED_HINT;
    use sw_core::session_core::SessionState;

    let console = || SubmitOrigin::HumanConsole {
        client_id: "c1".into(),
    };
    // (source, trusted_human, origin, 預期可信)
    let matrix = [
        // OD-74：RPC 原始值 bare `human` 經 `check_source` 正規化為 `human:cli` 並帶 `trusted_human=true`。
        ("human:cli", true, SubmitOrigin::Rpc, true),
        // 明寫 `human:cli`（含 DF-02 的 `human:` 偽造字首）非可信，一律以 agent 對待。
        ("human:cli", false, SubmitOrigin::Rpc, false),
        ("agent:x", false, SubmitOrigin::Rpc, false),
        // D5：HumanConsole 來源即使旗標為 false 仍可信（OR 語意）。
        ("human:c1", false, console(), true),
    ];
    let submit = |source: &str, trusted_human: bool, origin: &SubmitOrigin| {
        let mut req = agent_submit("echo wp55");
        req.source = source.into();
        req.trusted_human = trusted_human;
        req.origin = origin.clone();
        SessionRequest::Submit(req)
    };

    for gate in [
        Wp55Gate::Quiet,
        Wp55Gate::ReconfirmPending,
        Wp55Gate::ReconfirmFailed,
    ] {
        for (source, trusted_human, origin, trusted) in matrix.clone() {
            let case = format!(
                "(A) {gate:?} source={source} trusted_human={trusted_human} origin={origin:?}"
            );
            let mut h = CoreHarness::new(SHELL_PROFILE);
            let hold = wp55_arm_gate(&mut h, gate);
            let records_before = h.reg.len();
            let pending_before = h.reg.pending(h.core.session_id());
            let (resp, effects) = h.rpc_full(submit(source, trusted_human, &origin));
            let resp = resp.expect("submit");
            // 拒絕回應的 `session` 為提交當下（含 `expire_reconfirm` 翻轉後）的 public session 原樣。
            let public = h.public();
            assert!(
                !effects.iter().any(|e| matches!(e, Effect::StartOp { .. })),
                "{case}：前景佔用中不得出列"
            );
            if trusted {
                assert_eq!(resp["ok"], PyValue::Bool(true), "{case}：{resp:?}");
                let cmd_id = resp["cmd_id"].as_str().expect("cmd_id").to_string();
                assert_ne!(cmd_id, hold, "{case}");
                assert_eq!(h.reg.len(), records_before + 1, "{case}：應新增命令紀錄");
                assert_eq!(
                    h.reg.pending(h.core.session_id()),
                    pending_before + 1,
                    "{case}：應入列"
                );
                let rec = h.reg.get(&cmd_id).expect("registry");
                assert_eq!(rec["status"], PyValue::from("accepted"), "{case}：{rec:?}");
                assert_eq!(rec["source"], PyValue::from(source), "{case}：{rec:?}");
            } else {
                let (code, retry, hint) = match gate {
                    Wp55Gate::Quiet => (
                        "AUTOBOOT_QUIET",
                        Some(pget(&public, "boot_quiet_remaining_s")),
                        "boot quiet window 進行中（疑似板卡自發重開機）；等 session 重新確認 READY 後重送",
                    ),
                    Wp55Gate::ReconfirmPending => (
                        "AUTOBOOT_QUIET",
                        Some(PyValue::Float(5.0)),
                        "boot quiet window 已結束但 READY 尚未重新確認；等 daemon 重新確認 READY 後重送",
                    ),
                    Wp55Gate::ReconfirmFailed => ("READY_UNCONFIRMED", None, READY_UNCONFIRMED_HINT),
                };
                let mut expected = sw_proto::pydict! { "ok" => false, "error_code" => code };
                match retry {
                    Some(retry) => {
                        assert!(matches!(retry, PyValue::Float(_)), "{case}：{retry:?}");
                        expected.insert("retry_after_s", retry);
                        expected.insert("hint", PyValue::from(hint));
                    }
                    None => {
                        expected.insert("hint", PyValue::from(hint));
                        expected.insert("recommended_action", PyValue::from("self_test"));
                    }
                }
                expected.insert("session", PyValue::Dict(public.clone()));
                assert_eq!(keys(&resp), keys(&expected), "{case}：鍵序");
                assert_eq!(resp, expected, "{case}");
                assert_eq!(h.reg.len(), records_before, "{case}：不得新增命令紀錄");
                assert_eq!(
                    h.reg.pending(h.core.session_id()),
                    pending_before,
                    "{case}：不得入列"
                );
            }
            if matches!(gate, Wp55Gate::ReconfirmFailed) {
                assert_eq!(
                    public["ready_reconfirm_failed"],
                    PyValue::Bool(true),
                    "{case}：submit 時的 expire_reconfirm 不因可信而略過，須落有界化終態：{public:?}"
                );
            }
        }
    }

    // (B) 前置檢查不因可信標記而繞過。
    #[derive(Debug)]
    enum Pre {
        Detached,
        Attached,
        NotCommandCapable,
        Recovering,
        Flashing,
    }
    for (pre, code) in [
        (Pre::Detached, "SESSION_NOT_READY"),
        (Pre::Attached, "SESSION_NOT_READY"),
        (Pre::NotCommandCapable, "PROFILE_NOT_COMMAND_CAPABLE"),
        (Pre::Recovering, "SESSION_RECOVERING"),
        (Pre::Flashing, "FLASHING_BUSY"),
    ] {
        let mut h = CoreHarness::new(match pre {
            Pre::NotCommandCapable => SHELL_NO_PROBE_PROFILE,
            _ => SHELL_PROFILE,
        });
        match pre {
            Pre::Detached => {}
            Pre::Attached | Pre::NotCommandCapable => {
                h.to_attached(None);
            }
            Pre::Recovering => {
                h.to_ready();
                h.force_state(SessionState::Recovering);
            }
            Pre::Flashing => {
                h.to_ready();
                h.force_state(SessionState::Flashing);
            }
        }
        let records_before = h.reg.len();
        let (baseline, _) = h.rpc_full(submit("agent:x", false, &SubmitOrigin::Rpc));
        let baseline = baseline.expect("submit");
        assert_eq!(
            pget(&baseline, "error_code"),
            PyValue::from(code),
            "{pre:?}：{baseline:?}"
        );
        for (source, trusted_human, origin, _) in matrix.clone() {
            let case = format!(
                "(B) {pre:?} source={source} trusted_human={trusted_human} origin={origin:?}"
            );
            let (resp, effects) = h.rpc_full(submit(source, trusted_human, &origin));
            let resp = resp.expect("submit");
            assert_eq!(keys(&resp), keys(&baseline), "{case}：鍵序");
            assert_eq!(resp, baseline, "{case}：可信標記不得改變前置檢查回應");
            assert!(resp.get("cmd_id").is_none(), "{case}");
            assert!(
                !effects.iter().any(|e| matches!(e, Effect::StartOp { .. })),
                "{case}"
            );
        }
        assert_eq!(
            h.reg.len(),
            records_before,
            "{pre:?}：前置檢查拒絕不得新增命令紀錄"
        );
    }
}

// ---------------------------------------------------------------------------
// WP7-3：console unlock 的 reboot 前清 RX（G10，Low）
// 對照 Python `sw_core/session_manager.py:6421-6423`：
//   if session.profile.console_unlock_env:
//       # 已重開的舊 root prompt 不可在 recovery 中被當成解鎖證據。
//       bridge.clear_rx_buffer()
// ---------------------------------------------------------------------------

#[test]
fn wp73_reboot_clears_rx_for_console_unlock_avoids_stale_prompt_evidence() {
    const PROFILE: &str = "profiles:\n  cu:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    console_unlock_env: SW_T_UNLOCK\n    console_unlock_idle_s: 0.05\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: cu, act_no: 1, alias: cu+1, device_by_id: /s/by-id/usb-A}\n";
    let h = ActorRig::new(PROFILE);
    h.set_env("SW_T_UNLOCK", "secret123");
    let h = h.ready();
    // 初始 attach 時，假 DUT 回覆 prompt，此時 h.rx 中留有舊的 root prompt。
    assert!(h.rx.tail(100).contains("root@t:"));

    // 模擬 DUT 重開機：清除對一般 \n 的預設回覆；
    // DUT 在收到 reboot 後進入靜默（超過 console_unlock_idle_s），只有在收到 unlock 密鑰時才回覆 prompt。
    h.dev.clear_replies();
    h.dev.on_tx_match(
        r"secret123",
        Box::new(|_| b"\r\nroot@t:/# ".to_vec()),
    );
    h.dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            format!("__READY__{token}\r\nroot@t:/# ").into_bytes()
        }),
    );

    let id = h.submit_ok("reboot");
    wait_tx(&h, b"reboot\n");
    advance_until(&h, Duration::from_millis(100), "reboot 收尾", |h| {
        is_done(h, &id)
    });
    h.wait_state("RECOVERING");

    // 推進時鐘以越過 boot quiet window (2.0s) 與 console_unlock_idle_s (0.05s)
    advance_until(&h, Duration::from_millis(200), "恢復 READY", |h| {
        state_of(h) == "READY"
    });

    let tx = String::from_utf8_lossy(&h.dev.take_tx()).into_owned();
    assert!(
        tx.contains("secret123"),
        "reboot 後的 unlock 流程必須送出 unlock 密鑰，不得誤用舊 root prompt 當作解鎖證據；實際 TX: {tx:?}"
    );
}

#[derive(Clone, Copy, Debug)]
enum I1R16TimeoutEntry {
    Silence,
    OperationDeadline,
}

impl I1R16TimeoutEntry {
    fn configure(self, request: &mut sw_core::arbiter::SubmitReq) {
        match self {
            Self::Silence => {
                request.timeout_s = 30.0;
                request.expected_duration_s = Some(120.0);
            }
            Self::OperationDeadline => request.timeout_s = 0.2,
        }
    }

    fn advance(self, manager: &ManagerRig) {
        match self {
            Self::Silence => manager.clock.advance(Duration::from_secs(31)),
            Self::OperationDeadline => manager.clock.advance(Duration::from_millis(201)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum I294R17TimeoutEntry {
    Silence,
    OperationDeadline,
}

impl I294R17TimeoutEntry {
    fn configure(self, request: &mut sw_core::arbiter::SubmitReq) {
        match self {
            Self::Silence => {
                request.timeout_s = 30.0;
                request.expected_duration_s = Some(120.0);
            }
            Self::OperationDeadline => request.timeout_s = 0.2,
        }
    }

    fn advance_actor(self, rig: &ActorRig) {
        match self {
            Self::Silence => i294_r10_advance_clock(rig, Duration::from_secs(31)),
            Self::OperationDeadline => i294_r10_advance_clock(rig, Duration::from_millis(201)),
        }
    }
}

fn i294_r17_submit_no_echo_actor(
    h: &ActorRig,
    command: &str,
    timeout_entry: I294R17TimeoutEntry,
) -> String {
    let (wait_entered_tx, wait_entered_rx) = crossbeam_channel::bounded(1);
    h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        let _ = wait_entered_tx.send(());
    })));
    let id = h.submit_with(command, |request| timeout_entry.configure(request));
    wait_tx(h, format!("{command}\n").as_bytes());
    wait_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("agent command completion waiter 已開始");
    id
}

fn i294_r17_push_actor_rx_and_wait(h: &ActorRig, bytes: &[u8]) {
    let (checks_before, _) = h.rx.snapshot_wait_progress_for_test();
    let end = h
        .rx
        .snapshot_len()
        .saturating_add(String::from_utf8_lossy(bytes).chars().count() as u64);
    h.inject_rx_reader_processed(bytes);
    assert!(
        h.rx.wait_for_snapshot_wait_progress_for_test(checks_before, end, Duration::from_secs(5)),
        "completion evaluator 已檢查 RX"
    );
}

fn i294_r17_push_actor_rx_and_wait_accepted(h: &ActorRig, bytes: &[u8]) {
    let expected = String::from_utf8_lossy(bytes).into_owned();
    let prompt = expected
        .rsplit("\r\n")
        .next()
        .expect("測試 RX 包含完整 prompt")
        .to_owned();
    let rx = Arc::clone(&h.rx);
    let rx_revision_before = rx.snapshot_from(0).revision;
    let prompt_match = prompt.clone();
    let (accepted_rx, resume_tx) = pause_on_snapshot_accepted(&rx, move |snapshot| {
        snapshot.revision > rx_revision_before && snapshot.text.ends_with(&prompt_match)
    });
    h.inject_rx_reader_processed(bytes);
    let accepted = accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("evaluator 已接受本次 human prompt snapshot");
    assert!(accepted.ends_with(&prompt), "{accepted:?}");
    resume_tx
        .send(())
        .expect("釋放已接受的 human prompt snapshot");
}

fn i294_wait_command_snapshot_accepted(h: &ActorRig, id: &str) -> String {
    assert_eq!(
        h.command_get(id)["status"],
        PyValue::from("running"),
        "唯一執行中的本次命令仍等待 evaluator snapshot"
    );
    let accepted = wait_for_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.is_empty() || snapshot.text.ends_with("root@t:/# ")
    });
    assert!(
        accepted.is_empty() || accepted.ends_with("root@t:/# "),
        "本次 command waiter 的 timeout snapshot 必須是空輸出或完整 prompt：{accepted:?}"
    );
    accepted
}

fn i294_r17_assert_timeout_partial(record: &PyDict) {
    assert_eq!(record.get("status"), Some(&PyValue::from("error")), "{record:?}");
    assert_eq!(record.get("error_code"), Some(&PyValue::from("PROMPT_TIMEOUT")), "{record:?}");
    assert_eq!(record.get("partial"), Some(&PyValue::Bool(true)), "{record:?}");
    assert_eq!(record.get("recovery_action"), Some(&PyValue::from("NONE")), "{record:?}");
}

fn i1_r16_manager_tx_payloads(manager: &ManagerRig) -> Vec<Vec<u8>> {
    manager
        .wal_rows()
        .into_iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("TX"))
        .map(|row| b64(&row))
        .collect()
}

fn i294_r17_manager_human_tx_payloads(manager: &ManagerRig) -> Vec<Vec<u8>> {
    manager
        .wal_rows()
        .into_iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row
                    .get("source")
                    .and_then(PyValue::as_str)
                    .is_some_and(|source| source.starts_with("human:"))
        })
        .map(|row| b64(&row))
        .collect()
}

fn i1_r16_reconnect_after_old_human(
    prompt_returned: bool,
) -> (
    ManagerRig,
    Arc<sw_core::uart_bridge::RxShared>,
    sw_pal::fakes::serial::FakeDevice,
) {
    let manager = ManagerRig::single_target(SHELL_PROFILE).ready();
    let sid = manager.mgr.resolve("COM0").expect("COM0 session");
    let (old_rx, _, _, old_epoch) = manager
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("舊 bridge snapshot");
    old_rx.record_human_tx_for_test(b"echo R16_OLD\n", &*manager.clock);

    if prompt_returned {
        let reply = b"echo R16_OLD\r\nR16_OLD\r\nroot@t:/# ";
        let expected = old_rx.total_bytes().saturating_add(reply.len() as u64);
        manager.dev.push_rx(reply);
        assert!(
            old_rx.wait_for_reader_bytes_for_test(expected, Duration::from_secs(5)),
            "舊 epoch human prompt 已經由 reader 收到"
        );
    }

    manager.retarget_by_id(DEVICE_BY_ID, "/dev/ttyNEW-R16");
    manager.wait_state("COM0", "READY");
    let (new_rx, _, _, new_epoch) = manager
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("新 bridge snapshot");
    assert!(!Arc::ptr_eq(&old_rx, &new_rx), "重接流程建立新 RX epoch");
    assert_ne!(old_epoch, new_epoch, "重接流程前進 bridge epoch");
    assert!(
        Arc::ptr_eq(&old_rx.actor_dispatch_gate(), &new_rx.actor_dispatch_gate()),
        "同一 session 的兩個 bridge 共用 session gate"
    );
    let new_device = manager.device("/dev/ttyNEW-R16");
    (manager, new_rx, new_device)
}

fn i1_r16_submit_manager_command(
    manager: &ManagerRig,
    command: &str,
    timeout_entry: I1R16TimeoutEntry,
) -> String {
    let sid = manager.mgr.resolve("COM0").expect("COM0 session");
    let mut request = agent_submit(command);
    timeout_entry.configure(&mut request);
    let response = manager
        .mgr
        .route(&sid, SessionRequest::Submit(request), Duration::from_secs(5))
        .unwrap_or_else(|error| panic!("command.submit: {}", error.message));
    response
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("command.submit 回傳 cmd_id")
        .to_string()
}

fn i1_r16_push_rx_and_wait(
    rx: &sw_core::uart_bridge::RxShared,
    device: &sw_pal::fakes::serial::FakeDevice,
    data: &[u8],
    checks_before: u64,
) {
    let expected_bytes = rx.total_bytes().saturating_add(data.len() as u64);
    let expected_end = rx
        .snapshot_len()
        .saturating_add(String::from_utf8_lossy(data).chars().count() as u64);
    device.push_rx(data);
    assert!(
        rx.wait_for_reader_bytes_for_test(expected_bytes, Duration::from_secs(5)),
        "RX reader 已追加指定 bytes"
    );
    assert!(
        rx.wait_for_snapshot_wait_progress_for_test(
            checks_before,
            expected_end,
            Duration::from_secs(5)
        ),
        "completion evaluator 已檢查本次 RX snapshot"
    );
}

fn i1_r16_push_rx_reader_and_wait(
    rx: &sw_core::uart_bridge::RxShared,
    device: &sw_pal::fakes::serial::FakeDevice,
    data: &[u8],
) {
    let expected_bytes = rx.total_bytes().saturating_add(data.len() as u64);
    device.push_rx(data);
    assert!(
        rx.wait_for_reader_bytes_for_test(expected_bytes, Duration::from_secs(5)),
        "RX reader 已追加指定 bytes"
    );
}

fn i1_r16_wait_for_command_tx(manager: &ManagerRig, command: &str) {
    let payload = format!("{command}\n").into_bytes();
    wait_until("i294 R16 command TX", || {
        i1_r16_manager_tx_payloads(manager)
            .iter()
            .any(|written| written == &payload)
    });
}

fn i1_r16_finish_if_running(
    manager: &ManagerRig,
    rx: &sw_core::uart_bridge::RxShared,
    cmd_id: &str,
    timeout_entry: I1R16TimeoutEntry,
) -> PyDict {
    let current = manager.reg.get(cmd_id).expect("command record");
    let mut is_terminal = current
        .get("done_at")
        .is_some_and(|done| !done.is_null());
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while !is_terminal {
        timeout_entry.advance(manager);
        // RX snapshot wait 以 50 ms 實時切片重看 FakeClock；留出一個切片讓 waiter 收斂，
        // silence 入口若先觀察到命令窗口 RX，下一輪仍需再越過一個 silence interval。
        std::thread::sleep(Duration::from_millis(80));
        let record = manager.reg.get(cmd_id).expect("command record");
        is_terminal = record.get("done_at").is_some_and(|done| !done.is_null());
        assert!(
            is_terminal || Instant::now() < wait_deadline,
            "i294 R16 command terminal wait expired: {record:?}, state={:?}, rx_tail={:?}, clock_ns={}, progress={:?}",
            manager.session("COM0").get("state"),
            rx_tail(manager),
            manager.clock.mono_ns(),
            rx.snapshot_wait_progress_for_test()
        );
    }
    manager.reg.get(cmd_id).expect("terminal command record")
}

fn rx_tail(manager: &ManagerRig) -> Option<String> {
    let sid = manager.mgr.resolve("COM0")?;
    let (rx, _, _, _) = manager.mgr.actor_snapshot_for_test(&sid)?;
    Some(rx.tail(80))
}

fn i1_r16_close_manager(manager: ManagerRig) {
    let _ = manager.mgr.shutdown(Duration::from_secs(5));
}

#[test]
fn i294_r16_epoch_human_counter_domain_matrix() {
    let mut mismatches = Vec::new();

    for timeout_entry in [
        I1R16TimeoutEntry::Silence,
        I1R16TimeoutEntry::OperationDeadline,
    ] {
        // 舊 epoch human 已收到 prompt；新 epoch 無 human TX。無 echo 的新命令仍須正常完成。
        let (manager, rx, device) = i1_r16_reconnect_after_old_human(true);
        let tx_count = i1_r16_manager_tx_payloads(&manager).len();
        let command = format!("printf R16_SETTLED_{timeout_entry:?}");
        let (started_tx, started_rx) = crossbeam_channel::bounded(1);
        rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            let _ = started_tx.send(());
        })));
        let cmd_id = i1_r16_submit_manager_command(&manager, &command, timeout_entry);
        i1_r16_wait_for_command_tx(&manager, &command);
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("command completion waiter 已開始");
        let (matched_rx, resume_tx) = pause_on_snapshot_match(&rx, |snapshot| {
            snapshot.text.contains("SETTLED_RESULT") && snapshot.text.ends_with("root@t:/# ")
        });
        i1_r16_push_rx_reader_and_wait(
            &rx,
            &device,
            b"SETTLED_RESULT\r\nroot@t:/# ",
        );
        let matched = matched_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("R16 evaluator 已接受本次 SETTLED_RESULT prompt snapshot");
        assert!(matched.contains("SETTLED_RESULT") && matched.ends_with("root@t:/# "));
        bc22_assert_zero_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            &format!("i294_r16_epoch settled pre-commit ({timeout_entry:?})"),
        );
        resume_tx
            .send(())
            .expect("釋放已接受的 R16 settled completion snapshot");
        wait_until("R16 settled command 已在 deadline 前結算", || {
            manager.reg.get(&cmd_id).is_some_and(|record| {
                record.get("status") == Some(&PyValue::from("done"))
            })
        });
        timeout_entry.advance(&manager);
        let record = i1_r16_finish_if_running(&manager, &rx, &cmd_id, timeout_entry);
        rx.set_snapshot_wait_match_hook_for_test(None);
        bc22_assert_cmd_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &["SETTLED_RESULT", "root@t:/# "],
            &format!("i294_r16_epoch settled terminal ({timeout_entry:?})"),
        );
        if record.get("status") != Some(&PyValue::from("done"))
            || record.get("stdout") != Some(&PyValue::from("SETTLED_RESULT"))
            || record.get("partial") != Some(&PyValue::Bool(false))
        {
            mismatches.push(format!(
                "settled old epoch／{timeout_entry:?}: status={:?}, stdout={:?}, partial={:?}",
                record.get("status"),
                record.get("stdout"),
                record.get("partial")
            ));
        }
        let tx = i1_r16_manager_tx_payloads(&manager)
            .into_iter()
            .skip(tx_count)
            .collect::<Vec<_>>();
        if tx != [format!("{command}\n").into_bytes()] {
            mismatches.push(format!("settled old epoch／{timeout_entry:?}: unexpected TX {tx:?}"));
        }
        i1_r16_close_manager(manager);

        // 新 epoch 已有完成的人類 prompt；command TX 後的 human TX 仍使無 echo prompt 保持歧義。
        let (manager, rx, device) = i1_r16_reconnect_after_old_human(true);
        rx.record_human_tx_for_test(b"echo R16_BASELINE\n", &*manager.clock);
        let baseline_prompt = b"echo R16_BASELINE\r\nR16_BASELINE\r\nroot@t:/# ";
        let expected = rx.total_bytes().saturating_add(baseline_prompt.len() as u64);
        device.push_rx(baseline_prompt);
        assert!(rx.wait_for_reader_bytes_for_test(expected, Duration::from_secs(5)));

        let tx_count = i1_r16_manager_tx_payloads(&manager).len();
        let command = format!("printf R16_INTERLEAVED_{timeout_entry:?}");
        let (started_tx, started_rx) = crossbeam_channel::bounded(1);
        rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            let _ = started_tx.send(());
        })));
        let cmd_id = i1_r16_submit_manager_command(&manager, &command, timeout_entry);
        i1_r16_wait_for_command_tx(&manager, &command);
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("command completion waiter 已開始");
        rx.record_human_tx_for_test(b"echo R16_WINDOW\n", &*manager.clock);
        let rx_revision_before = rx.snapshot_from(0).revision;
        let (evaluated_rx, resume_evaluation_tx) =
            pause_on_snapshot_accepted(&rx, move |snapshot| {
                snapshot.revision > rx_revision_before
                    && snapshot.text.contains("R16_WINDOW")
                    && snapshot.text.ends_with("root@t:/# ")
            });
        i1_r16_push_rx_reader_and_wait(
            &rx,
            &device,
            b"echo R16_WINDOW\r\nR16_WINDOW\r\nroot@t:/# ",
        );
        let evaluated = evaluated_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| {
                panic!(
                    "R16 evaluator 已接受本次 human window prompt snapshot: window={:?}, progress={:?}",
                    rx.snapshot_from(0).text,
                    rx.snapshot_wait_progress_for_test()
                )
            });
        assert!(evaluated.contains("R16_WINDOW") && evaluated.ends_with("root@t:/# "));
        resume_evaluation_tx
            .send(())
        .expect("釋放已接受的 R16 human window snapshot");
        let after_prompt = manager.reg.get(&cmd_id).expect("command record");
        if after_prompt.get("status") != Some(&PyValue::from("running")) {
            mismatches.push(format!(
                "window human／{timeout_entry:?}: command left running at human prompt: {after_prompt:?}"
            ));
        }
        bc22_assert_zero_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            &format!("i294_r16_epoch window human running ({timeout_entry:?})"),
        );
        let record = i1_r16_finish_if_running(&manager, &rx, &cmd_id, timeout_entry);
        bc22_assert_zero_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            &format!("i294_r16_epoch window human terminal ({timeout_entry:?})"),
        );
        if record.get("status") != Some(&PyValue::from("error"))
            || record.get("error_code") != Some(&PyValue::from("PROMPT_TIMEOUT"))
            || record.get("partial") != Some(&PyValue::Bool(true))
            || record.get("recovery_action") != Some(&PyValue::from("NONE"))
        {
            mismatches.push(format!(
                "window human／{timeout_entry:?}: expected timeout partial, got {record:?}"
            ));
        }
        let tx = i1_r16_manager_tx_payloads(&manager)
            .into_iter()
            .skip(tx_count)
            .collect::<Vec<_>>();
        if tx != [format!("{command}\n").into_bytes()] {
            mismatches.push(format!("window human／{timeout_entry:?}: rescue or retry TX {tx:?}"));
        }
        i1_r16_close_manager(manager);
    }

    assert!(mismatches.is_empty(), "R16 計數域回歸：\n{}", mismatches.join("\n"));
}

#[test]
fn i294_r16_unsettled_human_remains_pending_after_reconnect() {
    let mut mismatches = Vec::new();
    for timeout_entry in [
        I1R16TimeoutEntry::Silence,
        I1R16TimeoutEntry::OperationDeadline,
    ] {
        let (manager, rx, device) = i1_r16_reconnect_after_old_human(false);
        // 新 epoch human TX 後的結尾 prompt 位於最新邊界之後，應結清接管時尚未結案的 human。
        rx.record_human_tx_for_test(b"echo R16_NEW_EPOCH\n", &*manager.clock);
        let new_epoch_prompt = b"echo R16_NEW_EPOCH\r\nR16_NEW_EPOCH\r\nroot@t:/# ";
        let expected = rx.total_bytes().saturating_add(new_epoch_prompt.len() as u64);
        device.push_rx(new_epoch_prompt);
        assert!(rx.wait_for_reader_bytes_for_test(expected, Duration::from_secs(5)));

        let tx_count = i1_r16_manager_tx_payloads(&manager).len();
        let command = format!("printf R16_PENDING_{timeout_entry:?}");
        let (started_tx, started_rx) = crossbeam_channel::bounded(1);
        rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
            let _ = started_tx.send(());
        })));
        let cmd_id = i1_r16_submit_manager_command(&manager, &command, timeout_entry);
        i1_r16_wait_for_command_tx(&manager, &command);
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("command completion waiter 已開始");
        let (matched_tx, matched_rx) = crossbeam_channel::bounded(1);
        let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
        rx.set_snapshot_wait_match_hook_for_test(Some(Arc::new(move |snapshot| {
            if snapshot.text.contains("PENDING_RESULT") && snapshot.text.ends_with("root@t:/# ") {
                matched_tx
                    .send(snapshot.clone())
                    .expect("R16 測試等待新 epoch human prompt 的完成 snapshot");
                resume_rx
                    .recv()
                    .expect("R16 測試釋放新 epoch human prompt 的完成判定");
            }
        })));
        i1_r16_push_rx_reader_and_wait(
            &rx,
            &device,
            b"PENDING_RESULT\r\nroot@t:/# ",
        );
        let accepted = matched_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("R16 evaluator 應先接受本次 new epoch human prompt completion snapshot");
        assert!(accepted.text.contains("PENDING_RESULT"), "{accepted:?}");
        assert!(accepted.text.ends_with("root@t:/# "), "{accepted:?}");
        bc22_assert_zero_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            &format!("i294_r16_unsettled pre-commit ({timeout_entry:?})"),
        );
        resume_tx
            .send(())
            .expect("R16 測試應釋放已接受的完成 snapshot");
        wait_until("R16 new epoch human prompt command 已在 deadline 前結算", || {
            manager.reg.get(&cmd_id).is_some_and(|record| {
                record.get("status") == Some(&PyValue::from("done"))
            })
        });
        timeout_entry.advance(&manager);
        let record = i1_r16_finish_if_running(&manager, &rx, &cmd_id, timeout_entry);
        rx.set_snapshot_wait_match_hook_for_test(None);
        bc22_assert_cmd_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &["PENDING_RESULT", "root@t:/# "],
            &format!("i294_r16_unsettled terminal ({timeout_entry:?})"),
        );
        if record.get("status") != Some(&PyValue::from("done"))
            || record.get("stdout") != Some(&PyValue::from("PENDING_RESULT"))
            || record.get("partial") != Some(&PyValue::Bool(false))
        {
            mismatches.push(format!(
                "new epoch human prompt／{timeout_entry:?}: expected normal completion, got {record:?}"
            ));
        }
        let tx = i1_r16_manager_tx_payloads(&manager)
            .into_iter()
            .skip(tx_count)
            .collect::<Vec<_>>();
        if tx != [format!("{command}\n").into_bytes()] {
            mismatches.push(format!("pending old human／{timeout_entry:?}: rescue or retry TX {tx:?}"));
        }
        i1_r16_close_manager(manager);
    }
    assert!(mismatches.is_empty(), "未結案 human 接管規則：\n{}", mismatches.join("\n"));
}

#[test]
fn i294_r17_human_prompt_must_follow_tx_boundary() {
    for (suffix_name, suffix) in [
        ("BEL", b"\x07".as_slice()),
        ("ANSI", b"\x1b[?25h".as_slice()),
    ] {
        for timeout_entry in [
            I294R17TimeoutEntry::Silence,
            I294R17TimeoutEntry::OperationDeadline,
        ] {
            let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
            let console = h.attach_pty_console(&format!("i294-r17-{suffix_name}-{timeout_entry:?}"));
            let (timeout_seen_tx, timeout_seen_rx) = crossbeam_channel::bounded(1);
            let (release_timeout_tx, release_timeout_rx) = crossbeam_channel::bounded(1);
            let timeout_hook_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let timeout_hook_once = Arc::clone(&timeout_hook_called);
            h.rx.set_snapshot_wait_deadline_hook_for_test(Some(Arc::new(move || {
                if !timeout_hook_once.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    timeout_seen_tx.send(()).expect("completion timeout 已到期");
                    release_timeout_rx
                        .recv_timeout(Duration::from_secs(10))
                        .expect("釋放 completion timeout barrier");
                }
            })));
            let tx_count = h.wal_tx_payloads().len();
            h.inject_rx_reader_processed(b"root@t:/# ");

            console.push_input(b"echo R17_HUMAN\n");
            wait_tx(&h, b"echo R17_HUMAN\n");
            h.wait_for("human writer report 收斂", |rig| {
                rig.rx.human_in_flight_for_test() == 0
                    && rig.rx.human_tx_state().generation > 0
            });

            let before_suffix = h.rx.total_bytes();
            h.dev.push_rx(suffix);
            assert!(h.rx.wait_for_reader_bytes_for_test(
                before_suffix + suffix.len() as u64,
                Duration::from_secs(5),
            ));

            let id = i294_r17_submit_no_echo_actor(
                &h,
                "printf R17_AGENT",
                timeout_entry,
            );
            i294_r17_push_actor_rx_and_wait_accepted(&h, b"R17_HUMAN\r\nroot@t:/# ");
            let before_timeout = h.command_get(&id);
            assert_eq!(
                before_timeout.get("status"),
                Some(&PyValue::from("running")),
                "{suffix_name} 舊 prompt 不得讓無 echo agent 命令提前完成：{before_timeout:?}"
            );
            bc22_assert_zero_decision_meta(
                &h,
                &id,
                &format!("i294_r17_human_prompt running ({suffix_name}/{timeout_entry:?})"),
            );

            timeout_entry.advance_actor(&h);
            timeout_seen_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("指定 timeout 入口已到期");
            let second_wait = if timeout_entry == I294R17TimeoutEntry::Silence {
                let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
                let (evaluated_rx, resume_evaluation_tx) =
                    pause_on_snapshot_accepted(&h.rx, |snapshot| {
                        snapshot.text.contains("R17_HUMAN")
                            && snapshot.text.ends_with("root@t:/# ")
                    });
                h.rx
                    .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
                        entered_tx.send(()).expect("RX 活動後重新開始靜默窗口");
                    })));
                Some((entered_rx, evaluated_rx, resume_evaluation_tx))
            } else {
                None
            };
            release_timeout_tx
                .send(())
                .expect("釋放指定 timeout 入口");
            if let Some((second_wait, evaluated_rx, resume_evaluation_tx)) = second_wait {
                second_wait
                    .recv_timeout(Duration::from_secs(5))
                    .expect("RX 活動後已開始新的靜默窗口");
                let evaluated = evaluated_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("第二個靜默 waiter 已評估本回合 human prompt");
                assert!(evaluated.contains("R17_HUMAN") && evaluated.ends_with("root@t:/# "));
                resume_evaluation_tx
                    .send(())
                    .expect("釋放第二個靜默 waiter 的 human prompt snapshot");
                timeout_entry.advance_actor(&h);
            }
            let record = h.wait_done(&id);
            bc22_assert_zero_decision_meta(
                &h,
                &id,
                &format!("i294_r17_human_prompt terminal ({suffix_name}/{timeout_entry:?})"),
            );
            i294_r17_assert_timeout_partial(&record);
            assert_eq!(h.get_state()["state"], PyValue::from("READY"));
            assert_eq!(
                wal_tx_bytes_since(&h, tx_count),
                b"echo R17_HUMAN\nprintf R17_AGENT\n",
                "{suffix_name}/{timeout_entry:?}: no rescue or retry TX"
            );
        }
    }
}

#[test]
fn i294_r18_prompt_received_before_human_os_write_return_is_before_boundary() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-r18-write-boundary");
    let rx = Arc::clone(&h.rx);
    let dev = h.dev.clone();
    let first_submit = Arc::new(AtomicBool::new(false));
    let first_submit_hook = Arc::clone(&first_submit);
    let (prompt_seen_tx, prompt_seen_rx) = crossbeam_channel::bounded(1);
    h.dev.on_os_submit(Box::new(move || {
        if first_submit_hook.swap(true, Ordering::AcqRel) {
            return;
        }
        let prompt = b"root@t:/# ";
        let expected = rx.total_bytes().saturating_add(prompt.len() as u64);
        dev.push_rx(prompt);
        assert!(rx.wait_for_reader_bytes_for_test(expected, Duration::from_secs(5)));
        prompt_seen_tx.send(()).expect("OS write 前 prompt 已由 reader 收到");
    }));

    console.push_input(b"echo R18_WRITE_BOUNDARY\n");
    prompt_seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("human writer 在 OS write 之前收到完整 prompt");
    wait_tx(&h, b"echo R18_WRITE_BOUNDARY\n");
    h.wait_for("human writer report 與 guard 收斂", |rig| {
        rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().generation > 0
    });

    assert!(
        h.rx.human_tx_state().pending_human,
        "write 返回前已追加的 prompt 必須位於 post-write watermark 之前，不能結案"
    );
}

#[test]
fn i294_r18_split_prompt_settles_only_after_complete_post_boundary_line() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-r18-split-prompt");
    console.push_input(b"echo R18_SPLIT\n");
    wait_tx(&h, b"echo R18_SPLIT\n");
    h.wait_for("human writer report 收斂", |rig| {
        rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
    });

    h.inject_rx_reader_processed(b"\r\nroot@t:/");
    assert!(
        h.rx.human_tx_state().pending_human,
        "分包 prompt 尚未形成完整尾端行時保持 pending"
    );
    h.inject_rx_reader_processed(b"# ");
    assert!(
        !h.rx.human_tx_state().pending_human,
        "清理後完整 prompt 位於邊界之後時應結案"
    );
}

#[test]
fn i294_r18_prompt_line_start_before_tx_boundary_does_not_settle() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-r18-cross-boundary-line");
    h.inject_rx_reader_processed(b"x");
    console.push_input(b"echo R18_CROSS_BOUNDARY\n");
    wait_tx(&h, b"echo R18_CROSS_BOUNDARY\n");
    h.wait_for("human writer report 收斂", |rig| {
        rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
    });
    h.inject_rx_reader_processed(b"root@t:/# ");

    assert!(
        h.rx.human_tx_state().pending_human,
        "完整清理視窗的最後一行起點在 TX 邊界之前，不得用切片開頭當行首"
    );
}

#[test]
fn i294_r18_trimmed_line_start_does_not_settle() {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console("i294-r18-trimmed-line-start");
    h.inject_rx_reader_processed(b"x");
    console.push_input(b"echo R18_TRIMMED\n");
    wait_tx(&h, b"echo R18_TRIMMED\n");
    h.wait_for("human writer report 收斂", |rig| {
        rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
    });

    let mut redraw = vec![b'x'; 131_072];
    redraw.extend(std::iter::repeat_n(b'\x08', 131_072));
    redraw.extend_from_slice(b"root@t:/# ");
    h.inject_rx_reader_processed(&redraw);
    assert!(h.rx.snapshot_from(0).trimmed_before_from, "RX window 確實已修剪");
    assert!(
        h.rx.human_tx_state().pending_human,
        "行首被修剪且無法證明位於邊界之後時保持 pending"
    );
}

fn i294_r18_cross_boundary_timeout(timeout_entry: I294R17TimeoutEntry) {
    let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = h.attach_pty_console(&format!("i294-r18-cross-timeout-{timeout_entry:?}"));
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let tx_count = h.wal_tx_payloads().len();
    h.inject_rx_reader_processed(b"x");
    console.push_input(b"echo R18_TIMEOUT_HUMAN\n");
    wait_tx(&h, b"echo R18_TIMEOUT_HUMAN\n");
    h.wait_for("human writer report 收斂", |rig| {
        rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
    });
    h.inject_rx_reader_processed(b"root@t:/# ");

    let (timeout_seen_tx, timeout_seen_rx) = crossbeam_channel::bounded(1);
    let (release_timeout_tx, release_timeout_rx) = crossbeam_channel::bounded(1);
    h.rx
        .set_snapshot_wait_deadline_hook_for_test(Some(Arc::new(move || {
            timeout_seen_tx.send(()).expect("指定 timeout 入口已到期");
            release_timeout_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("釋放 timeout barrier");
        })));
    let id = i294_r17_submit_no_echo_actor(&h, "printf R18_NO_ECHO", timeout_entry);
    i294_wait_command_snapshot_accepted(&h, &id);
    timeout_entry.advance_actor(&h);
    timeout_seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("指定 timeout 入口抵達受控 barrier");
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r18_cross_boundary at deadline ({timeout_entry:?})"));
    release_timeout_tx.send(()).expect("釋放 timeout barrier");
    let record = h.wait_done(&id);
    bc22_assert_zero_decision_meta(&h, &id, &format!("i294_r18_cross_boundary terminal ({timeout_entry:?})"));
    i294_r17_assert_timeout_partial(&record);
    assert_eq!(record["stdout"], PyValue::from(""), "{record:?}");
    assert_eq!(h.get_state()["state"], PyValue::from("READY"));
    assert_eq!(
        wal_tx_bytes_since(&h, tx_count),
        b"echo R18_TIMEOUT_HUMAN\nprintf R18_NO_ECHO\n",
        "human／agent 真實路徑不得重送或送救援 TX"
    );
}

#[test]
fn i294_r18_cross_boundary_prompt_silence_timeout_has_no_rescue_tx() {
    i294_r18_cross_boundary_timeout(I294R17TimeoutEntry::Silence);
}

#[test]
fn i294_r18_cross_boundary_prompt_operation_deadline_has_no_rescue_tx() {
    i294_r18_cross_boundary_timeout(I294R17TimeoutEntry::OperationDeadline);
}

#[test]
fn i294_r18_late_old_writer_accepted_prompt_uses_active_epoch() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let h = ActorRig::new(SHELL_PROFILE).ready();
    let old_rx = Arc::clone(&h.rx);
    let old_epoch = old_rx.watermark().0;
    let new_epoch = old_epoch.saturating_add(1);
    let new_rx = sw_core::uart_bridge::RxShared::new_with_actor_dispatch_gate(
        131_072,
        h.clock.mono_ns(),
        old_rx.actor_dispatch_gate(),
    );
    let (write_seen_tx, write_seen_rx) = crossbeam_channel::bounded(1);
    let (release_write_tx, release_write_rx) = crossbeam_channel::bounded(1);
    let once = Arc::new(AtomicBool::new(false));
    let once_hook = Arc::clone(&once);
    h.dev.on_os_submit_after_write(Box::new(move || {
        if once_hook.swap(true, Ordering::AcqRel) {
            return;
        }
        write_seen_tx.send(()).expect("old human bytes 已寫入 OS");
        release_write_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("釋放 observer 登錄前的 old writer barrier");
    }));

    let (report_seen_tx, report_seen_rx) = crossbeam_channel::bounded(1);
    let (release_report_tx, release_report_rx) = crossbeam_channel::bounded(1);
    old_rx.set_human_tx_report_hook_for_test(Some(Arc::new(move || {
        report_seen_tx.send(()).expect("old human report barrier");
        release_report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("釋放 old writer report barrier");
    })));
    let tx = h.tx_handle();
    let permit = i294_r10_human_line_permit(&h, 9_294_180);
    let (reply, report_rx) = crossbeam_channel::bounded(1);
    let job = sw_core::tx_writer::TxJob {
        permit,
        payload: b"echo R18_LATE_OLD\n".to_vec(),
        reply,
        aggregate: None,
    };
    let (_, guard) = old_rx
        .submit_human_job_for_test(&tx, job)
        .expect("真實 TxWriter 接受 human job 入列");
    write_seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("old OS write 已完成但 observer 尚未登錄");

    new_rx.activate_epoch_for_test(new_epoch);
    new_rx.append(b"root@t:/# ", h.clock.mono_ns(), new_epoch, 1);
    release_write_tx.send(()).expect("釋放 old OS write closure");
    report_seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("old writer 結果已形成，report 尚未釋放");
    assert!(
        new_rx.human_tx_state().pending_human,
        "guard/report 未收斂前，新 epoch prompt 不得提前結案"
    );
    release_report_tx.send(()).expect("釋放 old writer report");
    report_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("old human writer report 已交付");
    drop(guard);

    assert!(
        !new_rx.human_tx_state().pending_human,
        "old writer 的成功 submit 登錄到 active epoch offset 0 後，已有新 epoch prompt 應可結案"
    );
}

#[derive(Clone, Copy, Debug)]
enum I294R18WriterOutcome {
    Accepted,
    Pending,
    WouldBlock,
    NotSubmitted,
}

fn i294_r18_run_writer_handoff_case(
    outcome: I294R18WriterOutcome,
    had_pending: bool,
    prompt_before_guard_release: bool,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, Ordering};

    let h = ActorRig::new(SHELL_PROFILE).ready();
    let old_rx = Arc::clone(&h.rx);
    let old_epoch = old_rx.watermark().0;
    let new_epoch = old_epoch.saturating_add(1);
    let new_rx = sw_core::uart_bridge::RxShared::new_with_actor_dispatch_gate(
        131_072,
        h.clock.mono_ns(),
        old_rx.actor_dispatch_gate(),
    );
    if had_pending {
        old_rx.record_human_tx_for_test(b"echo R18_PRIOR\n", &*h.clock);
        if !old_rx.human_tx_state().pending_human {
            return Err("前置條件：接管前 human pending 未建立".into());
        }
    }

    let (report_seen_tx, report_seen_rx) = crossbeam_channel::bounded(1);
    let (release_report_tx, release_report_rx) = crossbeam_channel::bounded(1);
    old_rx.set_human_tx_report_hook_for_test(Some(Arc::new(move || {
        report_seen_tx.send(()).expect("human writer report 屏障");
        release_report_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("釋放 human writer report 屏障");
    })));

    let (submit_seen_tx, submit_seen_rx) = crossbeam_channel::bounded(1);
    let (release_submit_tx, release_submit_rx) = crossbeam_channel::bounded(1);
    let tx_start = h.dev.tx_len();
    match outcome {
        I294R18WriterOutcome::Accepted => {
            let once = Arc::new(AtomicBool::new(false));
            let once_hook = Arc::clone(&once);
            h.dev.on_os_submit_after_write(Box::new(move || {
                if once_hook.swap(true, Ordering::AcqRel) {
                    return;
                }
                submit_seen_tx.send(()).expect("Accepted OS write 屏障");
                release_submit_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("釋放 Accepted OS write 屏障");
            }));
        }
        I294R18WriterOutcome::Pending => {
            h.dev.script_write(vec![FakeWriteStep::Unknown {
                confirmed: 0,
                error: PalError::cancelled(),
            }]);
            let once = Arc::new(AtomicBool::new(false));
            let once_hook = Arc::clone(&once);
            h.dev.on_os_submit(Box::new(move || {
                if once_hook.swap(true, Ordering::AcqRel) {
                    return;
                }
                submit_seen_tx.send(()).expect("Pending OS submit 屏障");
                release_submit_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("釋放 Pending OS submit 屏障");
            }));
        }
        I294R18WriterOutcome::WouldBlock => {
            h.dev.script_write(vec![FakeWriteStep::WouldBlockThenPause]);
        }
        I294R18WriterOutcome::NotSubmitted => {
            h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
        }
    }

    let tx = h.tx_handle();
    let permit = i294_r10_human_line_permit(&h, 9_294_181);
    let payload = b"echo R18_HANDOFF\n".to_vec();
    let (reply, report_rx) = crossbeam_channel::bounded(1);
    let job = sw_core::tx_writer::TxJob {
        permit,
        payload: payload.clone(),
        reply,
        aggregate: None,
    };
    let (_, guard) = old_rx
        .submit_human_job_for_test(&tx, job)
        .ok_or_else(|| "真實 human writer 未接受測試 job 入列".to_string())?;

    if matches!(outcome, I294R18WriterOutcome::WouldBlock | I294R18WriterOutcome::NotSubmitted) {
        if !h.dev.wait_paused(Duration::from_secs(5)) {
            return Err(format!("{outcome:?} writer 未到控制屏障"));
        }
    } else if submit_seen_rx.recv_timeout(Duration::from_secs(5)).is_err() {
        return Err(format!("{outcome:?} writer 未到提交屏障"));
    }

    new_rx.activate_epoch_for_test(new_epoch);
    if matches!(outcome, I294R18WriterOutcome::WouldBlock | I294R18WriterOutcome::NotSubmitted) {
        h.fence.with(|state| state.active_epoch = Some(new_epoch));
    }
    let prompt = b"\r\nroot@t:/# ";
    if prompt_before_guard_release {
        new_rx.append(prompt, h.clock.mono_ns(), new_epoch, 1);
    }

    if matches!(outcome, I294R18WriterOutcome::WouldBlock | I294R18WriterOutcome::NotSubmitted) {
        h.dev.release_pause();
    } else {
        release_submit_tx
            .send(())
            .map_err(|_| format!("釋放 {outcome:?} submit 屏障失敗"))?;
    }
    if report_seen_rx.recv_timeout(Duration::from_secs(5)).is_err() {
        return Err(format!("{outcome:?} writer report 未抵達受控屏障"));
    }

    let report_pending = new_rx.human_tx_state().pending_human;
    let expect_pending_at_report = had_pending
        || matches!(outcome, I294R18WriterOutcome::Accepted | I294R18WriterOutcome::Pending);
    if report_pending != expect_pending_at_report {
        return Err(format!(
            "{outcome:?}, prior_pending={had_pending}, prompt_before={prompt_before_guard_release}: report 前 pending={report_pending}, 預期={expect_pending_at_report}"
        ));
    }

    release_report_tx
        .send(())
        .map_err(|_| "釋放 writer report 失敗".to_string())?;
    let report = report_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "真實 human writer report 未交付".to_string())?;
    drop(guard);

    match outcome {
        I294R18WriterOutcome::Accepted => {
            if report.result.outcome != sw_pal::TxOutcome::Completed(payload.len())
                || report.reject.is_some()
            {
                return Err(format!("Accepted writer 回報不符：{report:?}"));
            }
        }
        I294R18WriterOutcome::Pending => {
            if report.result.outcome != (sw_pal::TxOutcome::Unknown { confirmed: 0 })
                || report.reject.is_some()
            {
                return Err(format!("Pending writer 回報不符：{report:?}"));
            }
        }
        I294R18WriterOutcome::NotSubmitted => {
            if report.reject.is_none()
                || !matches!(report.result.outcome, sw_pal::TxOutcome::NotSubmitted)
            {
                return Err(format!("NotSubmitted writer 回報不符：{report:?}"));
            }
        }
        I294R18WriterOutcome::WouldBlock => {
            if report.reject.is_none()
                || !matches!(report.result.outcome, sw_pal::TxOutcome::NotSubmitted)
            {
                return Err(format!("WouldBlock 後的舊 epoch retry 應由 fence 拒絕：{report:?}"));
            }
        }
    }

    if prompt_before_guard_release {
        if new_rx.human_tx_state().pending_human {
            return Err(format!(
                "{outcome:?} prior_pending={had_pending}, prompt_before_guard_release={prompt_before_guard_release}: prompt 在 guard 釋放前到達，結案未收斂"
            ));
        }
    } else if expect_pending_at_report {
        if !new_rx.human_tx_state().pending_human {
            return Err(format!(
                "{outcome:?} prior_pending={had_pending}, prompt_before_guard_release={prompt_before_guard_release}: prompt 尚未到達就提前結案"
            ));
        }
        new_rx.append(prompt, h.clock.mono_ns(), new_epoch, 1);
    }

    if new_rx.human_tx_state().pending_human {
        return Err(format!(
            "{outcome:?} prior_pending={had_pending}, prompt_before_guard_release={prompt_before_guard_release}: 新 epoch prompt 後仍 pending"
        ));
    }
    let expected_tx = match outcome {
        I294R18WriterOutcome::Accepted => payload.as_slice(),
        I294R18WriterOutcome::Pending
        | I294R18WriterOutcome::WouldBlock
        | I294R18WriterOutcome::NotSubmitted => &[],
    };
    if h.dev.tx_since(tx_start) != expected_tx {
        return Err(format!(
            "{outcome:?} prior_pending={had_pending}, prompt_before_guard_release={prompt_before_guard_release}: 發生重送或非預期 TX：{:?}",
            h.dev.tx_since(tx_start)
        ));
    }
    Ok(())
}

#[test]
fn i294_r18_real_human_writer_handoff_result_matrix() {
    let mut failures = Vec::new();
    for outcome in [
        I294R18WriterOutcome::Accepted,
        I294R18WriterOutcome::Pending,
        I294R18WriterOutcome::WouldBlock,
        I294R18WriterOutcome::NotSubmitted,
    ] {
        for had_pending in [false, true] {
            for prompt_before_guard_release in [false, true] {
                if let Err(error) = i294_r18_run_writer_handoff_case(
                    outcome,
                    had_pending,
                    prompt_before_guard_release,
                ) {
                    failures.push(error);
                }
            }
        }
    }
    assert!(failures.is_empty(), "R18 真實 human writer 接管矩陣：\n{}", failures.join("\n"));
}

#[test]
fn i294_r18_real_writer_reconnect_unblocks_consecutive_no_echo_commands() {
    let (manager, factory) = i294_r17_dynamic_manager();
    let sid = manager.mgr.resolve("COM0").expect("COM0 session");
    let (old_rx, _, _, old_epoch) = manager
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("舊 bridge snapshot");
    let old_epoch = old_epoch.expect("舊 bridge active epoch");
    let console = i294_r17_manager_console(&manager, &factory);
    console.push_input(b"echo R18_REAL_HUMAN\n");
    wait_until("真實 human writer TX 已寫入 WAL", || {
        i294_r17_manager_human_tx_payloads(&manager)
            .iter()
            .any(|payload| payload == b"echo R18_REAL_HUMAN\n")
    });
    wait_until("真實 human writer report 收斂且 pending", || {
        old_rx.human_in_flight_for_test() == 0 && old_rx.human_tx_state().pending_human
    });

    let (new_rx, new_device) =
        i294_r17_switch_manager_to_prpl(&manager, "/dev/ttyNEW-R18-REAL-WRITER");
    assert_ne!(old_epoch, new_rx.watermark().0, "正式 reconnect 建立新 RX epoch");
    assert!(
        !new_rx.human_tx_state().pending_human,
        "新 epoch READY prompt 應結清真實 writer 登記的舊 human TX"
    );
    assert_eq!(
        i294_r17_manager_human_tx_payloads(&manager),
        [b"echo R18_REAL_HUMAN\n".to_vec()],
        "接管不重送 human TX"
    );

    let tx_before_commands = i1_r16_manager_tx_payloads(&manager).len();
    for index in 0..3 {
        let command = format!("printf R18_NO_ECHO_{index}");
        let cmd_id = i1_r16_submit_manager_command(
            &manager,
            &command,
            I1R16TimeoutEntry::OperationDeadline,
        );
        i1_r16_wait_for_command_tx(&manager, &command);
        let (checks_before, _) = new_rx.snapshot_wait_progress_for_test();
        i1_r16_push_rx_and_wait(
            &new_rx,
            &new_device,
            format!("R18_NO_ECHO_{index}\r\nroot@prpl:/# ").as_bytes(),
            checks_before,
        );
        wait_until("reconnect 後 no-echo 命令完成", || {
            manager
                .reg
                .get(&cmd_id)
                .and_then(|record| record.get("status").and_then(PyValue::as_str).map(str::to_owned))
                .as_deref()
                == Some("done")
        });
        let record = manager.reg.get(&cmd_id).expect("no-echo command record");
        bc22_assert_cmd_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &[&format!("R18_NO_ECHO_{index}"), "root@prpl:/# "],
            &format!("i294_r18_real_writer_reconnect terminal (#{index})"),
        );
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
        assert_eq!(
            record.get("stdout"),
            Some(&PyValue::from(format!("R18_NO_ECHO_{index}"))),
            "{record:?}"
        );
        assert_eq!(record.get("partial"), Some(&PyValue::Bool(false)), "{record:?}");
    }
    let command_tx = i1_r16_manager_tx_payloads(&manager)
        .into_iter()
        .skip(tx_before_commands)
        .collect::<Vec<_>>();
    assert_eq!(
        command_tx,
        (0..3)
            .map(|index| format!("printf R18_NO_ECHO_{index}\n").into_bytes())
            .collect::<Vec<_>>(),
        "連續 no-echo 命令只送原命令，沒有重送或救援 TX"
    );
}

fn i294_r17_dynamic_manager() -> (ManagerRig, sw_pal::fakes::console::FakeConsoleFactory) {
    let mut loaded = LoadedState::default();
    loaded
        .profile_detected
        .insert(DEVICE_BY_ID.to_string(), "t".to_string());
    let console = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::TcpTelnet);
    let manager = ManagerRig::with_console(
        &manager_yaml(&[]),
        loaded,
        None,
        Arc::new(console.clone()),
    );
    manager.devices(&[DEVICE_BY_ID]);
    manager.mgr.prepare_dynamic_rank(&manager.device_keys());
    let device = manager.device(&manager.real_of(DEVICE_BY_ID));
    i294_r17_install_manager_ready_replies(&device, b"root@t:/# ");
    manager.mgr.update_devices(&manager.snapshot());
    manager.mgr.bootstrap_attach();
    manager.wait_state("COM0", "READY");
    (manager, console)
}

fn i294_r17_switch_manager_to_prpl(
    manager: &ManagerRig,
    new_real: &str,
) -> (Arc<sw_core::uart_bridge::RxShared>, sw_pal::fakes::serial::FakeDevice) {
    manager.mgr.update_devices(&[]);
    manager.wait_state("COM0", "DETACHED");
    let pin = manager.mgr.pin("COM0", "prpl-template").expect("profile pin");
    assert_eq!(pin.get("ok"), Some(&PyValue::Bool(true)), "{pin:?}");
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    manager
        .mgr
        .set_open_bridge_pre_take_hook_for_test(Box::new(move || {
            entered_tx.send(()).expect("profile bridge open 已暫停");
            release_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("釋放 profile bridge open");
        }));
    manager.retarget_by_id_no_wait(DEVICE_BY_ID, new_real);
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("profile bridge open barrier");
    let device = manager.device(new_real);
    device.clear_replies();
    i294_r17_install_manager_ready_replies(&device, b"root@prpl:/# ");
    release_tx.send(()).expect("釋放 profile bridge open");
    let deadline = Instant::now() + Duration::from_secs(5);
    while manager.state_of("COM0").as_deref() != Some("READY") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        manager.state_of("COM0").as_deref(),
        Some("READY"),
        "profile attach 診斷：session={:?}, warnings={:?}, events={:?}, tx={:?}, wal={:?}",
        manager.session("COM0"),
        manager.warnings(),
        manager.events(),
        device.tx_since(0),
        manager.wal_rows(),
    );
    let sid = manager.mgr.resolve("COM0").expect("rematerialized COM0");
    assert!(sid.starts_with("prpl-template:"), "profile 已重新物化：{sid}");
    let (rx, _, _, _) = manager
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("現行 profile RX snapshot");
    (rx, device)
}

fn i294_r17_manager_console(
    manager: &ManagerRig,
    factory: &sw_pal::fakes::console::FakeConsoleFactory,
) -> sw_pal::fakes::console::FakeConsoleRef {
    let console = factory.connect();
    wait_until("TCP human console 已接入", || {
        manager
            .session("COM0")
            .get("console_count")
            .and_then(PyValue::as_i64)
            == Some(1)
    });
    console
}

#[test]
fn i294_r17_profile_switch_new_prompt_settles_old_human() {
    let (manager, factory) = i294_r17_dynamic_manager();
    let sid = manager.mgr.resolve("COM0").expect("舊 profile session");
    let (old_rx, _, _, _) = manager
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("舊 profile RX snapshot");
    let console = i294_r17_manager_console(&manager, &factory);
    let human_tx_count = i294_r17_manager_human_tx_payloads(&manager).len();
    console.push_input(b"echo R17_OLD_PROFILE_HUMAN\n");
    wait_until("舊 profile human TX 記錄", || {
        i294_r17_manager_human_tx_payloads(&manager)
            .iter()
            .any(|payload| payload == b"echo R17_OLD_PROFILE_HUMAN\n")
    });
    wait_until("舊 profile human writer 收斂且 pending", || {
        old_rx.human_in_flight_for_test() == 0 && old_rx.human_tx_state().pending_human
    });

    let (new_rx, _) = i294_r17_switch_manager_to_prpl(&manager, "/dev/ttyNEW-R17-PROFILE-SETTLE");
    assert_ne!(old_rx.watermark().0, new_rx.watermark().0, "profile 重接建立新 RX epoch");
    assert!(
        !new_rx.human_tx_state().pending_human,
        "新 profile 的 READY 結尾 prompt 位於接管邊界之後，應結清舊 human"
    );
    let human_tx = i294_r17_manager_human_tx_payloads(&manager);
    assert_eq!(human_tx.len(), human_tx_count + 1, "profile 接管不重送 human TX");
    assert_eq!(
        human_tx.last(),
        Some(&b"echo R17_OLD_PROFILE_HUMAN\n".to_vec()),
        "profile 接管只保留原始 human TX"
    );
    assert!(
        !i1_r16_manager_tx_payloads(&manager)
            .iter()
            .any(|payload| payload.iter().any(|byte| matches!(*byte, 3 | 4))),
        "profile 接管不得送出救援按鍵"
    );
}

#[test]
fn i294_r17_profile_switch_rejects_old_regex_prompt_for_both_timeouts() {
    for timeout_entry in [
        I1R16TimeoutEntry::Silence,
        I1R16TimeoutEntry::OperationDeadline,
    ] {
        let (manager, factory) = i294_r17_dynamic_manager();
        let (rx, device) = i294_r17_switch_manager_to_prpl(
            &manager,
            &format!("/dev/ttyNEW-R17-PROFILE-OLD-{timeout_entry:?}"),
        );
        let console = i294_r17_manager_console(&manager, &factory);
        let tx_count = i1_r16_manager_tx_payloads(&manager).len();
        console.push_input(b"echo R17_NEW_PROFILE_HUMAN\n");
        i1_r16_wait_for_command_tx(&manager, "echo R17_NEW_PROFILE_HUMAN");
        wait_until("新 profile human pending", || {
            rx.human_in_flight_for_test() == 0 && rx.human_tx_state().pending_human
        });

        let old_prompt = b"\r\nroot@t:/# ";
        let before_old_prompt = rx.total_bytes();
        device.push_rx(old_prompt);
        assert!(rx.wait_for_reader_bytes_for_test(
            before_old_prompt + old_prompt.len() as u64,
            Duration::from_secs(5),
        ));
        assert!(
            rx.human_tx_state().pending_human,
            "舊 regex 命中但不是現行 profile prompt，不得結案"
        );

        let command = "printf R17_OLD_PROMPT";
        let cmd_id = i1_r16_submit_manager_command(&manager, command, timeout_entry);
        i1_r16_wait_for_command_tx(&manager, command);
        let checks_before = rx.snapshot_wait_progress_for_test().0;
        i1_r16_push_rx_and_wait(
            &rx,
            &device,
            b"R17_HUMAN\r\nroot@prpl:/# ",
            checks_before,
        );
        let evaluated = wait_for_snapshot_accepted(&rx, |snapshot| {
            snapshot.text.contains("R17_HUMAN")
                && snapshot.text.ends_with("root@prpl:/# ")
        });
        assert!(evaluated.contains("R17_HUMAN") && evaluated.ends_with("root@prpl:/# "));
        let record = manager.reg.get(&cmd_id).expect("command record");
        assert_eq!(
            record.get("status"),
            Some(&PyValue::from("running")),
            "舊 profile prompt 不得解除 human pending 並讓無 echo 命令提前結束：{record:?}"
        );
        bc22_assert_zero_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            &format!("i294_r17_profile_switch running ({timeout_entry:?})"),
        );
        timeout_entry.advance(&manager);
        let record = i1_r16_finish_if_running(&manager, &rx, &cmd_id, timeout_entry);
        bc22_assert_zero_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            &format!("i294_r17_profile_switch terminal ({timeout_entry:?})"),
        );
        i294_r17_assert_timeout_partial(&record);
        assert_eq!(
            i1_r16_manager_tx_payloads(&manager)
                .into_iter()
                .skip(tx_count)
                .flatten()
                .collect::<Vec<_>>(),
            b"echo R17_NEW_PROFILE_HUMAN\nprintf R17_OLD_PROMPT\n",
            "{timeout_entry:?}: 不增加救援 TX 或重送"
        );
    }
}

fn i294_r17_install_manager_ready_replies(
    device: &sw_pal::fakes::serial::FakeDevice,
    prompt: &[u8],
) {
    let prompt = prompt.to_vec();
    let probe_prompt = prompt.clone();
    device.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(move |line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect::<String>();
            if let Some(marker_nonce) = text
                .split_once("&& printf '\\n__SW_ST_%s_OK__\\n' '")
                .and_then(|(_, rest)| rest.split('\'').next())
            {
                let expected = format!(
                    "( echo __READY__{token} ) && printf '\\n__SW_ST_%s_OK__\\n' '{marker_nonce}'"
                );
                if token.len() == 8 && marker_nonce.len() == 32 && text.contains(&expected) {
                    let mut response = format!("__READY__{token}\r\n__SW_ST_{marker_nonce}_OK__\r\n")
                        .into_bytes();
                    response.extend_from_slice(&prompt);
                    return response;
                }
            }
            let mut response = format!("__READY__{token}\r\n").into_bytes();
            response.extend_from_slice(&prompt);
            response
        }),
    );
    device.on_tx_reply(b"\n", &probe_prompt);
}

#[test]
fn i294_r17_reconnect_waits_for_old_guard_then_unblocks_commands() {
    let manager = ManagerRig::single_target(SHELL_PROFILE).ready();
    let sid = manager.mgr.resolve("COM0").expect("COM0 session");
    let (old_rx, _, _, old_epoch) = manager
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("舊 bridge snapshot");
    old_rx.record_human_tx_for_test(b"echo R17_OLD\n", &*manager.clock);
    let in_flight = old_rx.begin_human_tx_effect();

    let (open_paused_tx, open_paused_rx) = crossbeam_channel::bounded(1);
    let (release_open_tx, release_open_rx) = crossbeam_channel::bounded(1);
    manager
        .mgr
        .set_open_bridge_pre_take_hook_for_test(Box::new(move || {
            open_paused_tx.send(()).expect("新 bridge open 已暫停");
            release_open_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("釋放新 bridge open");
        }));
    manager.retarget_by_id_no_wait(DEVICE_BY_ID, "/dev/ttyNEW-R17");
    open_paused_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("新 bridge 開啟前 barrier");
    let new_device = manager.device("/dev/ttyNEW-R17");
    new_device.clear_replies();
    release_open_tx.send(()).expect("釋放新 bridge open");

    wait_until("R17 新 bridge open", || {
        manager.events().iter().any(|event| event == "open:/dev/ttyNEW-R17")
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let (new_rx, new_epoch) = loop {
        if let Some((rx, _, _, epoch)) = manager.mgr.actor_snapshot_for_test(&sid) {
            if !Arc::ptr_eq(&rx, &old_rx) && epoch != old_epoch {
                break (rx, epoch);
            }
        }
        assert!(Instant::now() < deadline, "新 RX epoch 接管逾時");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_ne!(old_epoch, new_epoch);
    assert!(new_rx.human_tx_state().pending_human, "新 epoch prompt 前仍保留舊 pending");

    i294_r17_install_manager_ready_replies(&new_device, b"root@t:/# ");
    manager.wait_state("COM0", "READY");
    assert!(
        new_rx.human_tx_state().pending_human,
        "舊 human guard 未回報前，新 epoch 的 READY prompt 不得解除 pending"
    );
    drop(in_flight); // 測試此舊 writer job 確認未寫出；之後可安全以新 epoch prompt 收斂。
    wait_until("舊 human guard 收斂後 pending 清除", || {
        !new_rx.human_tx_state().pending_human
    });

    let tx_count = i1_r16_manager_tx_payloads(&manager).len();
    let mut expected_tx = Vec::new();
    for index in 0..3 {
        let command = format!("printf R17_RECONNECTED_{index}");
        let cmd_id = i1_r16_submit_manager_command(
            &manager,
            &command,
            I1R16TimeoutEntry::OperationDeadline,
        );
        i1_r16_wait_for_command_tx(&manager, &command);
        let expected_stdout = format!("R17_RECONNECTED_{index}");
        let matched_stdout = expected_stdout.clone();
        let (matched_rx, resume_tx) = pause_on_snapshot_match(&new_rx, move |snapshot| {
            snapshot.text.contains(&matched_stdout) && snapshot.text.ends_with("root@t:/# ")
        });
        i1_r16_push_rx_reader_and_wait(
            &new_rx,
            &new_device,
            format!("R17_RECONNECTED_{index}\r\nroot@t:/# ").as_bytes(),
        );
        let matched = matched_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("R17 reconnect evaluator 已接受本次輸出與 prompt snapshot");
        assert!(matched.contains(&expected_stdout) && matched.ends_with("root@t:/# "));
        bc22_assert_zero_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            &format!("i294_r17_reconnect pre-commit (#{index})"),
        );
        resume_tx
            .send(())
            .expect("釋放已接受的 R17 reconnect completion snapshot");
        let record = i1_r16_finish_if_running(
            &manager,
            &new_rx,
            &cmd_id,
            I1R16TimeoutEntry::OperationDeadline,
        );
        bc22_assert_cmd_decision_meta_in_rows(
            &manager.wal_rows(),
            &cmd_id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &[&expected_stdout, "root@t:/# "],
            &format!("i294_r17_reconnect terminal (#{index})"),
        );
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
        assert_eq!(
            record.get("stdout"),
            Some(&PyValue::from(format!("R17_RECONNECTED_{index}"))),
            "{record:?}"
        );
        assert_eq!(record.get("partial"), Some(&PyValue::Bool(false)), "{record:?}");
        expected_tx.extend_from_slice(format!("{command}\n").as_bytes());
    }
    assert_eq!(
        i1_r16_manager_tx_payloads(&manager)
            .into_iter()
            .skip(tx_count)
            .flatten()
            .collect::<Vec<_>>(),
        expected_tx,
        "重接同步後連續命令不增加救援或重送 TX"
    );
}

#[derive(Clone, Copy, Debug)]
enum I294R19PendingShape {
    PromptBeforeWriteReturn,
    NonNewlineKey,
    NoEchoHumanCommand,
    TrimmedWindowAtBoundary,
}

fn i294_r19_prime_pending(
    h: &ActorRig,
    console: &sw_pal::fakes::console::FakeConsoleRef,
    shape: I294R19PendingShape,
) -> bool {
    match shape {
        I294R19PendingShape::PromptBeforeWriteReturn => {
            use std::sync::atomic::{AtomicBool, Ordering};

            let rx = Arc::clone(&h.rx);
            let dev = h.dev.clone();
            let first_submit = Arc::new(AtomicBool::new(false));
            let first_submit_hook = Arc::clone(&first_submit);
            let (prompt_tx, prompt_rx) = crossbeam_channel::bounded(1);
            h.dev.on_os_submit(Box::new(move || {
                if first_submit_hook.swap(true, Ordering::AcqRel) {
                    return;
                }
                let prompt = b"root@t:/# ";
                let expected = rx.total_bytes().saturating_add(prompt.len() as u64);
                dev.push_rx(prompt);
                assert!(rx.wait_for_reader_bytes_for_test(expected, Duration::from_secs(5)));
                prompt_tx.send(()).expect("human write 返回前 prompt 已抵達");
            }));
            console.push_input(b"echo R19_PREWRITE\n");
            prompt_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("human writer 的 OS write 返回前收到 prompt");
            wait_tx(h, b"echo R19_PREWRITE\n");
        }
        I294R19PendingShape::NonNewlineKey => {
            console.push_input(b"\x0c");
            wait_tx(h, b"\x0c");
        }
        I294R19PendingShape::NoEchoHumanCommand => {
            h.inject_rx_reader_processed(b"x");
            console.push_input(b"true\n");
            wait_tx(h, b"true\n");
            h.wait_for("human writer report 收斂", |rig| {
                rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
            });
            // 無 echo、無換行：prompt 接在既有行尾，行首仍位於 human 邊界之前。
            h.inject_rx_reader_processed(b"root@t:/# ");
        }
        I294R19PendingShape::TrimmedWindowAtBoundary => {
            h.inject_rx_reader_processed(b"x");
            console.push_input(b"true\n");
            wait_tx(h, b"true\n");
            h.wait_for("human writer report 收斂", |rig| {
                rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
            });

            let boundary = h.rx.human_tx_state().rx_offset;
            const WINDOW_CHARS: usize = 131_072;
            let prompt = b"root@t:/# ";
            let mut redraw = vec![b'\x07'; WINDOW_CHARS - prompt.len()];
            redraw.extend_from_slice(prompt);
            let split = redraw.len() / 2;
            h.inject_rx_reader_processed(&redraw[..split]);
            h.inject_rx_reader_processed(&redraw[split..]);
            let snapshot = h.rx.snapshot_from(0);
            assert_eq!(snapshot.base, boundary, "修剪點應恰等於 human 邊界");
            assert_eq!(snapshot.text.chars().count(), WINDOW_CHARS);
        }
    }
    h.wait_for("human writer report 與 guard 收斂", |rig| {
        rig.rx.human_in_flight_for_test() == 0
    });
    h.rx.human_tx_state().pending_human
}

fn i294_r19_assert_timeout_partial(record: &PyDict) -> bool {
    record.get("status") == Some(&PyValue::from("error"))
        && record.get("error_code") == Some(&PyValue::from("PROMPT_TIMEOUT"))
        && record.get("partial") == Some(&PyValue::Bool(true))
        && record.get("recovery_action") == Some(&PyValue::from("NONE"))
}

fn i294_r19_assert_no_echo_done(record: &PyDict) -> bool {
    record.get("status") == Some(&PyValue::from("done"))
        && record.get("error_code").is_none_or(PyValue::is_null)
        && record.get("partial") == Some(&PyValue::Bool(false))
        && record.get("stdout") == Some(&PyValue::from(""))
}

fn i294_r19_submit_human_writer_job(
    h: &ActorRig,
    op_id: u64,
    payload: &[u8],
) -> (
    crossbeam_channel::Receiver<sw_core::tx_writer::TxReport>,
    sw_core::uart_bridge::HumanInFlightGuard,
) {
    let tx = h.tx_handle();
    let permit = i294_r10_human_line_permit(h, op_id);
    let (reply, report_rx) = crossbeam_channel::bounded(1);
    let job = sw_core::tx_writer::TxJob {
        permit,
        payload: payload.to_vec(),
        reply,
        aggregate: None,
    };
    let (_, guard) = h
        .rx
        .submit_human_job_for_test(&tx, job)
        .expect("human job 已排入真實 TxWriter");
    (report_rx, guard)
}

fn i294_r19_advance_prompt_timeout_if_still_running(
    h: &ActorRig,
    id: &str,
    _timeout_entry: I294R17TimeoutEntry,
) {
    h.wait_for("prompt completion 已通過 stale recheck", |rig| {
        rig.command_get(id).get("status") != Some(&PyValue::from("running"))
    });
}

fn i294_r19_run_three_no_echo_commands(
    h: &ActorRig,
    timeout_entry: I294R17TimeoutEntry,
    label: &str,
) -> Vec<String> {
    let mut mismatches = Vec::new();
    let tx_count = h.wal_tx_payloads().len();
    let first_id = i294_r17_submit_no_echo_actor(h, "true", timeout_entry);
    i294_wait_command_snapshot_accepted(h, &first_id);
    timeout_entry.advance_actor(h);
    let first = h.wait_done(&first_id);
    bc22_assert_zero_decision_meta(h, &first_id, &format!("i294_r19_run_three first ({label}/{timeout_entry:?})"));
    if !i294_r19_assert_timeout_partial(&first) {
        mismatches.push(format!(
            "{label}/{timeout_entry:?}: 第一筆應走 human timeout partial，實際 {first:?}"
        ));
    }

    for index in 1..=2 {
        let command = format!("true # R19_{index}");
        let id = i294_r17_submit_no_echo_actor(h, &command, timeout_entry);
        i294_r17_push_actor_rx_and_wait(h, b"root@t:/# ");
        // 舊程式若仍保留 pending，該 prompt 只會留作 timeout 的 partial 證據。
        i294_r19_advance_prompt_timeout_if_still_running(h, &id, timeout_entry);
        let record = h.wait_done(&id);
        bc22_assert_cmd_decision_meta(
            h,
            &id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &["root@t:/# "],
            &format!("i294_r19_run_three #{index} ({label}/{timeout_entry:?})"),
        );
        if !i294_r19_assert_no_echo_done(&record) {
            mismatches.push(format!(
                "{label}/{timeout_entry:?}: 第 {index} 筆應與基線相同地正常完成，實際 {record:?}"
            ));
        }
    }

    let expected_tx = b"true\ntrue # R19_1\ntrue # R19_2\n";
    let actual_tx = wal_tx_bytes_since(h, tx_count);
    if actual_tx != expected_tx {
        mismatches.push(format!(
            "{label}/{timeout_entry:?}: 必須只有三筆原始 agent TX，實際 {actual_tx:?}"
        ));
    }
    let tx_count_after = h.wal_tx_payloads().len().saturating_sub(tx_count);
    if tx_count_after != 3 {
        mismatches.push(format!(
            "{label}/{timeout_entry:?}: TX 記錄應為 3 筆、不得增加救援或重送，實際 {tx_count_after} 筆"
        ));
    }
    mismatches
}

#[test]
fn i294_r19_trimmed_window_head_never_counts_as_a_real_line_start() {
    const WINDOW_CHARS: usize = 131_072;
    let mut failures = Vec::new();

    for (case, pre_boundary, trim_kind) in [
        ("less", 65_536usize, 0usize),
        ("equal", 1usize, 1usize),
        ("greater", 1usize, 2usize),
    ] {
        let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
        let console = h.attach_pty_console(&format!("i294-r19-trim-{case}"));
        if case == "less" {
            h.inject_rx_reader_processed(b"\r\n");
            h.inject_rx_reader_processed(&vec![b'\x07'; pre_boundary]);
        } else {
            // 視窗原先有一個尚未換行的 x；boundary 前一行首不在 human TX 之後。
            h.inject_rx_reader_processed(b"x");
        }
        console.push_input(b"true\n");
        wait_tx(&h, b"true\n");
        h.wait_for("human writer report 收斂", |rig| {
            rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
        });
        let boundary = h.rx.human_tx_state().rx_offset;
        let target_trim = match trim_kind {
            0 => 1usize,
            1 => boundary as usize,
            _ => boundary as usize + 1,
        };
        let post_len = WINDOW_CHARS + target_trim - boundary as usize;
        let prompt = b"root@t:/# ";
        let mut post_boundary = vec![b'\x07'; post_len.saturating_sub(prompt.len())];
        post_boundary.extend_from_slice(prompt);
        let split = post_boundary.len() / 2;
        h.inject_rx_reader_processed(&post_boundary[..split]);
        h.inject_rx_reader_processed(&post_boundary[split..]);

        let snapshot = h.rx.snapshot_from(0);
        let expected_trim = target_trim as u64;
        if snapshot.base != expected_trim {
            failures.push(format!(
                "{case}: 修剪點預期 {expected_trim}，實際 {}（boundary={boundary}）",
                snapshot.base
            ));
        }
        if !h.rx.human_tx_state().pending_human {
            failures.push(format!(
                "{case}: trimmed={} 與 boundary={} 時不得把已修剪的視窗開頭當作真實行首",
                snapshot.base, boundary
            ));
        }
    }

    assert!(failures.is_empty(), "R19-01 修剪行首反例：\n{}", failures.join("\n"));
}

#[test]
fn i294_r19_stale_pending_timeout_consumes_after_one_partial() {
    let mut mismatches = Vec::new();
    for shape in [
        I294R19PendingShape::PromptBeforeWriteReturn,
        I294R19PendingShape::NonNewlineKey,
        I294R19PendingShape::NoEchoHumanCommand,
        I294R19PendingShape::TrimmedWindowAtBoundary,
    ] {
        for timeout_entry in [
            I294R17TimeoutEntry::Silence,
            I294R17TimeoutEntry::OperationDeadline,
        ] {
            let label = format!("{shape:?}");
            let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
            h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
            let console = h.attach_pty_console(&format!("i294-r19-{label}-{timeout_entry:?}"));
            let pending_before = i294_r19_prime_pending(&h, &console, shape);
            if !pending_before {
                mismatches.push(format!("{label}/{timeout_entry:?}: 準備後 pending 已被錯誤結案"));
            }
            mismatches.extend(i294_r19_run_three_no_echo_commands(&h, timeout_entry, &label));
        }
    }
    assert!(
        mismatches.is_empty(),
        "R19-02 有界收斂（四種來源、兩個 timeout 入口）：\n{}",
        mismatches.join("\n")
    );
}

#[test]
fn i294_r19_pending_timeout_keeps_new_human_submit_until_next_timeout() {
    let mut failures = Vec::new();
    for timeout_entry in [
        I294R17TimeoutEntry::Silence,
        I294R17TimeoutEntry::OperationDeadline,
    ] {
        let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
        h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
        let console = h.attach_pty_console(&format!("i294-r19-new-submit-{timeout_entry:?}"));
        console.push_input(b"\x0c");
        wait_tx(&h, b"\x0c");
        h.wait_for("初始 human guard 收斂", |rig| {
            rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
        });
        let tx_count = h.wal_tx_payloads().len();

        let first_id = i294_r17_submit_no_echo_actor(&h, "true", timeout_entry);
        let start_count = h.rx.human_submit_start_count_for_test();
        let (human_report_rx, human_guard) =
            i294_r19_submit_human_writer_job(&h, 9_294_190, b"echo R19_NEW_HUMAN\n");
        human_report_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("第一筆命令期間 human writer 完成");
        drop(human_guard);
        h.wait_for("新 human submit 完成", |rig| {
            rig.rx.human_in_flight_for_test() == 0
                && rig.rx.human_submit_start_count_for_test() > start_count
        });
        i294_wait_command_snapshot_accepted(&h, &first_id);
        timeout_entry.advance_actor(&h);
        let first = h.wait_done(&first_id);
        bc22_assert_zero_decision_meta(&h, &first_id, &format!("i294_r19_new_submit first ({timeout_entry:?})"));
        if !i294_r19_assert_timeout_partial(&first) || !h.rx.human_tx_state().pending_human {
            failures.push(format!(
                "{timeout_entry:?}: 第一筆 timeout 前的新 human submit 必須保留 pending，record={first:?}"
            ));
        }

        let second_id = i294_r17_submit_no_echo_actor(&h, "true # R19_SECOND", timeout_entry);
        i294_wait_command_snapshot_accepted(&h, &second_id);
        timeout_entry.advance_actor(&h);
        let second = h.wait_done(&second_id);
        bc22_assert_zero_decision_meta(&h, &second_id, &format!("i294_r19_new_submit second ({timeout_entry:?})"));
        if !i294_r19_assert_timeout_partial(&second) || h.rx.human_tx_state().pending_human {
            failures.push(format!(
                "{timeout_entry:?}: 第二筆仍走 human partial，並在無新 human 動作後 timeout 消耗 pending，record={second:?}"
            ));
        }
        let third_id = i294_r17_submit_no_echo_actor(&h, "true # R19_THIRD", timeout_entry);
        i294_r17_push_actor_rx_and_wait(&h, b"root@t:/# ");
        h.wait_for("第三筆 prompt 完成線性化", |rig| {
            rig.command_get(&third_id).get("status") != Some(&PyValue::from("running"))
        });
        let third = h.wait_done(&third_id);
        bc22_assert_cmd_decision_meta(
            &h,
            &third_id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &["root@t:/# "],
            &format!("i294_r19_new_submit third ({timeout_entry:?})"),
        );
        if !i294_r19_assert_no_echo_done(&third) {
            failures.push(format!("{timeout_entry:?}: 第三筆應正常完成，record={third:?}"));
        }
        let expected_tx = b"true\necho R19_NEW_HUMAN\ntrue # R19_SECOND\ntrue # R19_THIRD\n";
        let actual_tx = wal_tx_bytes_since(&h, tx_count);
        if actual_tx != expected_tx {
            failures.push(format!("{timeout_entry:?}: 有額外救援／重送 TX：{actual_tx:?}"));
        }
    }
    assert!(failures.is_empty(), "R19-02 新 human submit 反向情境：\n{}", failures.join("\n"));
}

#[test]
fn i294_r19_pending_timeout_keeps_inflight_human_writer() {
    let mut failures = Vec::new();
    for timeout_entry in [
        I294R17TimeoutEntry::Silence,
        I294R17TimeoutEntry::OperationDeadline,
    ] {
        let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
        h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
        let console = h.attach_pty_console(&format!("i294-r19-inflight-{timeout_entry:?}"));
        console.push_input(b"\x0c");
        wait_tx(&h, b"\x0c");
        h.wait_for("初始 human guard 收斂", |rig| {
            rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
        });
        let tx_count = h.wal_tx_payloads().len();
        let first_id = i294_r17_submit_no_echo_actor(&h, "true", timeout_entry);

        let starts_before = h.rx.human_submit_start_count_for_test();
        let tx = h.tx_handle();
        let permit = i294_r10_human_line_permit(&h, 9_294_191);
        let (capacity_wait_tx, capacity_wait_rx) = crossbeam_channel::bounded(1);
        tx.set_capacity_wait_hook_for_test(Some(Arc::new(move || {
            let _ = capacity_wait_tx.send(());
        })));
        h.dev.script_write(vec![FakeWriteStep::BlockForever]);
        let blocker = i294_r15_enqueue_writer_job(&h, 9_294_500, b"BLOCK");
        h.dev.wait_blocked();
        let _release_on_drop = I294R15ReleaseWriterOnDrop(h.dev.clone());
        i294_r15_fill_writer_queue(&h, 9_294_600);
        let submit_rx = Arc::clone(&h.rx);
        let (submitted_tx, submitted_rx) = crossbeam_channel::bounded(1);
        let human_submit = std::thread::spawn(move || {
            let (reply, report_rx) = crossbeam_channel::bounded(1);
            let job = sw_core::tx_writer::TxJob {
                permit,
                payload: b"echo R19_BLOCKED\n".to_vec(),
                reply,
                aggregate: None,
            };
            let (_, guard) = submit_rx
                .submit_human_job_for_test(&tx, job)
                .expect("human job writer queue 恢復後入列");
            let _ = submitted_tx.send((report_rx, guard));
        });
        capacity_wait_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("human writer 在 queue barrier 等待容量");
        assert_eq!(h.rx.human_in_flight_for_test(), 1, "writer barrier 期間 guard 仍在途");
        assert_eq!(
            h.rx.human_submit_start_count_for_test(),
            starts_before,
            "尚未入 writer queue 時沒有新 submit 起點"
        );

        i294_wait_command_snapshot_accepted(&h, &first_id);
        timeout_entry.advance_actor(&h);
        let first = h.wait_done(&first_id);
        bc22_assert_zero_decision_meta(&h, &first_id, &format!("i294_r19_inflight first ({timeout_entry:?})"));
        if !i294_r19_assert_timeout_partial(&first) || !h.rx.human_tx_state().pending_human {
            failures.push(format!(
                "{timeout_entry:?}: 在途 human writer 期間不得 timeout 消耗 pending，record={first:?}"
            ));
        }
        h.dev.release_block();
        blocker
            .recv_timeout(Duration::from_secs(5))
            .expect("writer blocker 已收斂");
        let (human_report_rx, human_guard) = submitted_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("human writer queue 已恢復並入列");
        human_report_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("human writer barrier 後完成");
        human_submit.join().expect("human submit worker 正常結束");
        drop(human_guard);
        wait_tx(&h, b"echo R19_BLOCKED\n");
        h.wait_for("human writer report 收斂", |rig| {
            rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
        });

        let second_id = i294_r17_submit_no_echo_actor(&h, "true # R19_SECOND", timeout_entry);
        i294_wait_command_snapshot_accepted(&h, &second_id);
        timeout_entry.advance_actor(&h);
        let second = h.wait_done(&second_id);
        bc22_assert_zero_decision_meta(&h, &second_id, &format!("i294_r19_inflight second ({timeout_entry:?})"));
        if !i294_r19_assert_timeout_partial(&second) || h.rx.human_tx_state().pending_human {
            failures.push(format!("{timeout_entry:?}: writer 收斂後下一個 timeout 應消耗 pending，record={second:?}"));
        }
        let third_id = i294_r17_submit_no_echo_actor(&h, "true # R19_THIRD", timeout_entry);
        i294_r17_push_actor_rx_and_wait(&h, b"root@t:/# ");
        i294_r19_advance_prompt_timeout_if_still_running(&h, &third_id, timeout_entry);
        let third = h.wait_done(&third_id);
        bc22_assert_cmd_decision_meta(
            &h,
            &third_id,
            Some(Bc22ExpectedMeta::exact_literal_proven()),
            &["root@t:/# "],
            &format!("i294_r19_inflight third ({timeout_entry:?})"),
        );
        if !i294_r19_assert_no_echo_done(&third) {
            failures.push(format!("{timeout_entry:?}: 第三筆應正常完成，record={third:?}"));
        }
        let expected_tx = b"true\necho R19_BLOCKED\ntrue # R19_SECOND\ntrue # R19_THIRD\n";
        let actual_tx = wal_tx_bytes_since(&h, tx_count);
        if actual_tx != expected_tx {
            failures.push(format!("{timeout_entry:?}: 有額外救援／重送 TX：{actual_tx:?}"));
        }
    }
    assert!(failures.is_empty(), "R19-02 在途 writer 反向情境：\n{}", failures.join("\n"));
}

#[test]
fn i294_r19_timeout_submit_interleavings_preserve_pending() {
    let mut failures = Vec::new();
    for timeout_entry in [
        I294R17TimeoutEntry::Silence,
        I294R17TimeoutEntry::OperationDeadline,
    ] {
        for submit_before_decision in [true, false] {
            let h = ActorRig::new_with_hub(SHELL_PROFILE).ready();
            h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
            let label = if submit_before_decision { "before" } else { "after" };
            let console = h.attach_pty_console(&format!("i294-r19-interleave-{label}-{timeout_entry:?}"));
            console.push_input(b"\x0c");
            wait_tx(&h, b"\x0c");
            h.wait_for("初始 human guard 收斂", |rig| {
                rig.rx.human_in_flight_for_test() == 0 && rig.rx.human_tx_state().pending_human
            });
            let tx_count = h.wal_tx_payloads().len();
            let first_id = i294_r17_submit_no_echo_actor(&h, "true", timeout_entry);
            let (decision_seen_tx, decision_seen_rx) = crossbeam_channel::bounded(1);
            let (release_decision_tx, release_decision_rx) = crossbeam_channel::bounded(1);
            let hook = Arc::new(move || {
                let _ = decision_seen_tx.send(());
                let _ = release_decision_rx.recv_timeout(Duration::from_secs(30));
            });
            if submit_before_decision {
                h.rx.set_timeout_rescue_attempt_hook_for_test(Some(hook));
            } else {
                h.rx.set_human_timeout_decision_hook_for_test(Some(hook));
            }
            i294_wait_command_snapshot_accepted(&h, &first_id);
            timeout_entry.advance_actor(&h);
            decision_seen_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("timeout 決定抵達受控線性化交錯點");

            if !submit_before_decision && h.rx.human_tx_state().pending_human {
                failures.push(format!(
                    "{timeout_entry:?}/{label}: timeout 決定臨界區應先消耗穩定的舊 pending"
                ));
            }
            if !submit_before_decision
                && h.rx.last_human_state_event_kind_for_test()
                    != Some(sw_core::uart_bridge::HumanStateEventKind::TimeoutConsumed)
            {
                failures.push(format!(
                    "{timeout_entry:?}/{label}: timeout 消耗必須記為獨立 human state event"
                ));
            }
            let starts_before = h.rx.human_submit_start_count_for_test();
            let rx = Arc::clone(&h.rx);
            let tx = h.tx_handle();
            let permit = i294_r10_human_line_permit(&h, 9_294_192);
            let (submitted_tx, submitted_rx) = crossbeam_channel::bounded(1);
            let human_submit = std::thread::spawn(move || {
                let (reply, report_rx) = crossbeam_channel::bounded(1);
                let job = sw_core::tx_writer::TxJob {
                    permit,
                    payload: b"echo R19_RACE\n".to_vec(),
                    reply,
                    aggregate: None,
                };
                let result = rx
                    .submit_human_job_for_test(&tx, job)
                    .expect("timeout 交錯 human job 入列");
                let _ = submitted_tx.send((report_rx, result.1));
            });
            let mut queued_before_release = if submit_before_decision {
                None
            } else {
                match submitted_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(submitted) => Some(submitted),
                    Err(_) => {
                        failures.push(format!(
                            "{timeout_entry:?}/{label}: 決策後的新 human submit 應可在 timeout hook 釋放前入列"
                        ));
                        None
                    }
                }
            };
            if submit_before_decision {
                let (human_report_rx, human_guard) = submitted_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("決策前交錯 human writer 入列");
                human_report_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("決策前交錯 human writer 完成");
                drop(human_guard);
            }
            release_decision_tx.send(()).expect("釋放 timeout 決定");
            if !submit_before_decision {
                let (human_report_rx, human_guard) = match queued_before_release.take() {
                    Some(submitted) => submitted,
                    None => submitted_rx
                        .recv_timeout(Duration::from_secs(5))
                        .expect("決策後 timeout hook 釋放後 human writer 入列"),
                };
                human_report_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("timeout 交錯 human writer 完成");
                drop(human_guard);
            }
            human_submit.join().expect("timeout 交錯 human submit worker 正常結束");
            h.wait_for("交錯 human writer report 收斂", |rig| {
                rig.rx.human_in_flight_for_test() == 0
                    && rig.rx.human_submit_start_count_for_test() > starts_before
                    && rig.rx.human_tx_state().pending_human
            });
            let first = h.wait_done(&first_id);
            bc22_assert_zero_decision_meta(&h, &first_id, &format!("i294_r19_interleave first ({timeout_entry:?}/{label})"));
            if !i294_r19_assert_timeout_partial(&first) || !h.rx.human_tx_state().pending_human {
                failures.push(format!(
                    "{timeout_entry:?}/{label}: 交錯 submit 不得遺失，第一筆= {first:?}"
                ));
            }

            let second_id = i294_r17_submit_no_echo_actor(&h, "true # R19_SECOND", timeout_entry);
            i294_wait_command_snapshot_accepted(&h, &second_id);
            timeout_entry.advance_actor(&h);
            let second = h.wait_done(&second_id);
            bc22_assert_zero_decision_meta(&h, &second_id, &format!("i294_r19_interleave second ({timeout_entry:?}/{label})"));
            if !i294_r19_assert_timeout_partial(&second) || h.rx.human_tx_state().pending_human {
                failures.push(format!("{timeout_entry:?}/{label}: 第二筆應消耗穩定 pending，record={second:?}"));
            }
            let third_id = i294_r17_submit_no_echo_actor(&h, "true # R19_THIRD", timeout_entry);
            i294_r17_push_actor_rx_and_wait(&h, b"root@t:/# ");
            i294_r19_advance_prompt_timeout_if_still_running(&h, &third_id, timeout_entry);
            let third = h.wait_done(&third_id);
            bc22_assert_cmd_decision_meta(
                &h,
                &third_id,
                Some(Bc22ExpectedMeta::exact_literal_proven()),
                &["root@t:/# "],
                &format!("i294_r19_interleave third ({timeout_entry:?}/{label})"),
            );
            if !i294_r19_assert_no_echo_done(&third) {
                failures.push(format!("{timeout_entry:?}/{label}: 第三筆應正常完成，record={third:?}"));
            }
            let expected_tx = b"true\necho R19_RACE\ntrue # R19_SECOND\ntrue # R19_THIRD\n";
            let actual_tx = wal_tx_bytes_since(&h, tx_count);
            if actual_tx != expected_tx {
                failures.push(format!("{timeout_entry:?}/{label}: 有額外救援／重送 TX：{actual_tx:?}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "R19-02 submit／timeout 決定交錯：\n{}",
        failures.join("\n")
    );
}

#[test]
fn i309_prompt_timeout_keeps_first_terminal_receive_snapshot() {
    let profile = SHELL_PROFILE.replace(
        "    timeout_s: 2.0\n",
        "    timeout_s: 2.0\n    quiet_window_s: 0.0\n",
    );
    let h = ActorRig::new(&profile).ready();
    let command = "i309-terminal-snapshot-is-immutable";
    let finished_pause = h.pause_before_event("OpFinished");
    let id = h.submit_with(command, |req| {
        req.mode = "background".to_string();
        req.timeout_s = 0.0;
    });
    h.wait_running(&id);
    wait_tx(&h, format!("{command}\n").as_bytes());
    finished_pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已停在 OpFinished 分派前");

    let rx = h.rx.clone();
    let (second_snapshot_tx, second_snapshot_rx) = bounded(1);
    let (resume_snapshot_tx, resume_snapshot_rx) = bounded(1);
    let rx_for_second_snapshot = rx.clone();
    rx.set_before_terminal_snapshot_hook_for_test(Some(Arc::new(move || {
        let (entered_tx, entered_rx) = (second_snapshot_tx.clone(), resume_snapshot_rx.clone());
        rx_for_second_snapshot.set_before_terminal_snapshot_hook_for_test(Some(Arc::new(
            move || {
                let _ = entered_tx.send(());
                let _ = entered_rx.recv_timeout(Duration::from_secs(5));
            },
        )));
    })));
    finished_pause
        .resume
        .send(())
        .expect("解除 actor 的 OpFinished 屏障");
    second_snapshot_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第一次終態快照已標記，actor 停在第二次快照前");

    // 第一次終態 snapshot 前沒有 capture RX；第二次 snapshot 不得改寫 last_seq。
    let terminal_last_seq = 0_i64;
    let terminal_receive_seq = h.rx.received_sequence_for_test();
    let terminal_at = h.clock.mono_ns();
    h.clock.advance(Duration::from_millis(1));

    let rx_bytes = b"RX-AFTER-FIRST-TERMINAL-SNAPSHOT\r\n";
    let data_before = h.actor_probe().data_items();
    let (reader_entered_tx, reader_entered_rx) = bounded(1);
    let (resume_reader_tx, resume_reader_rx) = bounded(1);
    h.rx
        .set_before_wal_hook_for_test(Some(Arc::new(move |data| {
            if data == rx_bytes {
                let _ = reader_entered_tx.send(());
                let _ = resume_reader_rx.recv_timeout(Duration::from_secs(5));
            }
        })));
    h.dev.push_rx(rx_bytes);
    reader_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已在接收後、WAL append 前暫停");
    assert_eq!(
        h.rx.received_sequence_for_test(),
        terminal_receive_seq + 1,
        "受控 RX 在第一次終態快照後取得接收序號"
    );
    assert!(h.clock.mono_ns() > terminal_at, "受控 RX 晚於第一次終態時間");

    resume_snapshot_tx
        .send(())
        .expect("解除 actor 的第二次終態快照屏障");
    let command_result = h.wait_done(&id);
    assert_ne!(command_result["done_at"], PyValue::Null, "逾時命令已進入終態");
    resume_reader_tx
        .send(())
        .expect("解除 reader 的 WAL 屏障");

    let tail = i309_tail_after_reader_dispatch(&h, &id, data_before);
    let text = i309_tail_text(&tail);
    assert!(
        !text.contains("RX-AFTER-FIRST-TERMINAL-SNAPSHOT"),
        "第一次終態快照後、截止時間後收到的 RX 不得收入 capture：{tail:?}"
    );
    assert_eq!(tail["last_seq"], PyValue::from(terminal_last_seq));
    assert_eq!(tail["status"], PyValue::from("error"));
}

