//! J24：取消週期 Tick 前的期限清冊。所有時間均為注入的單調時鐘。
//!
//! | 行為 | 期限來源 | 喚醒者 |
//! |---|---|---|
//! | 背景 capture 收尾 | 終態／最後 RX ＋ quiet_window_s | actor 期限；reader 結算通知 |
//! | READY 再確認耗盡 | QuietState.deadline／attempts | actor 期限；登入完成事件 |
//! | boot quiet／證據等待 | boot_quiet_until／boot_evidence_wait_until | BootQuietExpired；actor 期限 |
//! | agent lease 到期 | lease.expires_at | LeaseExpiry |
//! | boot lease 結束後恢復 | lease／op／login 結束 | 對應事件，不另輪詢 |
//! | reboot recovery | next_attempt／deadline（含 quiet 延長、未結束的行延後與 cap） | actor 期限 |
//! | 自動重探 | 首次失敗後的下一個原 Tick 刻度、next_reprobe_at、最後 RX ＋ 3 秒、busy 起點 ＋ T_busy | actor 期限；RX／op 完成 |
//! | human 抑制重探 | 持 lease 者最後按鍵、UART 上未結束的行最後一次送出（issue 483），各 ＋ HUMAN_ACTIVE_WINDOW_S（含端點），取較晚者 | actor 期限；console 事件、TX 完成 |
//! | passthrough 升 READY | quiet_since ＋ 30 秒 | actor 期限；RX 重設 |
//! | issue 233 STALL／恢復通知重試 | 失敗回條 ＋ 1 秒 | actor 期限；成功後下一個待送通知 |
//! | issue 363 命令靜置 Q／飢餓 C | 候選／最後 RX ＋ Q、首候選 ＋ C、命令 D | 完成等待者的 RX／時鐘通知 |
//! | human 行／孤兒輸入 | human_gate／orphan 的絕對期限 | HumanGateExpiry／OrphanInputExpiry |
//! | drain／bind／custody | 各 Schedule 的絕對期限 | DrainTimeout／BindWaitTimeout／CustodyPoll |
//!
//! 保底在測試中停用；不得由測試手動注入 Tick 代替產品的期限喚醒。
#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;
use support::*;
use sw_pal::traits::Clock;

fn advance_to(h: &ActorRig, at: u64) {
    h.settle("J24 推進前");
    let now = h.clock.mono_ns();
    assert!(at >= now);
    h.clock.advance(Duration::from_nanos(at - now));
    h.settle("J24 推進後");
}

#[test]
fn j23_idle_actor_has_no_one_second_tick() {
    let h = ActorRig::new_with_controlled_clock(SHELL_PROFILE);
    h.settle("J23 actor 初始停放");
    let before = h.actor_probe().entries("Tick").len();
    advance_to(&h, 1_000_000_000);
    assert_eq!(h.actor_probe().entries("Tick").len(), before, "無工作不得週期 Tick");
}

#[test]
fn j24_passthrough_quiet_deadline_before_one_ns_and_at_deadline() {
    let h = ActorRig::new_with_controlled_clock(PASSTHROUGH_PROFILE).attach();
    // 把 RX 起點移出原本整秒 Tick 的格點，才能抓到等下一秒才處理的延遲。
    advance_to(&h, 123_456_789);
    h.inject_rx(b"boot log\r\n");
    let due = h.clock.mono_ns() + 30_000_000_000;
    advance_to(&h, due - 1);
    assert_eq!(h.get_state()["state"], sw_proto::pyjson::PyValue::from("ATTACHED"));
    advance_to(&h, due);
    assert_eq!(h.get_state()["state"], sw_proto::pyjson::PyValue::from("READY"), "靜置到期不得等下一個 Tick");
}

#[test]
fn j24_agent_lease_expiry_before_one_ns_and_at_deadline() {
    let h = ActorRig::new_with_controlled_clock(SHELL_PROFILE).ready();
    let reply = h.request(open_req("agent:j24", 2.0, "", false));
    assert_eq!(reply["ok"], sw_proto::pyjson::PyValue::Bool(true));
    let id = reply["interactive_id"].as_str().unwrap();
    // Python 原語意是嚴格大於 timeout；第一個到期時刻為 timeout 後 1 ns。
    let due = h.clock.mono_ns() + 2_000_000_001;
    advance_to(&h, due - 1);
    // status RPC 會 touch lease；以唯讀 session 視圖觀察，不能延長待驗期限。
    assert_eq!(h.get_state()["interactive_session_id"], sw_proto::pyjson::PyValue::from(id));
    let before = h.actor_probe().entries("LeaseExpiry").len();
    advance_to(&h, due);
    assert!(h.actor_probe().entries("LeaseExpiry").len() > before);
    assert!(h.get_state()["interactive_session_id"].is_null());
    assert_eq!(h.request(status_req(id, 80))["error_code"], sw_proto::pyjson::PyValue::from("INTERACTIVE_EXPIRED"));
}
