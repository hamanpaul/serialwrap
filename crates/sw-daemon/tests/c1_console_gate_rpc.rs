//! 計畫 C1（Q7、Q2）：console 持有者掃描經事件開關後，反應時間不得晚於 0.5.2。
//!
//! 同一個情境各跑兩次：`with_console_backend("pty")`（每次都掃，即 0.5.2 行為）與 `with_gated_pty_console_backend()`
//! （經事件開關；`set_held` 對被監看的 vtty 送開關事件，等同 minicom 開啟／關閉）。每一步記下可觀察狀態（lease 授予與
//! 釋放、human 優先、`console_count`、console 清單），兩邊的軌跡須逐步相同；以相同的假時刻推進，所以「狀態在第幾步
//! 改變」相同即代表反應時間沒有變差。
#![cfg(feature = "test-fakes")]
mod support;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use support::*;
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

fn j(d: &PyDict) -> String {
    dumps(&PyValue::Dict(d.clone()), &RPC_WIRE)
}

fn s(d: &PyDict, k: &str) -> String {
    d.get(k).and_then(PyValue::as_str).unwrap_or_default().to_string()
}

fn fake(r: &ServiceRig) -> &sw_pal::fakes::console::FakeConsoleFactory {
    &r.console.as_ref().expect("PTY console 替身").fake
}

fn held(paths: &[&str]) -> Option<HashSet<String>> {
    Some(paths.iter().map(|p| p.to_string()).collect())
}

fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(Instant::now() < deadline, "等待逾時：{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// session 摘要與 console 清單中與 console／lease 相關、跨次執行可比較的欄位（client_id 等隨機值不列入）。
fn observe(r: &ServiceRig) -> String {
    let st = r.session("COM0").expect("session");
    let l = r.call("session.console_list", r#"{"selector":"COM0"}"#);
    let consoles = match l.get("consoles") {
        Some(PyValue::List(rows)) => rows
            .iter()
            .map(|row| match row {
                PyValue::Dict(d) => {
                    // 未給 label 的 console 以隨機 client_id 為 label，跨次執行不可比，改記為 <cid>。
                    let label = if s(d, "label") == s(d, "client_id") { "<cid>".to_string() } else { s(d, "label") };
                    format!("{label}:{}", d.get("interactive_owner") == Some(&PyValue::Bool(true)))
                }
                other => panic!("console 列：{other:?}"),
            })
            .collect::<Vec<_>>()
            .join(","),
        other => panic!("consoles：{other:?}"),
    };
    format!(
        "state={} console_count={:?} interactive={} fg_busy={:?} consoles=[{consoles}]",
        s(&st, "state"),
        st.get("console_count"),
        !matches!(st.get("interactive_session_id"), None | Some(PyValue::Null)),
        st.get("foreground_busy"),
    )
}

type Scenario = fn(&ServiceRig) -> Vec<String>;

/// 以兩種 rig 各跑一次並逐步比對；回傳（經開關的軌跡, 0.5.2 掃描次數, 經開關的掃描次數）。
fn both(name: &str, scenario: Scenario) -> (Vec<String>, u64, u64) {
    let plain = ServiceRig::with_console_backend("pty");
    let base = fake(&plain).held_calls();
    let expected = scenario(&plain);
    let plain_scans = fake(&plain).held_calls() - base;
    drop(plain);
    let gated = ServiceRig::with_gated_pty_console_backend();
    let base = fake(&gated).held_calls();
    let got = scenario(&gated);
    let gated_scans = fake(&gated).held_calls() - base;
    for (step, (want, have)) in expected.iter().zip(got.iter()).enumerate() {
        assert_eq!(have, want, "{name} 第 {step} 步與 0.5.2（每次都掃）不同");
    }
    assert_eq!(got.len(), expected.len(), "{name} 步數不同：{got:?} vs {expected:?}");
    let stats = fake(&gated).scan_gate_stats().expect("已啟用開關");
    assert_eq!(stats.fallbacks, 0, "{name}：{stats:?} {:?}", fake(&gated).scan_gate_warnings());
    (got, plain_scans, gated_scans)
}

/// minicom 關閉 → human lease 的 peer 消失 → 逾 grace 後 agent 的 interactive_open 才能拆掉 human lease。
/// 以 500 ms 一步推進，記下每一步 interactive_open 的結果（lease 釋放的時間點）。
fn lease_release_after_minicom_closes(r: &ServiceRig) -> Vec<String> {
    let mut trace = Vec::new();
    let a = r.call("session.console_attach", r#"{"selector":"COM0"}"#);
    let vtty = s(&a, "vtty");
    fake(r).set_held(held(&[&vtty])); // minicom 開啟
    let (_, io) = r.console.as_ref().unwrap().created()[1].clone();
    let dev = r.device(REAL_A);
    let _ = dev.take_tx();
    io.push_input(b"a\x15");
    let mut seen = Vec::new();
    wait_for("按鍵到 UART", || {
        seen.extend(dev.take_tx());
        seen.contains(&b'a')
    });
    let open = || r.call("session.interactive_open", r#"{"selector":"COM0","owner":"agent"}"#);
    trace.push(format!("minicom 開著：{}", s(&open(), "error_code")));
    trace.push(observe(r));
    fake(r).set_held(held(&[])); // minicom 關閉
    for step in 0..10 {
        let o = open();
        let ok = o.get("ok") == Some(&PyValue::Bool(true));
        trace.push(format!(
            "關閉後第 {step} 步：ok={ok} error={} soft_preempted={:?}",
            s(&o, "error_code"),
            o.get("soft_preempted")
        ));
        if ok {
            let iid = s(&o, "interactive_id");
            r.call("session.interactive_close", &format!(r#"{{"interactive_id":"{iid}"}}"#));
            break;
        }
        r.clock.advance(Duration::from_millis(500));
    }
    trace.push(observe(r));
    trace
}

/// human 優先：agent 開 lease 時 human console 尚無 peer（soft preempt），minicom 稍後才開；close 後 human 按鍵回放。
fn human_priority_when_minicom_opens_later(r: &ServiceRig) -> Vec<String> {
    let mut trace = Vec::new();
    fake(r).set_held(held(&[]));
    let a = r.call("session.console_attach", r#"{"selector":"COM0"}"#);
    let _ = r.call("session.get_state", r#"{"selector":"COM0"}"#);
    let o = r.call("session.interactive_open", r#"{"selector":"COM0","owner":"agent"}"#);
    trace.push(format!("open：ok={:?} soft_preempted={:?}", o.get("ok"), o.get("soft_preempted")));
    fake(r).set_held(held(&[&s(&a, "vtty")])); // minicom 開啟
    let (_, io) = r.console.as_ref().unwrap().created()[1].clone();
    let dev = r.device(REAL_A);
    let _ = dev.take_tx();
    io.push_input(b"Q");
    r.settle();
    let iid = s(&o, "interactive_id");
    let c = r.call("session.interactive_close", &format!(r#"{{"interactive_id":"{iid}"}}"#));
    trace.push(format!("close：ok={:?}", c.get("ok")));
    let mut seen = Vec::new();
    wait_for("close 後回放 Q", || {
        seen.extend(dev.take_tx());
        seen.contains(&b'Q')
    });
    trace.push("回放 Q".to_string());
    // device 收到 Q 之後，writer 的完成回報才讓 actor 結算 replay hold（D-22(3)），之前 `foreground_busy` 仍為 true；
    // 這段窗口與 console 掃描無關，兩種 rig 都會遇到。等 hold 結算再觀察，結算不了（真回歸）會在這裡逾時。
    wait_for("回放 hold 結算", || {
        r.session("COM0").and_then(|st| st.get("foreground_busy").cloned()) == Some(PyValue::Bool(false))
    });
    trace.push(observe(r));
    trace
}

/// `console_count`：兩個 human console，只有 a 有 minicom；以 300 ms 一步推進，記下 b 在第幾步被回收。
fn console_count_prunes_console_without_minicom(r: &ServiceRig) -> Vec<String> {
    let mut trace = Vec::new();
    let a = r.call("session.console_attach", r#"{"selector":"COM0","label":"a"}"#);
    r.call("session.console_attach", r#"{"selector":"COM0","label":"b"}"#);
    fake(r).set_held(held(&[&s(&a, "vtty")]));
    for _ in 0..12 {
        trace.push(observe(r));
        r.clock.advance(Duration::from_millis(300));
    }
    trace
}

/// hub 的 3 s 掃描：minicom 在 human console 上開啟後又關閉，只推進時鐘（每步 1 s）、在每步觀察狀態。
fn hub_scan_follows_minicom_open_close(r: &ServiceRig) -> Vec<String> {
    let mut trace = Vec::new();
    let a = r.call("session.console_attach", r#"{"selector":"COM0","label":"a"}"#);
    let b = r.call("session.console_attach", r#"{"selector":"COM0","label":"b"}"#);
    fake(r).set_held(held(&[&s(&a, "vtty"), &s(&b, "vtty")]));
    for step in 0..16 {
        if step == 4 {
            fake(r).set_held(held(&[&s(&a, "vtty")])); // b 的 minicom 關閉
        }
        if step == 10 {
            fake(r).set_held(held(&[])); // a 的 minicom 也關閉
        }
        r.clock.advance(Duration::from_secs(1));
        r.settle();
        trace.push(format!("t+{}s {}", step + 1, observe(r)));
    }
    trace
}

#[test]
fn q7_lease_release_after_minicom_closes_not_later_than_scan_every_time() {
    let (trace, plain, gated) = both("lease 釋放", lease_release_after_minicom_closes);
    assert!(trace.iter().any(|t| t.contains("ok=true")), "{trace:?}");
    eprintln!("lease 釋放：掃描次數 0.5.2={plain} 開關={gated}；{trace:?}");
}

#[test]
fn q7_human_priority_when_minicom_opens_later_not_later_than_scan_every_time() {
    let (trace, plain, gated) = both("human 優先", human_priority_when_minicom_opens_later);
    assert!(trace[0].contains("soft_preempted=Some(Bool(true))"), "{trace:?}");
    eprintln!("human 優先：掃描次數 0.5.2={plain} 開關={gated}；{trace:?}");
}

#[test]
fn q7_console_count_update_not_later_than_scan_every_time() {
    let (trace, plain, gated) = both("console_count", console_count_prunes_console_without_minicom);
    assert_ne!(trace.first(), trace.last(), "情境內要發生回收：{trace:?}");
    eprintln!("console_count：掃描次數 0.5.2={plain} 開關={gated}；{trace:?}");
}

#[test]
fn q7_hub_scan_follows_minicom_open_close_not_later_than_scan_every_time() {
    let (trace, plain, gated) = both("hub 掃描", hub_scan_follows_minicom_open_close);
    assert!(gated < plain, "經開關的掃描次數應少於每次都掃：開關={gated} 0.5.2={plain}");
    eprintln!("hub 掃描：掃描次數 0.5.2={plain} 開關={gated}；{trace:?}");
}

/// Q2（rig 層）：閒置 10 分鐘（假時鐘，hub 每 3 s 一次）；計數以替身取得。被監看的 vtty 沒有持有者時掃描 0 次。
/// 有持有者（minicom 開著）時依編排者 12-26 裁決（BC-48）只有 60 s 保底：每次相隔超過 60 s、不超過 60 s 加一個
/// hub tick（3 s），每個 tick 最多掃一次，不記 WARNING（60 s 前後的邊界見 sw-pal `console_scan_gate` 的 Q5 案例）。
#[test]
fn q2_idle_ten_minutes_no_scan_through_hub_and_rpc_free_idle() {
    for minicom_open in [false, true] {
        let r = ServiceRig::with_gated_pty_console_backend();
        let vtty = if minicom_open {
            let a = r.call("session.console_attach", r#"{"selector":"COM0"}"#);
            let vtty = s(&a, "vtty");
            fake(&r).set_held(held(&[&vtty]));
            vtty
        } else {
            // 沒有 minicom 的 human console 會在 peer grace 後被 hub 回收（0.5.2 行為，回收時的 unwatch 本身會觸發
            // 一次掃描），閒置的穩態是只剩 session 自己的 primary vtty 被監看、沒有人持有。
            fake(&r).set_held(held(&[]));
            s(&r.session("COM0").expect("session"), "vtty")
        };
        // 先讓開關穩定（事件取出掃一次、延遲後再掃一次）。
        for _ in 0..3 {
            r.clock.advance(Duration::from_secs(3));
            r.settle();
        }
        let base = fake(&r).held_calls();
        let mut elapsed = Duration::ZERO;
        // 穩定前的最後一次掃描最早在第一個 hub tick（3 s），沒有持有者的保底為「超過」600 s 才掃；
        // 所以從 rig 起算（前面穩定用的 9 s 也算進去）整段要短於 600 s。
        let settle_ticks = Duration::from_secs(9);
        let mut scan_at = Vec::new();
        while settle_ticks + elapsed + Duration::from_secs(3) < Duration::from_secs(600) {
            let before = fake(&r).held_calls();
            r.clock.advance(Duration::from_secs(3));
            elapsed += Duration::from_secs(3);
            r.settle();
            if fake(&r).held_calls() != before {
                scan_at.push(elapsed);
            }
        }
        let scans = fake(&r).held_calls() - base;
        let stats = fake(&r).scan_gate_stats().unwrap();
        if minicom_open {
            let (min_gap, max_gap) = (Duration::from_secs(60), Duration::from_secs(63));
            let gaps_ok = scan_at.first().is_some_and(|first| *first <= max_gap)
                && scan_at.windows(2).all(|w| w[1] - w[0] > min_gap && w[1] - w[0] <= max_gap);
            assert!(
                gaps_ok && scans == scan_at.len() as u64,
                "minicom 開著、閒置 {elapsed:?}：只有 60 s 保底（每次相隔 60～63 s），實際 {scans} 次（{scan_at:?}）：{stats:?}"
            );
        } else {
            assert_eq!(scans, 0, "沒有持有者、閒置 {elapsed:?} 內掃了 {scans} 次（{scan_at:?}）：{stats:?}");
        }
        assert!(stats.cached > 0, "hub 仍照常拉取，只是回快取：{stats:?}");
        assert!(fake(&r).scan_gate_warnings().is_empty(), "{:?}", fake(&r).scan_gate_warnings());
        // 狀態仍正確：被監看的 vtty 仍在 console 清單。
        let l = r.call("session.console_list", r#"{"selector":"COM0"}"#);
        assert!(j(&l).contains(&vtty), "{}", j(&l));
    }
}

/// Q5（rig 層）：漏掉的事件由保底補上，並記一次 WARNING。有持有者時保底 60 s（編排者 12-26 裁決，BC-48）：
/// 漏掉關閉事件後，超過 60 s 的第一個 hub tick（最後一次掃描最晚在穩定期 t=9 s，所以 22 個 tick＝66 s 內）一定看到
/// 關閉；之後沒有人持有的 console 照 0.5.2 的 peer grace 被回收。
#[test]
fn q5_missed_event_caught_by_backstop_with_warning() {
    let r = ServiceRig::with_gated_pty_console_backend();
    let a = r.call("session.console_attach", r#"{"selector":"COM0","label":"a"}"#);
    let vtty = s(&a, "vtty");
    fake(&r).set_held(held(&[&vtty]));
    for _ in 0..3 {
        r.clock.advance(Duration::from_secs(3));
        r.settle();
    }
    fake(&r).set_held_silently(held(&[])); // minicom 關閉，但事件漏掉
    for _ in 0..22 {
        r.clock.advance(Duration::from_secs(3));
        r.settle();
    }
    let warnings = fake(&r).scan_gate_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("保底") && w.contains(&vtty)),
        "漏掉關閉事件 66 s 後仍未由保底補上：{warnings:?} {:?}",
        fake(&r).scan_gate_stats()
    );
    assert_eq!(fake(&r).scan_gate_stats().unwrap().backstop_mismatches, 1);
    let mut pruned = false;
    for _ in 0..5 {
        r.clock.advance(Duration::from_secs(3));
        r.settle();
        if !j(&r.call("session.console_list", r#"{"selector":"COM0"}"#)).contains(&vtty) {
            pruned = true;
            break;
        }
    }
    assert!(pruned, "保底看到關閉後，沒有人持有的 console 應照 peer grace 回收");
    assert_eq!(fake(&r).scan_gate_stats().unwrap().backstop_mismatches, 1, "同一次漏失只記一次");
}
