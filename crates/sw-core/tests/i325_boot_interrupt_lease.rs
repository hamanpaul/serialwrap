//! issue 325（BC-38）：reboot 後可取得並保有 boot_interrupt lease（rulings v053「issue 325」表 R1～R11）。
//!
//! 一律使用 `CoreHarness`（FakeClock 只由測試推進，事件逐一投遞；不跑真的登入，`StartLogin`／`StartOp` 以效果回傳），
//! 判定只看明確事件：RPC 回應、`public()` 的 state／last_error、core 的 lease、`Fence::admit` 的判定與 daemon 主動送出的
//! 效果（`StartLogin`、`StartOp`、`HumanTx`）。「零 TX」指觀察期間 core 沒有發出任何會送位元組的效果。
//!
//! 每列以 `each_cell` 逐格執行，一格失敗不影響其他格，最後列出全部紅格。
#![cfg(feature = "test-fakes")]
mod support;

use std::time::Duration;

use support::*;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::{ControlEvent, TimerEvent};
use sw_core::op_runner::OpOutcome;
use sw_core::session_core::{Effect, OpGrant, SessionRequest, SessionState};
use sw_core::tx_writer::{Fence, FenceReject, TxClass, TxPermit};
use sw_pal::traits::Clock;
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyValue};

const STUCK: &str = "BOOTLOADER_STUCK";

/// prplOS 樣式的 profile（prompt `root@prplOS:/# `；bootloader 清單為內建三式）。沒有帳密。
const PRPL: &str = "profiles:\n  p:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    login_regex: '(?mi)^login:\\s*$'\n    password_regex: '(?mi)^password:\\s*$'\n    ready_probe: 'echo __READY__${nonce}'\n    bootloader_prompts: ['^=> $', '^U-Boot> $', '^CFE> $']\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: p, act_no: 1, alias: p+1, device_by_id: /s/by-id/usb-A}\n";

const BANNER: &[u8] =
    b"\r\nU-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\n\r\nDRAM:  512 MiB\r\n";
const COUNTDOWN: &[u8] = b"Hit any key to stop autoboot:  3 ";
const COUNTDOWN_2: &[u8] = b"\x08\x08\x08 2 ";
const UBOOT_PROMPT: &[u8] = b"\x08\x08\x08 0 \r\n=> ";

fn s(d: &PyDict, key: &str) -> Option<String> {
    d.get(key).and_then(PyValue::as_str).map(str::to_string)
}

fn b(d: &PyDict, key: &str) -> Option<bool> {
    d.get(key).and_then(PyValue::as_bool)
}

/// RX 同時寫進 RxShared 視窗（core 的尾行判斷讀這份）與投遞給 core。
fn feed_rx(h: &mut CoreHarness, bytes: &[u8]) -> Vec<Effect> {
    let epoch = h.epoch();
    let now = h.clock.mono_ns();
    h.rx.append(bytes, now, epoch, 0);
    h.rx(bytes)
}

/// daemon 主動送出位元組的效果（登入／probe、前景 op、human TX）。
fn daemon_tx(fx: &[Effect]) -> Vec<String> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::StartLogin { .. } => Some("StartLogin".to_string()),
            Effect::StartOp { .. } => Some("StartOp".to_string()),
            Effect::HumanTx { .. } => Some("HumanTx".to_string()),
            _ => None,
        })
        .collect()
}

fn has_start_login(fx: &[Effect]) -> bool {
    fx.iter().any(|e| matches!(e, Effect::StartLogin { .. }))
}

/// READY 下送出 `reboot`，prompt 立刻回來（prplOS 的非同步 reboot）：state 維持 READY，`ready_reconfirm_pending`、開機證據
/// 等待中，quiet 已由 prompt 解除。
fn async_rebooted() -> CoreHarness {
    let mut h = CoreHarness::new(PRPL);
    h.to_ready();
    async_reboot_of(&mut h, "reboot", false);
    h
}

/// 已在 READY 的測試台送出重開機命令而 prompt 立刻回來（見 [`async_rebooted`]）。
fn async_reboot_of(h: &mut CoreHarness, cmd: &str, expect_reboot: bool) {
    let mut req = agent_submit(cmd);
    req.expect_reboot = expect_reboot;
    let (response, fx) = h.rpc_full(SessionRequest::Submit(req));
    response.expect("重開機命令受理");
    let op_id = fx
        .iter()
        .find_map(|e| match e {
            Effect::StartOp { grant, .. } => Some(grant.op_id),
            _ => None,
        })
        .expect("重開機命令起跑");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    h.feed(ControlEvent::OpFinished {
        op_id,
        epoch,
        outcome: OpOutcome::CommandResult(pydict! {
            "ok" => true,
            "execution_mode" => "line",
            "stdout" => "",
            "partial" => false,
        }),
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(
        h.core.state(),
        SessionState::Ready,
        "前置：非同步 reboot 後 READY：{p:?}"
    );
    assert_eq!(
        p["ready_reconfirm_pending"],
        PyValue::Bool(true),
        "前置：{p:?}"
    );
    assert!(
        !p["boot_evidence_wait_remaining_s"].is_null(),
        "前置：開機證據等待中：{p:?}"
    );
}

/// READY 下送出 `reboot`，prompt 沒有回來（同步 reboot）：RECOVERING，reboot 恢復在 quiet 中被動等待（沒有 login run）。
fn sync_rebooted() -> CoreHarness {
    let mut h = CoreHarness::new(PRPL);
    h.to_ready();
    sync_reboot(&mut h);
    h
}

/// 已在 READY 的測試台送出同步 `reboot`（見 [`sync_rebooted`]）。
fn sync_reboot(h: &mut CoreHarness) {
    let started = h.start_foreground_command("reboot");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    h.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    assert_eq!(
        h.core.state(),
        SessionState::Recovering,
        "前置：同步 reboot 後 RECOVERING"
    );
    let fx = h.advance(Duration::from_secs(1));
    assert!(
        !has_start_login(&fx),
        "前置：quiet 中被動等待，沒有 login run"
    );
}

fn open(h: &mut CoreHarness, owner: &str, timeout_s: f64, allow_attached: bool) -> PyDict {
    h.rpc(open_req(owner, timeout_s, "", allow_attached))
        .expect("interactive_open 不得丟例外")
}

/// R1／R3 的期待回應：救援 lease、`boot_interrupt:true`、期限上限 120 秒（要求 500 秒）。
fn assert_boot_interrupt_lease(h: &CoreHarness, r: &PyDict, entry: &str) -> String {
    assert_eq!(b(r, "ok"), Some(true), "{entry}：{r:?}");
    assert_eq!(b(r, "recovery_mode"), Some(true), "{entry}：{r:?}");
    assert_eq!(b(r, "boot_interrupt"), Some(true), "{entry}：{r:?}");
    let lease = h.core.active_lease().expect("{entry}：lease 已開");
    assert!(lease.recovery_mode, "{entry}：lease 為救援 lease");
    assert_eq!(lease.timeout_s, 120.0, "{entry}：期限上限 120 秒");
    s(r, "interactive_id").expect("interactive_id")
}

fn lease_alive(h: &mut CoreHarness, id: &str) -> bool {
    let st = h.rpc(status_req(id, 64)).expect("interactive_status");
    b(&st, "ok") == Some(true)
}

/// interactive_send 的 grant（`StartOp`）；回覆等 TX 結算。
fn send_grant(h: &mut CoreHarness, id: &str, data: &str) -> OpGrant {
    let (_rx, fx) = h.rpc_deferred(send_req(id, data, "plain"));
    fx.iter()
        .find_map(|e| match e {
            Effect::StartOp { grant, .. } => Some(grant.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("interactive_send 應排入 TX：{:?}", daemon_tx(&fx)))
}

/// grant 對應的 LeaseOwner permit 此刻能否通過 fence（op 執行緒在 OS 提交前的重驗）。
fn fence_admits(h: &CoreHarness, grant: &OpGrant, owner: &str) -> Result<(), FenceReject> {
    let permit = TxPermit {
        op_id: grant.op_id,
        epoch: grant.epoch,
        owner_gen: grant.owner_gen,
        fsm_gen: grant.fsm_gen,
        class: TxClass::LeaseOwner,
        source: owner.to_string(),
        cmd_id: None,
        log: true,
        secret_tx: None,
        input_epoch: None,
        replay_hold: None,
        probe_id: None,
    };
    h.fence.with(|st| Fence::admit(st, &permit))
}

/// 逐格執行並收集失敗的格。
fn each_cell<C>(cells: impl IntoIterator<Item = (String, C)>, check: impl Fn(&str, C)) {
    let mut failed = Vec::new();
    let mut total = 0usize;
    for (name, cell) in cells {
        total += 1;
        let run = std::panic::AssertUnwindSafe(|| check(&name, cell));
        match std::panic::catch_unwind(run) {
            Ok(()) => println!("[綠] {name}"),
            Err(_) => {
                println!("[紅] {name}");
                failed.push(name);
            }
        }
    }
    assert!(total > 0, "情況表不得為空");
    assert!(
        failed.is_empty(),
        "{} / {total} 格紅：{failed:?}",
        failed.len()
    );
}

#[derive(Clone, Copy)]
enum Boot {
    /// 非同步 reboot：READY、開機證據等待中（還沒有 banner）。
    EvidenceWait,
    /// 非同步 reboot 後收到 U-Boot banner：READY、quiet armed。
    QuietArmed,
    /// 只剩 `ready_reconfirm_pending`（證據等待與 quiet 都已結束）。
    PendingOnly,
    /// 同步 reboot：RECOVERING 的被動等待段。
    Recovering,
}

fn boot_state(boot: Boot) -> CoreHarness {
    match boot {
        Boot::EvidenceWait => async_rebooted(),
        Boot::QuietArmed => {
            let mut h = async_rebooted();
            feed_rx(&mut h, BANNER);
            assert!(
                !h.public()["boot_quiet_remaining_s"].is_null(),
                "前置：quiet armed"
            );
            h
        }
        Boot::PendingOnly => {
            let mut h = async_rebooted();
            h.core.set_boot_evidence_wait_until_for_test(0);
            let p = h.public();
            assert!(p["boot_quiet_remaining_s"].is_null(), "前置：{p:?}");
            assert!(p["boot_evidence_wait_remaining_s"].is_null(), "前置：{p:?}");
            assert_eq!(
                p["ready_reconfirm_pending"],
                PyValue::Bool(true),
                "前置：{p:?}"
            );
            h
        }
        Boot::Recovering => sync_rebooted(),
    }
}

fn boot_cells() -> Vec<(String, Boot)> {
    vec![
        ("開機證據等待中".to_string(), Boot::EvidenceWait),
        ("quiet armed".to_string(), Boot::QuietArmed),
        (
            "只有 ready_reconfirm_pending".to_string(),
            Boot::PendingOnly,
        ),
        ("RECOVERING 被動等待段".to_string(), Boot::Recovering),
    ]
}

// ---------------------------------------------------------------------------
// R1／R3：READY 的開機週期狀態與 RECOVERING 被動等待段，帶 allow_attached 走救援判定。

/// R1（三格）與 R3（一格）。改壞 `interactive_open_branches` 的 READY 開機週期分支（拿掉 `ready_boot_cycle`，READY 一律
/// 開一般 lease）即紅前三格；改壞 `interactive_open` 的 RECOVERING 判斷（RECOVERING 一律回 SESSION_RECOVERING）即紅第四格。
#[test]
fn i325_r1_r3_allow_attached_in_boot_cycle_grants_boot_interrupt_lease() {
    each_cell(boot_cells(), |name, boot| {
        let mut h = boot_state(boot);
        let r = open(&mut h, "agent", 500.0, true);
        assert_boot_interrupt_lease(&h, &r, name);
    });
}

/// R2：READY 但沒有開機週期狀態 → 一般 lease（不變）。起點即綠（守護格）。改壞 `ready_boot_cycle`（任何 READY 都算開機週期）
/// 即紅（連同 R6 的「帶 allow_attached」格）。
#[test]
fn i325_r2_ready_without_boot_cycle_general_lease() {
    let mut h = CoreHarness::new(PRPL);
    h.to_ready();
    let r = open(&mut h, "agent", 500.0, true);
    assert_eq!(b(&r, "ok"), Some(true), "{r:?}");
    assert_eq!(b(&r, "recovery_mode"), Some(false), "{r:?}");
    assert!(r.get("boot_interrupt").is_none(), "{r:?}");
    assert_eq!(
        h.core.active_lease().unwrap().timeout_s,
        500.0,
        "一般 lease 不 clamp"
    );
}

/// R4：RECOVERING 但 reboot 恢復的 login run 在途，或不是 reboot 恢復（RECOVERING 不帶 reboot 恢復）→ SESSION_RECOVERING（不變）。
/// 起點即綠（守護格）。改壞 `reboot_passive_wait`（拿掉 `login_run.is_none()`）即紅：改回 SESSION_INTERACTIVE_BUSY。
#[test]
fn i325_r4_other_recovering_refused() {
    let mut h = sync_rebooted();
    // 舊 shell 的 prompt 解除 quiet，事件當下即可起 reboot 恢復的 probe（login run 在途）。
    let mut fx = feed_rx(&mut h, b"\r\nroot@prplOS:/# ");
    fx.extend(h.advance(Duration::from_secs(1)));
    assert!(has_start_login(&fx), "前置：reboot 恢復的 login run 在途");
    let r = open(&mut h, "agent", 30.0, true);
    assert_eq!(
        s(&r, "error_code").as_deref(),
        Some("SESSION_RECOVERING"),
        "{r:?}"
    );
    assert!(h.core.active_lease().is_none(), "不得開 lease");
}

/// R9：沒有帶 allow_attached → 不變（READY 開機週期內為一般 lease；RECOVERING 回 SESSION_RECOVERING）。起點即綠（守護格）。
/// 改壞 `interactive_open_branches` 的 `allow_attached` 判斷（一律走救援判定）即紅。
#[test]
fn i325_r9_without_allow_attached_unchanged() {
    each_cell(boot_cells(), |name, boot| {
        let mut h = boot_state(boot);
        let r = open(&mut h, "agent", 500.0, false);
        if matches!(boot, Boot::Recovering) {
            assert_eq!(
                s(&r, "error_code").as_deref(),
                Some("SESSION_RECOVERING"),
                "{name}：{r:?}"
            );
        } else {
            assert_eq!(b(&r, "ok"), Some(true), "{name}：{r:?}");
            assert_eq!(b(&r, "recovery_mode"), Some(false), "{name}：{r:?}");
            assert!(r.get("boot_interrupt").is_none(), "{name}：{r:?}");
        }
    });
}

/// R9（PR 440 審查）：boot_interrupt 救援 lease 只給 agent。human owner（service 正規化為 `human:…`）帶 allow_attached 時與
/// 不帶相同——READY 為一般 lease、RECOVERING 為 SESSION_RECOVERING；不得回 `boot_interrupt:true` 卻沒有對應的保護。改壞
/// `interactive_open`／`interactive_open_branches` 的 owner 判斷即紅。
#[test]
fn i325_r9_human_owner_unchanged_with_allow_attached() {
    each_cell(boot_cells(), |name, boot| {
        let observe = |allow_attached: bool| {
            let mut h = boot_state(boot);
            let r = open(&mut h, "human:cli", 500.0, allow_attached);
            (
                b(&r, "ok"),
                s(&r, "error_code"),
                b(&r, "recovery_mode"),
                b(&r, "boot_interrupt"),
                h.core.active_lease().map(|lease| (lease.owner.clone(), lease.timeout_s)),
            )
        };
        let with = observe(true);
        assert_eq!(with, observe(false), "{name}：帶不帶 allow_attached 都相同");
        assert_ne!(with.3, Some(true), "{name}：{with:?}");
    });
}

// ---------------------------------------------------------------------------
// R5／R6：之後的 banner、倒數行與 DF-20。

/// R5：本次開機週期內開的 boot_interrupt lease，之後再收到 banner、倒數行、又一次重開機的 banner 都不撤銷。
/// 改壞 rx_chunk 的 `Armed` 分支（不論 lease 種類一律 `invalidate_agent_lease_df20`）即紅。
#[test]
fn i325_r5_banner_and_countdown_do_not_revoke_boot_interrupt_lease() {
    each_cell(boot_cells(), |name, boot| {
        let mut h = boot_state(boot);
        let r = open(&mut h, "agent", 120.0, true);
        let id = s(&r, "interactive_id").expect("interactive_id");
        for (what, chunk) in [
            ("banner", BANNER),
            ("倒數行", COUNTDOWN),
            ("倒數更新", COUNTDOWN_2),
            ("倒數行分段到達（前半）", b"\r\nHit any "),
            ("倒數行分段到達（後半）", b"key to stop autoboot:  1 "),
            ("又一次重開機的 banner", BANNER),
            ("又一次倒數行", COUNTDOWN),
        ] {
            feed_rx(&mut h, chunk);
            assert!(
                lease_alive(&mut h, &id),
                "{name}：{what} 之後 lease 不得被撤銷"
            );
        }
    });
}

/// 倒數期間在途的按鍵不掉（R5「owner_gen 不得使在途按鍵失效」）：interactive_send 已取得 grant、尚未提交時收到倒數行，
/// 提交前的 fence 重驗仍放行。改壞 `apply_quiet_armed`（boot_interrupt lease 期間照舊遞增 owner_gen）即紅。
#[test]
fn i325_r5_inflight_key_survives_countdown_line() {
    each_cell(boot_cells(), |name, boot| {
        let mut h = boot_state(boot);
        let r = open(&mut h, "agent", 120.0, true);
        let id = s(&r, "interactive_id").expect("interactive_id");
        if !matches!(boot, Boot::QuietArmed) {
            feed_rx(&mut h, BANNER);
        }
        let grant = send_grant(&mut h, &id, " ");
        assert_eq!(
            fence_admits(&h, &grant, "agent"),
            Ok(()),
            "{name}：前置：倒數行之前可提交"
        );
        feed_rx(&mut h, COUNTDOWN);
        assert_eq!(
            fence_admits(&h, &grant, "agent"),
            Ok(()),
            "{name}：倒數行之後，在途按鍵仍須通過 fence"
        );
        feed_rx(&mut h, COUNTDOWN_2);
        assert_eq!(
            fence_admits(&h, &grant, "agent"),
            Ok(()),
            "{name}：倒數更新之後同上"
        );
    });
}

/// R6：開機前就開著的 agent lease（READY、沒有開機週期狀態）照 DF-20 失效一次；在途按鍵被 fence 擋下。起點即綠（DF-20 守護）。
/// 改壞 `rescue_lease_active`（不看 `recovery_mode`，任何 agent lease 都豁免 DF-20）即紅。
#[test]
fn i325_r6_pre_boot_lease_invalidated_inflight_key_fenced() {
    each_cell(
        [
            ("不帶 allow_attached", false),
            ("帶 allow_attached（R2 的一般 lease）", true),
        ]
        .map(|(n, a)| (n.to_string(), a)),
        |name, allow| {
            let mut h = CoreHarness::new(PRPL);
            h.to_ready();
            let r = open(&mut h, "agent", 60.0, allow);
            let id = s(&r, "interactive_id").expect("interactive_id");
            let grant = send_grant(&mut h, &id, "STALE\n");
            feed_rx(&mut h, BANNER);
            assert_eq!(
                fence_admits(&h, &grant, "agent"),
                Err(FenceReject::OwnerMismatch),
                "{name}：開機前的在途按鍵不得打進 bootloader"
            );
            let st = h.rpc(status_req(&id, 64)).unwrap();
            assert_eq!(
                s(&st, "error_code").as_deref(),
                Some("INTERACTIVE_NOT_FOUND"),
                "{name}：{st:?}"
            );
        },
    );
}

// ---------------------------------------------------------------------------
// R7：lease 結束。

#[derive(Clone, Copy)]
enum End {
    Close,
    Expire,
}

/// R7：lease 結束時板子停在 `=> ` → 依 U1／U5 收斂為 ATTACHED＋BOOTLOADER_STUCK，零 TX（不先送空 Enter：U-Boot 會重複上一個
/// 命令）。改壞 tick 的 lease 結束收斂（拿掉 bootloader 尾行判斷）即紅。
#[test]
fn i325_r7_lease_end_at_bootloader_converges_stuck_zero_tx() {
    let mut cells = Vec::new();
    for (bn, boot) in boot_cells() {
        for (en, end) in [("close", End::Close), ("到期", End::Expire)] {
            cells.push((format!("{bn}／{en}"), (boot, end)));
        }
    }
    each_cell(cells, |name, (boot, end)| {
        let mut h = boot_state(boot);
        let r = open(&mut h, "agent", 30.0, true);
        let id = s(&r, "interactive_id").expect("interactive_id");
        feed_rx(&mut h, BANNER);
        feed_rx(&mut h, COUNTDOWN);
        let grant = send_grant(&mut h, &id, " ");
        let epoch = h.epoch();
        h.feed(ControlEvent::OpFinished {
            op_id: grant.op_id,
            epoch,
            outcome: OpOutcome::Sent { bytes: 1 },
            after_rx_seq: None,
        });
        feed_rx(&mut h, UBOOT_PROMPT);
        let mut fx = Vec::new();
        match end {
            End::Close => {
                let c = h.rpc(close_req(&id)).unwrap();
                assert_eq!(b(&c, "ok"), Some(true), "{name}：{c:?}");
                fx.extend(h.advance(Duration::from_secs(1)));
            }
            End::Expire => {
                fx.extend(h.advance(Duration::from_secs(32)));
                assert!(h.core.active_lease().is_none(), "{name}：lease 已到期收回");
            }
        }
        let p = h.public();
        assert_eq!(p["state"], PyValue::from("ATTACHED"), "{name}：{p:?}");
        assert_eq!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
        fx.extend(h.advance(Duration::from_secs(260)));
        assert_eq!(
            daemon_tx(&fx),
            Vec::<String>::new(),
            "{name}：lease 結束後零 TX"
        );
        assert_eq!(
            h.public()["last_error"],
            PyValue::from(STUCK),
            "{name}：維持鎖定"
        );
    });
}

/// R7：lease 結束時尾行不是 bootloader 尾行（板子開到 Linux）→ 恢復 READY 再確認（READY）或 reboot 恢復（RECOVERING）。
#[test]
fn i325_r7_lease_end_not_at_bootloader_resumes_confirmation() {
    each_cell(
        [
            ("READY 只有 pending", Boot::PendingOnly),
            ("RECOVERING", Boot::Recovering),
        ]
        .map(|(n, b)| (n.to_string(), b)),
        |name, boot| {
            let mut h = boot_state(boot);
            let r = open(&mut h, "agent", 30.0, true);
            let id = s(&r, "interactive_id").expect("interactive_id");
            feed_rx(&mut h, b"\r\nStarting kernel ...\r\n\r\nroot@prplOS:/# ");
            let (c, mut fx) = h.rpc_full(close_req(&id));
            let c = c.expect("關閉 lease");
            assert_eq!(b(&c, "ok"), Some(true), "{name}：{c:?}");
            for _ in 0..5 {
                fx.extend(h.advance(Duration::from_secs(1)));
                if has_start_login(&fx) {
                    break;
                }
            }
            assert!(
                has_start_login(&fx),
                "{name}：lease 結束後恢復確認（起 login run）"
            );
            assert_ne!(h.public()["last_error"], PyValue::from(STUCK), "{name}");
        },
    );
}

/// R7（同步 reboot）：agent 接連開兩個 boot_interrupt lease（各以 120 秒上限到期），合計超過 reboot 恢復原本的期限（quiet 窗
/// 180 秒＋hard timeout）；第二個 lease 期間板子開到 Linux、lease 到期 → 恢復確認（起 login run），不以 RECOVERY_TIMEOUT
/// 收場：lease 期間不判逾時，lease 結束後期限重新起算。兩個 lease 期間 daemon 零 TX。改壞 `resume_after_boot_lease` 的
/// 期限重設（拿掉 `rr.deadline`／`rr.cap` 的重算）即紅：lease 一到期就 ATTACHED＋RECOVERY_TIMEOUT、沒有 login run。
#[test]
fn i325_r7_recovery_deadline_restarts_after_lease() {
    let mut h = sync_rebooted();
    let mut during = Vec::new();
    for round in 1..=2 {
        let r = open(&mut h, "agent", 500.0, true);
        assert_boot_interrupt_lease(&h, &r, &format!("第 {round} 個 lease"));
        for sec in 0..119 {
            if round == 2 && sec == 100 {
                feed_rx(&mut h, b"\r\nStarting kernel ...\r\n\r\nroot@prplOS:/# ");
            }
            during.extend(h.advance(Duration::from_secs(1)));
        }
        assert!(
            h.core.active_lease().is_some(),
            "第 {round} 個 lease 尚未到期"
        );
        assert_eq!(
            h.core.state(),
            SessionState::Recovering,
            "第 {round} 個 lease 期間不判 reboot 恢復逾時"
        );
        if round == 1 {
            // 第一個 lease 到期（板子仍無輸出：不在 bootloader 尾行）→ 恢復被動等待，可再開下一個。
            during.extend(h.advance(Duration::from_secs(2)));
            assert!(h.core.active_lease().is_none(), "第 1 個 lease 已到期");
            assert_eq!(
                h.core.state(),
                SessionState::Recovering,
                "第 1 個 lease 到期後仍在 reboot 恢復"
            );
        }
    }
    assert_eq!(daemon_tx(&during), Vec::<String>::new(), "lease 期間零 TX");
    assert!(!has_start_login(&during), "lease 期間不起 login run");
    let mut after = Vec::new();
    for _ in 0..3 {
        after.extend(h.advance(Duration::from_secs(1)));
        if has_start_login(&after) {
            break;
        }
    }
    assert!(h.core.active_lease().is_none(), "第 2 個 lease 已到期");
    assert!(
        has_start_login(&after),
        "lease 到期後恢復確認：{:?}",
        h.public()
    );
    assert_eq!(h.core.state(), SessionState::Recovering, "{:?}", h.public());
    assert_ne!(
        h.public()["last_error"],
        PyValue::from("RECOVERY_TIMEOUT"),
        "不得以 RECOVERY_TIMEOUT 收場"
    );
}

// ---------------------------------------------------------------------------
// recovery 迴圈與 boot_interrupt lease 不同時送 TX（審查第 3 項；R3「lease 期間 recovery 不得送 TX」、R7「lease 結束才恢復」）。

/// lease 期間 quiet 結束（prompt 解除 quiet、或期滿）也不起 READY 再確認或 reboot 恢復的 login run；lease 結束後才恢復。
/// 改壞 `reprobe_tick`／`reboot_recovery_tick` 的 lease 判斷即紅。
#[test]
fn i325_no_daemon_tx_while_boot_interrupt_lease_open() {
    each_cell(
        [
            ("READY 只有 pending、tick 推進", Boot::PendingOnly),
            ("RECOVERING、舊 prompt 解除 quiet", Boot::Recovering),
        ]
        .map(|(n, b)| (n.to_string(), b)),
        |name, boot| {
            let mut h = boot_state(boot);
            let r = open(&mut h, "agent", 120.0, true);
            let id = s(&r, "interactive_id").expect("interactive_id");
            feed_rx(&mut h, b"\r\nroot@prplOS:/# ");
            let mut fx = Vec::new();
            for _ in 0..30 {
                fx.extend(h.advance(Duration::from_secs(1)));
                assert!(lease_alive(&mut h, &id), "{name}：lease 仍有效");
            }
            assert_eq!(
                daemon_tx(&fx),
                Vec::<String>::new(),
                "{name}：lease 期間 daemon 零 TX"
            );
            let (closed, mut after) = h.rpc_full(close_req(&id));
            closed.expect("關閉 lease");
            for _ in 0..5 {
                after.extend(h.advance(Duration::from_secs(1)));
                if has_start_login(&after) {
                    break;
                }
            }
            assert!(has_start_login(&after), "{name}：lease 結束後恢復");
        },
    );
}

// ---------------------------------------------------------------------------
// R8：human 優先的既有規則不變。

/// R8：READY 開機週期內，human console 正在使用（60 秒內有輸入）→ SESSION_INTERACTIVE_BUSY（READY 分支的 human 優先規則）；
/// human 閒置 → stash human lease、開 boot_interrupt lease。改壞 R1 分支的 human 判斷（一律 stash）即紅第一格；改壞 R1
/// 分支（不分 allow_attached 走一般 lease）即紅第二格。
#[test]
fn i325_r8_human_priority_unchanged() {
    each_cell(
        [("human 使用中", true), ("human 閒置", false)].map(|(n, a)| (n.to_string(), a)),
        |name, active| {
            let mut h = async_rebooted();
            let a = h.attach_pty_console("c1", true);
            let hid = s(&a, "interactive_session_id").expect("human lease");
            if active {
                h.input("c1", b"x");
            } else {
                h.clock.advance(Duration::from_secs(61));
            }
            feed_rx(&mut h, BANNER);
            let r = open(&mut h, "agent", 500.0, true);
            if active {
                // human 行在途時由 issue 364 的閘門先回 SESSION_BUSY，否則由 READY 分支回 SESSION_INTERACTIVE_BUSY；兩者都是 human 優先。
                assert_eq!(b(&r, "ok"), Some(false), "{name}：{r:?}");
                assert!(
                    matches!(
                        s(&r, "error_code").as_deref(),
                        Some("SESSION_INTERACTIVE_BUSY" | "SESSION_BUSY")
                    ),
                    "{name}：{r:?}"
                );
                assert_eq!(
                    h.core.active_lease().map(|l| l.interactive_id.clone()),
                    Some(hid),
                    "{name}：human lease 不變"
                );
            } else {
                let id = assert_boot_interrupt_lease(&h, &r, name);
                assert_eq!(
                    b(&r, "soft_preempted"),
                    Some(true),
                    "{name}：與 READY 分支的 soft preempt 同一回應欄位：{r:?}"
                );
                assert_eq!(
                    h.core
                        .stashed_human_lease()
                        .map(|l| l.interactive_id.clone()),
                    Some(hid),
                    "{name}：human lease 移入 stash"
                );
                // human 在倒數期間打字：按鍵進 deferred、不上 UART，也不撤銷 agent 的 boot_interrupt lease。
                feed_rx(&mut h, COUNTDOWN);
                let fx = h.input("c1", b"x");
                assert_eq!(
                    daemon_tx(&fx),
                    Vec::<String>::new(),
                    "{name}：human 按鍵不上 UART"
                );
                assert!(lease_alive(&mut h, &id), "{name}：human 打字不撤銷 lease");
            }
        },
    );
}

// ---------------------------------------------------------------------------
// R10／R11：ATTACHED（含 BC-37 鎖定中）的救援 lease。

/// ATTACHED、已鎖定在 BOOTLOADER_STUCK 的測試台（`=> ` 經 L4 再鎖定）。
fn attached_locked() -> CoreHarness {
    let mut h = CoreHarness::new(PRPL);
    h.to_attached(None);
    feed_rx(&mut h, b"\r\n=> ");
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"), "前置：{p:?}");
    assert_eq!(p["last_error"], PyValue::from(STUCK), "前置：{p:?}");
    h
}

/// R10：ATTACHED（鎖定中）帶 allow_attached 開的救援 lease，bootloader 自己的輸出（prompt 重畫、含 `U-Boot` 字樣的命令
/// 輸出、banner、倒數行）不撤銷它；kernel 訊息解除鎖定時 lease 不中斷；期限照救援 lease 的上限。改壞 rx_chunk 的 `Armed`
/// 分支（一律 `invalidate_agent_lease_df20`）即紅。
#[test]
fn i325_r10_attached_rescue_lease_survives_bootloader_output() {
    let mut h = attached_locked();
    let r = open(&mut h, "agent", 500.0, true);
    assert_eq!(b(&r, "ok"), Some(true), "{r:?}");
    assert_eq!(b(&r, "recovery_mode"), Some(true), "{r:?}");
    assert_eq!(
        h.core.active_lease().unwrap().timeout_s,
        120.0,
        "救援 lease 上限"
    );
    let id = s(&r, "interactive_id").expect("interactive_id");
    let cells: Vec<(String, &[u8])> = vec![
        ("prompt 重畫".into(), b"\r\n=> "),
        (
            "含 U-Boot 字樣的命令輸出".into(),
            b"printenv ver\r\nver=U-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\n=> ",
        ),
        ("banner".into(), BANNER),
        ("倒數行".into(), COUNTDOWN),
        ("又停在 prompt".into(), UBOOT_PROMPT),
    ];
    for (what, chunk) in cells {
        feed_rx(&mut h, chunk);
        assert!(
            lease_alive(&mut h, &id),
            "R10：{what} 之後 lease 不得被撤銷"
        );
        assert_eq!(
            h.public()["last_error"],
            PyValue::from(STUCK),
            "R10：{what} 不解除鎖定"
        );
    }
    feed_rx(&mut h, b"boot\r\n\r\nStarting kernel ...\r\n\r\n");
    assert_ne!(
        h.public()["last_error"],
        PyValue::from(STUCK),
        "前置：kernel 訊息解除鎖定"
    );
    assert!(lease_alive(&mut h, &id), "R10：解除鎖定時 lease 不中斷");
}

/// R11：lease 結束時 BC-37 鎖定仍在 → 維持鎖定、零 TX，不因 lease 結束而重探。起點即綠（鎖定守護格）。lease 結束本身沒有
/// 任何重探入口，鎖定之後另有三重防護（L2 `reprobe_tick` 的鎖定判斷、收斂時重探預算已耗盡、`BOOTLOADER_STUCK` 不是可重探
/// 錯誤）：實測同時拿掉 L2、L4 送出前檢查並讓 `BOOTLOADER_STUCK` 可重探，此格仍綠，沒有單一行改壞能讓它轉紅。保留此格防
/// 日後新增「lease 結束即重探」的入口。
#[test]
fn i325_r11_lease_end_keeps_bootloader_lock_zero_tx() {
    each_cell(
        [("close", End::Close), ("到期", End::Expire)].map(|(n, e)| (n.to_string(), e)),
        |name, end| {
            let mut h = attached_locked();
            let r = open(&mut h, "agent", 30.0, true);
            let id = s(&r, "interactive_id").expect("interactive_id");
            feed_rx(&mut h, b"\r\n=> ");
            let mut fx = Vec::new();
            match end {
                End::Close => {
                    h.rpc(close_req(&id)).unwrap();
                }
                End::Expire => fx.extend(h.advance(Duration::from_secs(32))),
            }
            assert!(h.core.active_lease().is_none(), "{name}：lease 已結束");
            fx.extend(h.advance(Duration::from_secs(260)));
            assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "{name}：零 TX");
            let p = h.public();
            assert_eq!(p["state"], PyValue::from("ATTACHED"), "{name}：{p:?}");
            assert_eq!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
        },
    );
}

/// R1 的 READY 再確認 login run 在途時開 boot_interrupt lease → SESSION_INTERACTIVE_BUSY（與 ATTACHED 的 readiness run 同一
/// 規則）：不得讓 lease 的按鍵與 probe 交錯。改壞 R1 分支的 login run 判斷即紅。
#[test]
fn i325_r1_reconfirm_run_in_flight_busy() {
    let mut h = boot_state(Boot::PendingOnly);
    let fx = h.advance(Duration::from_secs(1));
    assert!(has_start_login(&fx), "前置：READY 再確認的 login run 在途");
    let r = open(&mut h, "agent", 30.0, true);
    assert_eq!(
        s(&r, "error_code").as_deref(),
        Some("SESSION_INTERACTIVE_BUSY"),
        "{r:?}"
    );
    assert!(h.core.active_lease().is_none(), "不得開 lease");
    // 收尾：再確認回 READY 後，pending 解除，回到 R2。
    let epoch = h.epoch();
    let gen = h.core.generations().fsm_gen;
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
}

// ---------------------------------------------------------------------------
// 第 2 輪審查（V053-f8730cc-1～5）的回歸：救援 lease 升為已確認 READY 後的 DF-20、lease 結束時在途的 op、長 lease 的 READY
// 再確認期限、RECOVERING 下的 TCP／PTY human 優先、lease 結束當下即收斂。

fn start_login_of(fx: &[Effect]) -> Option<(u64, u64)> {
    fx.iter().find_map(|e| match e {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

fn has_start_op(fx: &[Effect]) -> bool {
    fx.iter().any(|e| matches!(e, Effect::StartOp { .. }))
}

/// ATTACHED 鎖定中開的救援 lease，經 kernel 訊息解除鎖定、板子開到 Linux shell 之後，session 以自動重探或手動
/// `session attach` 升為已確認 READY（開機週期結束）；lease 仍開著。
fn rescue_lease_then_confirmed_ready(manual: bool) -> (CoreHarness, String) {
    let mut h = attached_locked();
    let r = open(&mut h, "agent", 120.0, true);
    assert_eq!(
        b(&r, "recovery_mode"),
        Some(true),
        "前置：救援 lease：{r:?}"
    );
    let id = s(&r, "interactive_id").expect("interactive_id");
    feed_rx(
        &mut h,
        b"boot\r\n\r\nStarting kernel ...\r\n\r\nroot@prplOS:/# ",
    );
    assert_ne!(
        h.public()["last_error"],
        PyValue::from(STUCK),
        "前置：kernel 訊息解除鎖定"
    );
    let fx = if manual {
        h.rpc_deferred(SessionRequest::SessionAttach).1
    } else {
        let mut fx = Vec::new();
        for _ in 0..10 {
            fx.extend(h.advance(Duration::from_secs(1)));
            if has_start_login(&fx) {
                break;
            }
        }
        fx
    };
    let (epoch, fsm_gen) = start_login_of(&fx).expect("前置：確認 READY 的 run 起跑");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(
        p["state"],
        PyValue::from("READY"),
        "前置：已確認 READY：{p:?}"
    );
    assert_eq!(
        p["ready_reconfirm_pending"],
        PyValue::Bool(false),
        "前置：沒有開機週期狀態：{p:?}"
    );
    assert!(lease_alive(&mut h, &id), "前置：救援 lease 仍開著");
    (h, id)
}

/// V053-f8730cc-1（R6、DF-20）：ATTACHED 開的救援 lease 在 session 升為已確認 READY（開機週期已結束）之後，下一次重開機的
/// banner 照 DF-20 使它失效；開機前的在途按鍵被 fence 擋下，不得打進 bootloader。R10 的豁免只到開機週期結束為止。
/// 改壞 rx_chunk 的 `keep_rescue`（不看「無開機週期的已確認 READY」）即紅兩格。
#[test]
fn i325_r6_rescue_lease_after_confirmed_ready_invalidated_by_next_boot() {
    each_cell(
        [("自動重探", false), ("手動 session attach", true)].map(|(n, m)| (n.to_string(), m)),
        |name, manual| {
            let (mut h, id) = rescue_lease_then_confirmed_ready(manual);
            let grant = send_grant(&mut h, &id, "STALE\n");
            feed_rx(&mut h, BANNER);
            assert_eq!(
                fence_admits(&h, &grant, "agent"),
                Err(FenceReject::OwnerMismatch),
                "{name}：開機前的在途按鍵不得打進 bootloader"
            );
            let st = h.rpc(status_req(&id, 64)).unwrap();
            assert_eq!(
                s(&st, "error_code").as_deref(),
                Some("INTERACTIVE_NOT_FOUND"),
                "{name}：{st:?}"
            );
        },
    );
}

/// V053-f8730cc-2（R7、BC-37 L2、審查第 3 項）：lease 結束（close／到期）時 agent 的 interactive_send 仍在途——在途期間不評估
/// 也不起 reboot 恢復或 READY 再確認；op 結束（`OpFinished`）的同一個事件內，板子停在 `=> ` → 零 TX 收斂為
/// ATTACHED＋BOOTLOADER_STUCK（不推進時鐘即可觀察），之後 260 秒零 TX。改壞 `resume_after_boot_lease`（在途時先清旗標
/// 再略過收斂）即紅八格。
#[test]
fn i325_r7_lease_end_with_send_in_flight_converges_after_op_finished() {
    let mut cells = Vec::new();
    for (bn, boot) in boot_cells() {
        for (en, end) in [("close", End::Close), ("到期", End::Expire)] {
            cells.push((format!("{bn}／{en}"), (boot, end)));
        }
    }
    each_cell(cells, |name, (boot, end)| {
        let mut h = boot_state(boot);
        let r = open(&mut h, "agent", 30.0, true);
        let id = s(&r, "interactive_id").expect("interactive_id");
        feed_rx(&mut h, BANNER);
        feed_rx(&mut h, COUNTDOWN);
        feed_rx(&mut h, UBOOT_PROMPT);
        let grant = send_grant(&mut h, &id, "printenv\r");
        let mut fx = Vec::new();
        match end {
            End::Close => {
                let c = h.rpc(close_req(&id)).unwrap();
                assert_eq!(b(&c, "ok"), Some(true), "{name}：{c:?}");
                fx.extend(h.advance(Duration::from_secs(3)));
            }
            End::Expire => {
                fx.extend(h.advance(Duration::from_secs(32)));
                assert!(h.core.active_lease().is_none(), "{name}：lease 已到期收回");
            }
        }
        assert_eq!(
            daemon_tx(&fx),
            Vec::<String>::new(),
            "{name}：op 在途期間零 TX"
        );
        let epoch = h.epoch();
        let mut after = h.feed(ControlEvent::OpFinished {
            op_id: grant.op_id,
            epoch,
            outcome: OpOutcome::Sent { bytes: 9 },
            after_rx_seq: None,
        });
        let p = h.public();
        assert_eq!(
            p["state"],
            PyValue::from("ATTACHED"),
            "{name}：op 結束當下收斂：{p:?}"
        );
        assert_eq!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
        after.extend(h.advance(Duration::from_secs(260)));
        assert_eq!(
            daemon_tx(&after),
            Vec::<String>::new(),
            "{name}：收斂後零 TX"
        );
        assert_eq!(
            h.public()["last_error"],
            PyValue::from(STUCK),
            "{name}：維持鎖定"
        );
    });
}

/// V053-f8730cc-3（R7）：READY 開機週期內開的 boot_interrupt lease 以 interactive_status 續約，持續超過 READY 再確認的期限
/// （非同步 reboot 起 300 秒）。lease 期間不判逾時、不提前收斂；結束時板子開到 Linux → 恢復 READY 再確認（起 login run），
/// 不以 READY_UNCONFIRMED 收場；期限到時停在 `=> ` → lease 結束時才依 U1 零 TX 收斂。改壞 `expire_reconfirm` 的 lease
/// 判斷即紅兩格。
#[test]
fn i325_r7_ready_reconfirm_deadline_paused_during_long_lease() {
    each_cell(
        [
            ("期限到時在 tftpboot、結束時開到 Linux", false),
            ("期限到時停在 =>", true),
        ]
        .map(|(n, a)| (n.to_string(), a)),
        |name, at_uboot| {
            let mut h = async_rebooted();
            let r = open(&mut h, "agent", 120.0, true);
            let id = assert_boot_interrupt_lease(&h, &r, name);
            feed_rx(&mut h, BANNER);
            feed_rx(&mut h, COUNTDOWN);
            feed_rx(&mut h, UBOOT_PROMPT);
            if !at_uboot {
                feed_rx(&mut h, b"tftpboot\r\nLoading: #################");
            }
            let mut during = Vec::new();
            for sec in 1..=310u32 {
                during.extend(h.advance(Duration::from_secs(1)));
                if sec % 30 == 0 {
                    assert!(
                        lease_alive(&mut h, &id),
                        "{name}：第 {sec} 秒 lease 仍有效（status 續約）"
                    );
                }
            }
            assert_eq!(
                daemon_tx(&during),
                Vec::<String>::new(),
                "{name}：lease 期間零 TX"
            );
            let p = h.public();
            assert_eq!(
                p["state"],
                PyValue::from("READY"),
                "{name}：lease 期間不提前收斂：{p:?}"
            );
            assert_ne!(
                p["ready_reconfirm_failed"],
                PyValue::Bool(true),
                "{name}：lease 期間不判 READY 再確認逾時：{p:?}"
            );
            assert!(lease_alive(&mut h, &id), "{name}：lease 仍有效");
            if at_uboot {
                let c = h.rpc(close_req(&id)).unwrap();
                assert_eq!(b(&c, "ok"), Some(true), "{name}：{c:?}");
                let mut fx = h.advance(Duration::from_secs(1));
                let p = h.public();
                assert_eq!(p["state"], PyValue::from("ATTACHED"), "{name}：{p:?}");
                assert_eq!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
                fx.extend(h.advance(Duration::from_secs(260)));
                assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "{name}：零 TX");
            } else {
                feed_rx(&mut h, b"\r\nStarting kernel ...\r\n\r\nroot@prplOS:/# ");
                let c = h.rpc(close_req(&id)).unwrap();
                assert_eq!(b(&c, "ok"), Some(true), "{name}：{c:?}");
                let mut fx = Vec::new();
                for _ in 0..5 {
                    fx.extend(h.advance(Duration::from_secs(1)));
                    if has_start_login(&fx) {
                        break;
                    }
                }
                let p = h.public();
                assert!(
                    has_start_login(&fx),
                    "{name}：lease 結束後恢復 READY 再確認：{p:?}"
                );
                assert_ne!(
                    p["ready_reconfirm_failed"],
                    PyValue::Bool(true),
                    "{name}：不以 READY_UNCONFIRMED 收場：{p:?}"
                );
            }
        },
    );
}

#[derive(Clone, Copy)]
enum Console {
    Tcp,
    Pty,
}

/// V053-f8730cc-4（R8）：同步 reboot 的 RECOVERING 被動等待段，human console 仍是 raw owner。human 使用中（剛有輸入）→ busy，
/// raw owner 不變；human 閒置 → stash＋suspend、回 `soft_preempted:true`，close 後 raw owner 還原為該 human。PTY 兩格起點
/// 即綠（守護格）；TCP 兩格在起點紅：RECOVERING 的 tick 把 TCP 鏡像 lease 丟掉，agent 直接覆蓋 raw owner、close 後歸零。
/// 改壞 `tcp_mirror_guard_allows_new`（拿掉 RECOVERING 的 reboot 恢復）即紅 TCP 兩格。
#[test]
fn i325_r8_human_priority_in_recovering_tcp_and_pty() {
    let mut cells = Vec::new();
    for (cn, console) in [("TCP", Console::Tcp), ("PTY", Console::Pty)] {
        for (an, active) in [("human 使用中", true), ("human 閒置", false)] {
            cells.push((format!("{cn}／{an}"), (console, active)));
        }
    }
    each_cell(cells, |name, (console, active)| {
        let mut h = CoreHarness::new(PRPL);
        h.to_ready();
        let cid = "c1";
        match console {
            Console::Tcp => {
                h.connect_stream_console(cid, ConsoleTransportKind::TcpTelnet);
            }
            Console::Pty => {
                h.attach_pty_console(cid, true);
            }
        }
        let owner = format!("human:{cid}");
        let raw_owner =
            |h: &CoreHarness| h.core.human_console().ownership.interactive_owner.clone();
        assert_eq!(
            raw_owner(&h).as_deref(),
            Some(owner.as_str()),
            "{name}：前置"
        );
        sync_reboot(&mut h);
        assert_eq!(
            raw_owner(&h).as_deref(),
            Some(owner.as_str()),
            "{name}：前置：reboot 之後 raw owner 還原為 human"
        );
        if active {
            h.input(cid, b"x");
        } else {
            h.advance(Duration::from_secs(61));
        }
        feed_rx(&mut h, BANNER);
        let r = open(&mut h, "agent", 120.0, true);
        if active {
            assert_eq!(b(&r, "ok"), Some(false), "{name}：{r:?}");
            assert!(
                matches!(
                    s(&r, "error_code").as_deref(),
                    Some("SESSION_INTERACTIVE_BUSY" | "SESSION_BUSY")
                ),
                "{name}：{r:?}"
            );
            assert!(
                h.core.active_lease().is_none_or(|l| l.is_human()),
                "{name}：不得開 agent lease"
            );
            assert_eq!(
                raw_owner(&h).as_deref(),
                Some(owner.as_str()),
                "{name}：raw owner 不變"
            );
        } else {
            let id = assert_boot_interrupt_lease(&h, &r, name);
            assert_eq!(
                b(&r, "soft_preempted"),
                Some(true),
                "{name}：與 READY 分支的 soft preempt 同一回應欄位：{r:?}"
            );
            let c = h.rpc(close_req(&id)).unwrap();
            assert_eq!(b(&c, "ok"), Some(true), "{name}：{c:?}");
            assert_eq!(
                raw_owner(&h).as_deref(),
                Some(owner.as_str()),
                "{name}：close 後 raw owner 還原為 human"
            );
        }
    });
}

#[derive(Clone, Copy)]
enum Ending {
    Close,
    /// `LeaseExpiry` timer 精準到期（只投遞 timer，不跑 tick）。
    ExpiryTimer,
    /// lease 仍作用中就 `session recover`（DF-20 使 lease 失效）。
    RecoverWhileOpen,
}

/// V053-f8730cc-5（R7、BC-37 L5）：板子停在 `=> ` 時 lease 以 close 或精準到期結束——結束的同一個事件內就零 TX 收斂為
/// ATTACHED＋BOOTLOADER_STUCK，不等下一個 tick；緊接著的 `session recover` 回 BOOTLOADER_STUCK、零 TX（不把救援鍵送進
/// U-Boot）。READY 的三格另測 lease 仍作用中就 `session recover`：DF-20 使 lease 失效後同樣先收斂、零 TX。改壞 dispatch
/// 結尾的 `resume_after_boot_lease` 即紅 close 與到期格；改壞 recover 的 ReadyKeys 分支（不先收斂）即紅「lease 作用中」格。
#[test]
fn i325_r7_lease_end_converges_within_same_event() {
    let mut cells = Vec::new();
    for (bn, boot) in boot_cells() {
        let mut endings = vec![
            ("close", Ending::Close),
            ("timer 到期", Ending::ExpiryTimer),
        ];
        if !matches!(boot, Boot::Recovering) {
            endings.push(("lease 作用中 recover", Ending::RecoverWhileOpen));
        }
        for (en, ending) in endings {
            cells.push((format!("{bn}／{en}"), (boot, ending)));
        }
    }
    each_cell(cells, |name, (boot, ending)| {
        let mut h = boot_state(boot);
        let r = open(&mut h, "agent", 30.0, true);
        let id = s(&r, "interactive_id").expect("interactive_id");
        feed_rx(&mut h, BANNER);
        feed_rx(&mut h, COUNTDOWN);
        feed_rx(&mut h, UBOOT_PROMPT);
        match ending {
            Ending::Close => {
                let c = h.rpc(close_req(&id)).unwrap();
                assert_eq!(b(&c, "ok"), Some(true), "{name}：{c:?}");
            }
            Ending::ExpiryTimer => {
                let lease = h.core.active_lease().expect("lease 已開").clone();
                let deadline = lease.deadline();
                let now = h.clock.mono_ns();
                h.clock
                    .advance(Duration::from_nanos(deadline.saturating_sub(now) + 1));
                h.feed(ControlEvent::Timer(TimerEvent::LeaseExpiry {
                    lease_id: lease.interactive_id.clone(),
                    deadline,
                }));
                assert!(h.core.active_lease().is_none(), "{name}：timer 收回 lease");
            }
            Ending::RecoverWhileOpen => {}
        }
        if !matches!(ending, Ending::RecoverWhileOpen) {
            let p = h.public();
            assert_eq!(
                p["state"],
                PyValue::from("ATTACHED"),
                "{name}：lease 結束的同一個事件內收斂：{p:?}"
            );
            assert_eq!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
        }
        let (reply, fx) = h.rpc_deferred(SessionRequest::Recover {
            timeout_s: 2.0,
            force: false,
        });
        assert!(
            !has_start_op(&fx) && !has_start_login(&fx),
            "{name}：recover 零 TX：{:?}",
            daemon_tx(&fx)
        );
        let reply = reply
            .try_recv()
            .expect("recover 同步回覆")
            .expect("recover 不得丟例外");
        // ATTACHED 重探出口的 REPROBE 回應（同 i326 T13）：`recovered:false`、`last_error=BOOTLOADER_STUCK`。
        assert_eq!(b(&reply, "recovered"), Some(false), "{name}：{reply:?}");
        assert_eq!(
            s(&reply, "last_error").as_deref(),
            Some(STUCK),
            "{name}：{reply:?}"
        );
        if matches!(ending, Ending::RecoverWhileOpen) {
            let st = h.rpc(status_req(&id, 64)).unwrap();
            assert_eq!(
                s(&st, "error_code").as_deref(),
                Some("INTERACTIVE_NOT_FOUND"),
                "{name}：受理的 recover 使 lease 失效（DF-20）：{st:?}"
            );
        }
        let fx = h.advance(Duration::from_secs(260));
        assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "{name}：之後零 TX");
    });
}

/// V053-f8730cc-2（R3、審查第 3 項）：同 [`i325_r7_lease_end_with_send_in_flight_converges_after_op_finished`]，但 lease
/// 已開超過 quiet 窗（180 秒），lease 結束時 quiet 已結束——在途的 op 結束之前，reboot 恢復（RECOVERING）與 READY 再確認
/// 都不得起 login run（不送空 Enter 進 U-Boot，也不與在途的 op 並行）；op 結束當下零 TX 收斂。改壞 `reboot_recovery_tick`
/// 的判斷（只看 lease 是否作用中、不看結束後是否已重新評估）即紅 RECOVERING 兩格。
#[test]
fn i325_r7_send_in_flight_after_quiet_ended_no_recovery_tx() {
    let mut cells = Vec::new();
    for (bn, boot) in [
        ("READY 只有 pending", Boot::PendingOnly),
        ("RECOVERING 被動等待段", Boot::Recovering),
    ] {
        for (en, end) in [("close", End::Close), ("到期", End::Expire)] {
            cells.push((format!("{bn}／{en}"), (boot, end)));
        }
    }
    each_cell(cells, |name, (boot, end)| {
        let mut h = boot_state(boot);
        let r = open(&mut h, "agent", 30.0, true);
        let id = s(&r, "interactive_id").expect("interactive_id");
        feed_rx(&mut h, BANNER);
        feed_rx(&mut h, COUNTDOWN);
        feed_rx(&mut h, UBOOT_PROMPT);
        let mut fx = Vec::new();
        for sec in 1..=185u32 {
            fx.extend(h.advance(Duration::from_secs(1)));
            if sec % 20 == 0 {
                assert!(lease_alive(&mut h, &id), "{name}：第 {sec} 秒 lease 仍有效");
            }
        }
        assert!(
            h.public()["boot_quiet_remaining_s"].is_null(),
            "{name}：前置：quiet 已結束"
        );
        let grant = send_grant(&mut h, &id, "printenv\r");
        match end {
            End::Close => {
                let c = h.rpc(close_req(&id)).unwrap();
                assert_eq!(b(&c, "ok"), Some(true), "{name}：{c:?}");
                fx.extend(h.advance(Duration::from_secs(3)));
            }
            End::Expire => {
                fx.extend(h.advance(Duration::from_secs(32)));
                assert!(h.core.active_lease().is_none(), "{name}：lease 已到期收回");
            }
        }
        assert_eq!(
            daemon_tx(&fx),
            Vec::<String>::new(),
            "{name}：lease 期間與 op 在途期間零 TX"
        );
        let epoch = h.epoch();
        let mut after = h.feed(ControlEvent::OpFinished {
            op_id: grant.op_id,
            epoch,
            outcome: OpOutcome::Sent { bytes: 9 },
            after_rx_seq: None,
        });
        let p = h.public();
        assert_eq!(
            p["state"],
            PyValue::from("ATTACHED"),
            "{name}：op 結束當下收斂：{p:?}"
        );
        assert_eq!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
        after.extend(h.advance(Duration::from_secs(260)));
        assert_eq!(
            daemon_tx(&after),
            Vec::<String>::new(),
            "{name}：收斂後零 TX"
        );
    });
}

/// V053-f8730cc-3（R7）：READY 再確認在 lease 開之前就以期限結束（quiet 因第二個 banner 仍有效，所以仍算開機週期），
/// lease 期間板子停在 `=> `——lease 作用中不收斂（不在 agent 操作 bootloader 時改判 ATTACHED＋BOOTLOADER_STUCK），lease
/// 結束後才依 U5 零 TX 收斂。改壞 `converge_failed_reconfirm_at_bootloader` 的 lease 判斷即紅。
#[test]
fn i325_r7_failed_reconfirm_does_not_converge_during_lease() {
    let mut h = async_rebooted();
    feed_rx(&mut h, BANNER);
    let mut fx = h.advance(Duration::from_secs(170));
    // 第二個 banner：quiet 重臂（延到 350 秒），READY 再確認的期限不延長（#162，仍是 300 秒）。
    feed_rx(&mut h, BANNER);
    feed_rx(&mut h, COUNTDOWN);
    fx.extend(h.advance(Duration::from_secs(131)));
    let p = h.public();
    assert_eq!(
        p["ready_reconfirm_failed"],
        PyValue::Bool(true),
        "前置：再確認已以期限結束：{p:?}"
    );
    assert!(
        !p["boot_quiet_remaining_s"].is_null(),
        "前置：quiet 仍有效：{p:?}"
    );
    assert_eq!(p["state"], PyValue::from("READY"), "前置：{p:?}");
    let r = open(&mut h, "agent", 120.0, true);
    let id = assert_boot_interrupt_lease(&h, &r, "再確認已失敗、quiet 仍有效");
    let grant = send_grant(&mut h, &id, " ");
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch,
        outcome: OpOutcome::Sent { bytes: 1 },
        after_rx_seq: None,
    });
    feed_rx(&mut h, UBOOT_PROMPT);
    for _ in 0..5 {
        fx.extend(h.advance(Duration::from_secs(1)));
    }
    let p = h.public();
    assert_eq!(
        p["state"],
        PyValue::from("READY"),
        "lease 作用中不收斂：{p:?}"
    );
    assert!(lease_alive(&mut h, &id), "lease 仍有效");
    h.rpc(close_req(&id)).unwrap();
    fx.extend(h.advance(Duration::from_secs(1)));
    let p = h.public();
    assert_eq!(
        p["state"],
        PyValue::from("ATTACHED"),
        "lease 結束後收斂：{p:?}"
    );
    assert_eq!(p["last_error"], PyValue::from(STUCK), "{p:?}");
    fx.extend(h.advance(Duration::from_secs(260)));
    assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "daemon 零 TX");
}

/// READY 再確認在 lease 開之前就以期限結束、lease 開到 quiet 也結束，板子停在 `=> `：READY、`ready_reconfirm_failed`、
/// 沒有 pending 也沒有 quiet。回傳仍作用中的 lease。
fn failed_reconfirm_lease_after_quiet() -> (CoreHarness, String) {
    let mut h = async_rebooted();
    feed_rx(&mut h, BANNER);
    h.advance(Duration::from_secs(170));
    feed_rx(&mut h, BANNER);
    feed_rx(&mut h, COUNTDOWN);
    h.advance(Duration::from_secs(131));
    let r = open(&mut h, "agent", 120.0, true);
    let id = assert_boot_interrupt_lease(&h, &r, "再確認已失敗、quiet 仍有效");
    feed_rx(&mut h, UBOOT_PROMPT);
    for _ in 0..4 {
        h.advance(Duration::from_secs(30));
        assert!(lease_alive(&mut h, &id), "前置：lease 續約");
    }
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("READY"), "前置：{p:?}");
    assert_eq!(
        p["ready_reconfirm_failed"],
        PyValue::Bool(true),
        "前置：{p:?}"
    );
    assert!(
        p["boot_quiet_remaining_s"].is_null(),
        "前置：quiet 已結束：{p:?}"
    );
    (h, id)
}

/// 不帶 `--force` 的 `session recover`：零 TX、同步回 `recovered:false`＋BOOTLOADER_STUCK，session 已收斂，之後 260 秒零 TX。
fn assert_recover_stuck_zero_tx(h: &mut CoreHarness, name: &str) {
    let (reply, fx) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(
        daemon_tx(&fx),
        Vec::<String>::new(),
        "{name}：recover 不得把救援鍵送進 bootloader"
    );
    let reply = reply
        .try_recv()
        .expect("recover 同步回覆")
        .expect("recover 不得丟例外");
    assert_eq!(b(&reply, "recovered"), Some(false), "{name}：{reply:?}");
    assert_eq!(
        s(&reply, "last_error").as_deref(),
        Some(STUCK),
        "{name}：{reply:?}"
    );
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"), "{name}：{p:?}");
    let fx = h.advance(Duration::from_secs(260));
    assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "{name}：之後零 TX");
}

/// V053-5ed3fed-1（R7、BC-37 U5）：READY 再確認已先以失敗結束（沒有 pending）時，lease 結束的同一個事件內同樣零 TX 收斂；
/// 緊接著或 lease 仍作用中的 `session recover` 不送救援鍵。改壞 `resume_after_boot_lease`（只看 pending、不看 failed）即紅。
#[test]
fn i325_r7_failed_reconfirm_lease_end_converges_within_same_event() {
    each_cell(
        [
            ("close".to_string(), Ending::Close),
            ("timer 到期".to_string(), Ending::ExpiryTimer),
            (
                "lease 作用中 recover".to_string(),
                Ending::RecoverWhileOpen,
            ),
        ],
        |name, ending| {
            let (mut h, id) = failed_reconfirm_lease_after_quiet();
            let ended = !matches!(ending, Ending::RecoverWhileOpen);
            match ending {
                Ending::Close => {
                    h.rpc(close_req(&id)).unwrap();
                }
                Ending::ExpiryTimer => {
                    let lease = h.core.active_lease().expect("lease 已開").clone();
                    let deadline = lease.deadline();
                    let now = h.clock.mono_ns();
                    h.clock
                        .advance(Duration::from_nanos(deadline.saturating_sub(now) + 1));
                    h.feed(ControlEvent::Timer(TimerEvent::LeaseExpiry {
                        lease_id: lease.interactive_id.clone(),
                        deadline,
                    }));
                }
                Ending::RecoverWhileOpen => {}
            }
            if ended {
                let p = h.public();
                assert_eq!(
                    p["state"],
                    PyValue::from("ATTACHED"),
                    "{name}：同一個事件內收斂：{p:?}"
                );
                assert_eq!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
            }
            assert_recover_stuck_zero_tx(&mut h, name);
        },
    );
}

/// V053-5ed3fed-2（BC-37 L5）：lease 作用中、`interactive_send` 仍在途、尾行是 `=> ` 時 `session recover`——lease 依 DF-20
/// 失效，不等在途的 op 結束就收斂，零 TX。改壞 recover 的 ReadyKeys 分支（op 在途時照送救援鍵）即紅。
#[test]
fn i325_r7_recover_with_send_in_flight_at_bootloader_zero_tx() {
    each_cell(
        [
            ("開機證據等待中".to_string(), Boot::EvidenceWait),
            ("quiet armed".to_string(), Boot::QuietArmed),
            (
                "只有 ready_reconfirm_pending".to_string(),
                Boot::PendingOnly,
            ),
        ],
        |name, boot| {
            let mut h = boot_state(boot);
            let r = open(&mut h, "agent", 30.0, true);
            let id = s(&r, "interactive_id").expect("interactive_id");
            feed_rx(&mut h, BANNER);
            feed_rx(&mut h, COUNTDOWN);
            feed_rx(&mut h, UBOOT_PROMPT);
            let grant = send_grant(&mut h, &id, "x");
            let epoch = h.epoch();
            assert_recover_stuck_zero_tx(&mut h, name);
            let fx = h.feed(ControlEvent::OpFinished {
                op_id: grant.op_id,
                epoch,
                outcome: OpOutcome::Sent { bytes: 1 },
                after_rx_seq: None,
            });
            assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "{name}：op 結束零 TX");
            assert_eq!(
                h.public()["last_error"],
                PyValue::from(STUCK),
                "{name}：維持鎖定"
            );
        },
    );
}

/// R12：RECOVERING 的 reboot 恢復在送出第一個 probe 之前，尾行是 bootloader 尾行 → 零 TX 收斂。U-Boot 收到空 Enter 會重跑
/// 上一個命令（例如 `sf erase`），不能靠 probe 的回應才發現。三格：lease 關閉之後 `=> ` 才到（同一秒內、下一個 tick 之後），
/// 以及沒有開過 lease、由 human 停在 U-Boot。改壞 `reboot_recovery_tick` 的送出前檢查即紅。
#[test]
fn i325_r12_reboot_recovery_checks_bootloader_tail_before_first_probe() {
    each_cell(
        [
            ("close 後同一秒內才到".to_string(), Some(0)),
            ("close 後過一個 tick 才到".to_string(), Some(1)),
            ("沒有開過 lease".to_string(), None),
        ],
        |name, after_close: Option<u64>| {
            let mut h = sync_rebooted();
            let mut fx = Vec::new();
            let lease = after_close.map(|_| {
                let r = open(&mut h, "agent", 500.0, true);
                assert_boot_interrupt_lease(&h, &r, name)
            });
            feed_rx(&mut h, BANNER);
            feed_rx(&mut h, COUNTDOWN);
            if let Some(id) = &lease {
                feed_rx(&mut h, b"\x08\x08\x08 0 \r\n=> sf erase 0 +0x2000000\r\n");
                h.rpc(close_req(id)).unwrap();
                fx.extend(h.advance(Duration::from_secs(after_close.unwrap_or(0))));
                feed_rx(&mut h, b"SF: 33554432 bytes @ 0x0 Erased: OK\r\n=> ");
            } else {
                feed_rx(&mut h, UBOOT_PROMPT);
            }
            fx.extend(h.advance(Duration::from_secs(400)));
            assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "{name}：零 TX");
            let p = h.public();
            assert_eq!(p["state"], PyValue::from("ATTACHED"), "{name}：{p:?}");
            assert_eq!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
        },
    );
}

/// console unlock 的 profile（出貨 smart4R 的形狀），秘鑰已設定。
const UNLOCK: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    console_unlock_env: SW_T_UNLOCK\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, act_no: 1, alias: c+1, device_by_id: /s/by-id/usb-A}\n";

/// 直接操作 U-Boot 的 passthrough（出貨 uboot-template 的形狀，prompt 就是 `=> `），已 READY。
fn passthrough_uboot_ready() -> CoreHarness {
    let mut h = CoreHarness::new(UBOOT_PASSTHROUGH_PROFILE);
    h.to_attached(None);
    h.advance(Duration::from_secs(31));
    assert_eq!(h.core.state(), SessionState::Ready, "前置：passthrough READY");
    h
}

/// R12 的不變部分（V053-9f73750-1）：console unlock（秘鑰已設定，走 EnsureReady）與 passthrough 的 reboot 恢復不看
/// bootloader 尾行，照舊起登入 run、留在 RECOVERING。改壞 `reboot_recovery_tick` 的排除條件即紅。
#[test]
fn i325_r12_console_unlock_and_passthrough_recovery_unchanged() {
    each_cell(
        [
            ("console unlock".to_string(), true),
            ("passthrough".to_string(), false),
        ],
        |name, unlock| {
            let (mut h, screen): (CoreHarness, &[u8]) = if unlock {
                let mut h = CoreHarness::new(UNLOCK);
                h.set_env("SW_T_UNLOCK", "k");
                h.to_ready();
                (h, b"\r\nCFE version 1.0\r\nCFE> ")
            } else {
                (passthrough_uboot_ready(), b"\r\nU-Boot 2024.04 (Nov 19 2026)\r\n=> ")
            };
            let mut req = agent_submit("reset");
            req.expect_reboot = true;
            let (response, fx) = h.rpc_full(SessionRequest::Submit(req));
            response.expect("reboot 命令受理");
            let grant = fx
                .iter()
                .find_map(|e| match e {
                    Effect::StartOp { grant, .. } => Some(grant.clone()),
                    _ => None,
                })
                .expect("reboot 命令起跑");
            let epoch = h.epoch();
            h.feed(ControlEvent::UartTxCompleted {
                epoch,
                op_id: grant.op_id,
                confirmed_bytes: 6,
                unknown: false,
            });
            feed_rx(&mut h, screen);
            let mut fx = h.feed(ControlEvent::OpFinished {
                op_id: grant.op_id,
                epoch,
                outcome: OpOutcome::RebootExpected,
                after_rx_seq: None,
            });
            fx.extend(h.advance(Duration::from_secs(1)));
            assert!(
                has_start_login(&fx),
                "{name}：照舊起登入 run：{:?}",
                h.public()
            );
            let p = h.public();
            assert_eq!(p["state"], PyValue::from("RECOVERING"), "{name}：{p:?}");
            assert_ne!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
        },
    );
}

/// V053-9f73750-2（BC-37 U8）：passthrough 的 `=> ` 是正常 prompt——`interactive_send` 在途時的 `session recover` 照舊送
/// READY 救援鍵，與沒有 op 在途時相同，不鎖定。改壞 recover 的 ReadyKeys 分支（不排除 passthrough）即紅。
#[test]
fn i325_r7_passthrough_recover_with_send_in_flight_unchanged() {
    each_cell(
        [("沒有在途".to_string(), false), ("在途".to_string(), true)],
        |name, in_flight| {
            let mut h = passthrough_uboot_ready();
            async_reboot_of(&mut h, "reset", true);
            let r = open(&mut h, "agent", 30.0, true);
            assert_eq!(b(&r, "boot_interrupt"), Some(true), "前置：{r:?}");
            let id = s(&r, "interactive_id").expect("interactive_id");
            feed_rx(&mut h, b"\r\n=> ");
            if in_flight {
                send_grant(&mut h, &id, "x");
            }
            let (_reply, fx) = h.rpc_deferred(SessionRequest::Recover {
                timeout_s: 2.0,
                force: false,
            });
            assert!(has_start_op(&fx), "{name}：照舊送救援鍵");
            let p = h.public();
            assert_eq!(p["state"], PyValue::from("READY"), "{name}：{p:?}");
            assert_ne!(p["last_error"], PyValue::from(STUCK), "{name}：{p:?}");
        },
    );
}

/// V053-9f73750-2：板子停在 `=> `、`interactive_send` 在途時排隊的可信 human 命令，session 由 READY 收斂為 ATTACHED 時比照
/// 其他 READY → ATTACHED 沖刷（`FLUSHED_BY_RECOVERY`），不得送進 U-Boot，也不得留在 `accepted`。兩個出口：lease 作用中
/// `session recover`；lease 關閉後在途的 op 結束（評估先於佇列起跑）。改壞 `converge_bootloader_stuck` 的沖刷，或
/// `op_finished` 先起跑佇列再評估，即紅。
#[test]
fn i325_r7_queued_human_command_flushed_not_typed_into_bootloader() {
    each_cell(
        [
            ("recover".to_string(), true),
            ("close 後 op 結束".to_string(), false),
        ],
        |name, recover| {
            let mut h = async_rebooted();
            let r = open(&mut h, "agent", 30.0, true);
            let id = s(&r, "interactive_id").expect("interactive_id");
            feed_rx(&mut h, BANNER);
            feed_rx(&mut h, COUNTDOWN);
            feed_rx(&mut h, UBOOT_PROMPT);
            let grant = send_grant(&mut h, &id, " ");
            let mut req = agent_submit("echo hi");
            req.source = "human:cli".into();
            req.trusted_human = true;
            let (response, fx) = h.rpc_full(SessionRequest::Submit(req));
            let cmd = s(&response.expect("human 命令受理"), "cmd_id").expect("cmd_id");
            assert!(!has_start_op(&fx), "前置：op 在途，命令排隊");
            let mut fx = Vec::new();
            if recover {
                let (_reply, more) = h.rpc_deferred(SessionRequest::Recover {
                    timeout_s: 2.0,
                    force: false,
                });
                fx.extend(more);
            } else {
                h.rpc(close_req(&id)).unwrap();
            }
            let epoch = h.epoch();
            fx.extend(h.feed(ControlEvent::OpFinished {
                op_id: grant.op_id,
                epoch,
                outcome: OpOutcome::Sent { bytes: 1 },
                after_rx_seq: None,
            }));
            fx.extend(h.advance(Duration::from_secs(260)));
            assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "{name}：零 TX");
            assert_eq!(
                h.public()["last_error"],
                PyValue::from(STUCK),
                "{name}：收斂"
            );
            let record = h.reg.get(&cmd).expect("命令紀錄");
            assert_eq!(
                s(&record, "error_code").as_deref(),
                Some("FLUSHED_BY_RECOVERY"),
                "{name}：排隊的命令已沖刷：{record:?}"
            );
        },
    );
}

/// 可信 human 命令（bare `human` 經 service 正規化後的形狀）；回傳 cmd_id 與效果。
fn human_command(h: &mut CoreHarness, cmd: &str) -> (String, Vec<Effect>) {
    let mut req = agent_submit(cmd);
    req.source = "human:cli".into();
    req.trusted_human = true;
    let (response, fx) = h.rpc_full(SessionRequest::Submit(req));
    let id = s(&response.expect("human 命令受理"), "cmd_id").expect("cmd_id");
    (id, fx)
}

fn error_code_of(h: &CoreHarness, cmd: &str) -> Option<String> {
    s(&h.reg.get(cmd).expect("命令紀錄"), "error_code")
}

fn start_op_id(fx: &[Effect]) -> sw_core::tx_writer::OpId {
    fx.iter()
        .find_map(|e| match e {
            Effect::StartOp { grant, .. } => Some(grant.op_id),
            _ => None,
        })
        .expect("StartOp")
}

/// V053-258d873-1（R7）：lease 失效後照舊送出的 READY recover 結束時，板子已停在 `=> `——佇列起跑之前先評估，零 TX 收斂，
/// 排隊的 human 命令沖刷。改壞 `start_next` 開頭的評估即紅。
#[test]
fn i325_r7_recover_end_evaluates_before_starting_queue() {
    let mut h = async_rebooted();
    let r = open(&mut h, "agent", 30.0, true);
    let id = s(&r, "interactive_id").expect("interactive_id");
    feed_rx(&mut h, BANNER);
    feed_rx(&mut h, COUNTDOWN);
    let grant = send_grant(&mut h, &id, " ");
    // 還沒看到 `=> `：recover 照舊送救援鍵（side op），lease 依 DF-20 失效。
    let (_reply, fx) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    let recover = start_op_id(&fx);
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch,
        outcome: OpOutcome::Sent { bytes: 1 },
        after_rx_seq: None,
    });
    feed_rx(&mut h, UBOOT_PROMPT);
    let (cmd, fx) = human_command(&mut h, "echo hi");
    assert!(!has_start_op(&fx), "前置：recover 在途，命令排隊");
    let mut fx = h.feed(ControlEvent::OpFinished {
        op_id: recover,
        epoch,
        outcome: OpOutcome::CommandResult(pydict! {
            "ok" => false,
            "error_code" => "FLUSHED_BY_RECOVERY",
        }),
        after_rx_seq: None,
    });
    fx.extend(h.advance(Duration::from_secs(260)));
    assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "零 TX");
    assert_eq!(h.public()["last_error"], PyValue::from(STUCK));
    assert_eq!(error_code_of(&h, &cmd).as_deref(), Some("FLUSHED_BY_RECOVERY"));
}

/// V053-e8ed05a-1（R7）：lease 已過期、收回它的 Tick 還沒到（續約後 `LeaseExpiry` timer 不重排，視窗最長約 1 秒）時送達的
/// 可信 human 命令——出列之前先結束過期的 lease 並評估，板子停在 `=> ` 就沖刷，不送進 U-Boot。改壞 `start_next` 開頭的到期
/// 檢查即紅。
#[test]
fn i325_r7_expired_lease_evaluated_before_dequeue() {
    let mut h = async_rebooted();
    let r = open(&mut h, "agent", 30.0, true);
    let id = s(&r, "interactive_id").expect("interactive_id");
    feed_rx(&mut h, BANNER);
    feed_rx(&mut h, COUNTDOWN);
    let grant = send_grant(&mut h, &id, " ");
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch,
        outcome: OpOutcome::Sent { bytes: 1 },
        after_rx_seq: None,
    });
    feed_rx(&mut h, UBOOT_PROMPT);
    let deadline = h.core.active_lease().expect("lease 已開").deadline();
    let now = h.clock.mono_ns();
    h.clock
        .advance(Duration::from_nanos(deadline.saturating_sub(now) + 1));
    assert!(h.core.active_lease().is_some(), "前置：過期但還沒收回");
    let (cmd, mut fx) = human_command(&mut h, "echo hi");
    fx.extend(h.advance(Duration::from_secs(260)));
    assert_eq!(daemon_tx(&fx), Vec::<String>::new(), "零 TX");
    assert_eq!(h.public()["last_error"], PyValue::from(STUCK));
    assert_eq!(error_code_of(&h, &cmd).as_deref(), Some("FLUSHED_BY_RECOVERY"));
}

/// V053-258d873-2（BC-37 U5）：READY 再確認發現板子停在 `=> ` 而收斂時，排隊的 human 命令沖刷，之後板子開到 Linux 回 READY
/// 也不得重放；正在跑的命令不受影響。改壞 `converge_bootloader_stuck` 的沖刷（只看收斂前是不是 READY）即紅。
#[test]
fn i325_r7_reconfirm_stuck_flushes_queue_and_never_replays() {
    let mut h = async_rebooted();
    let mut run = None;
    for _ in 0..90 {
        let fx = h.advance(Duration::from_secs(1));
        run = start_login_of(&fx);
        if run.is_some() {
            break;
        }
    }
    let (epoch, fsm_gen) = run.expect("前置：READY 再確認起跑");
    let (running, fx) = human_command(&mut h, "echo 1");
    let running_op = start_op_id(&fx);
    let (queued, fx) = human_command(&mut h, "echo 2");
    assert!(!has_start_op(&fx), "前置：第二筆排隊");
    feed_rx(&mut h, b"\r\n=> ");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::NotReady(STUCK.into()),
        after_rx_seq: None,
    });
    assert_eq!(h.public()["last_error"], PyValue::from(STUCK), "前置：收斂");
    assert_eq!(error_code_of(&h, &queued).as_deref(), Some("FLUSHED_BY_RECOVERY"));
    assert_eq!(error_code_of(&h, &running), None, "正在跑的命令不受影響");
    h.feed(ControlEvent::OpFinished {
        op_id: running_op,
        epoch,
        outcome: OpOutcome::CommandResult(pydict! {
            "ok" => true,
            "execution_mode" => "line",
            "stdout" => "",
            "partial" => false,
        }),
        after_rx_seq: None,
    });
    // 板子開到 Linux：解除鎖定、確認成功回 READY，不得送出舊命令。
    let mut fx = feed_rx(&mut h, b"boot\r\nStarting kernel ...\r\nroot@prplOS:/# ");
    let mut run = start_login_of(&fx);
    for _ in 0..30 {
        if run.is_some() {
            break;
        }
        let more = h.advance(Duration::from_secs(1));
        run = start_login_of(&more);
        fx.extend(more);
    }
    let (epoch, fsm_gen) = run.expect("解除後重新確認");
    fx.extend(h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    }));
    assert_eq!(h.core.state(), SessionState::Ready);
    assert!(!has_start_op(&fx), "回 READY 後不得重放舊命令");
}

/// R3、R7：passthrough 的同步 reboot 恢復期間開的 lease 超過恢復期限——lease 結束時期限重新起算，下一個 tick 照常起登入，
/// 不直接以逾時結束。改壞 `evaluate_boot_lease_end`（passthrough 在重設期限之前就返回）即紅。
#[test]
fn i325_r7_passthrough_recovery_deadline_restarts_after_lease() {
    let mut h = passthrough_uboot_ready();
    let mut req = agent_submit("reset");
    req.expect_reboot = true;
    let (response, fx) = h.rpc_full(SessionRequest::Submit(req));
    response.expect("重開機命令受理");
    let op_id = start_op_id(&fx);
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id,
        confirmed_bytes: 6,
        unknown: false,
    });
    let fx = h.feed(ControlEvent::OpFinished {
        op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    // passthrough 沒有 quiet 的被動等待段：第一次登入 run 失敗後，重試之前開 lease。
    if let Some((epoch, fsm_gen)) = start_login_of(&fx) {
        h.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen,
            result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
            after_rx_seq: None,
        });
    }
    assert_eq!(h.core.state(), SessionState::Recovering, "前置");
    let r = open(&mut h, "agent", 120.0, true);
    let id = assert_boot_interrupt_lease(&h, &r, "passthrough RECOVERING");
    feed_rx(&mut h, b"\r\nU-Boot 2024.04 (Nov 19 2026)\r\n=> ");
    for _ in 0..20 {
        h.advance(Duration::from_secs(30));
        assert!(lease_alive(&mut h, &id), "前置：lease 續約");
    }
    let (closed, mut fx) = h.rpc_full(close_req(&id));
    closed.expect("關閉 lease");
    fx.extend(h.advance(Duration::from_secs(2)));
    let p = h.public();
    assert!(has_start_login(&fx), "照常起登入 run：{p:?}");
    assert_eq!(p["state"], PyValue::from("RECOVERING"), "{p:?}");
}

/// `session recover --force` 的觀察：(StartOp, StartLogin, 同步回覆, state)。
fn force_recover_observation(h: &mut CoreHarness) -> (bool, bool, bool, String) {
    let (reply, fx) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 2.0,
        force: true,
    });
    let sync = reply.try_recv().is_ok();
    let state = s(&h.public(), "state").unwrap_or_default();
    (has_start_op(&fx), has_start_login(&fx), sync, state)
}

/// R7、BC-37 L5（recover --force 不變）：READY 開機週期內 lease 作用中、板子停在 `=> ` 時 `session recover --force`——
/// DF-20 使 lease 失效、收斂為 ATTACHED＋BOOTLOADER_STUCK 之後，與 ATTACHED 鎖定中直接 `session recover --force` 走同一個
/// Force 出口（不送 READY 救援鍵、不同步回 REPROBE、進入 clear）。基準取自同一份測試台的 ATTACHED 鎖定狀態，不寫死 Force
/// 出口的細節。改壞 recover 的 ReadyKeys 分支（`--force` 改走重探出口，或不先收斂、照送救援鍵）即紅。
#[test]
fn i325_r7_force_recover_while_lease_open_matches_attached_force() {
    let baseline = force_recover_observation(&mut attached_locked());
    assert!(
        !baseline.0 && !baseline.1,
        "前置：ATTACHED 的 Force 出口不送救援鍵：{baseline:?}"
    );
    let cells = boot_cells()
        .into_iter()
        .filter(|(_, boot)| !matches!(boot, Boot::Recovering));
    each_cell(cells, |name, boot| {
        let mut h = boot_state(boot);
        let r = open(&mut h, "agent", 30.0, true);
        let id = s(&r, "interactive_id").expect("interactive_id");
        feed_rx(&mut h, BANNER);
        feed_rx(&mut h, COUNTDOWN);
        feed_rx(&mut h, UBOOT_PROMPT);
        let got = force_recover_observation(&mut h);
        assert_eq!(got, baseline, "{name}：與 ATTACHED 的 recover --force 相同");
        let st = h.rpc(status_req(&id, 64)).unwrap();
        assert_eq!(
            s(&st, "error_code").as_deref(),
            Some("INTERACTIVE_NOT_FOUND"),
            "{name}：受理的 recover 使 lease 失效（DF-20）：{st:?}"
        );
    });
}
