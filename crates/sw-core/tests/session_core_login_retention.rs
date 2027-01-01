//! BC-20：初次登入失敗保留 bridge 與 probe／human 仲裁。
#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::{ControlEvent, DetachReason};
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_core::tx_writer::{Fence, OpId, TxClass, TxPermit};
use sw_pal::traits::Clock;
use sw_proto::pyjson::PyValue;

fn start_login(effects: &[Effect]) -> Option<(u64, u64)> {
    effects.iter().find_map(|effect| match effect {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

fn initial_attach() -> (CoreHarness, u64, u64) {
    let mut harness = CoreHarness::new(SHELL_PROFILE);
    harness.attach_device();
    let effects = harness.bridge_ok();
    let (epoch, fsm_gen) = start_login(&effects).expect("初次開橋應開始 readiness run");
    (harness, epoch, fsm_gen)
}

fn finish_failed(harness: &mut CoreHarness, epoch: u64, fsm_gen: u64, error: &str) -> Vec<Effect> {
    harness.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Failed(error.to_string()),
        after_rx_seq: None,
    })
}

fn next_probe(harness: &mut CoreHarness, max_seconds: u64, context: &str) -> (u64, u64, u64) {
    let started_at = harness.clock.mono_ns();
    for _ in 0..max_seconds {
        let effects = harness.advance(Duration::from_secs(1));
        assert!(
            !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
            "{context}：保留 bridge 後不得重新開埠"
        );
        if let Some((epoch, fsm_gen)) = start_login(&effects) {
            return (epoch, fsm_gen, (harness.clock.mono_ns() - started_at) / 1_000_000_000);
        }
    }
    panic!("{context}：{max_seconds} 秒內沒有 readiness probe");
}

fn human_raw_rejection(
    harness: &CoreHarness,
    epoch: u64,
    fsm_gen: u64,
    op_id: u64,
) -> Option<String> {
    let permit = TxPermit {
        op_id: OpId(op_id),
        epoch,
        owner_gen: harness.fence.with(|f| f.owner_gen),
        fsm_gen,
        class: TxClass::HumanRaw,
        source: "human:probe-guard-test".into(),
        cmd_id: None,
        log: true,
        secret_tx: None,
        input_epoch: Some(harness.core.generations().input_epoch),
        replay_hold: None,
        probe_id: None,
    };
    harness
        .fence
        .with(|f| Fence::admit(f, &permit).err().map(|error| format!("{error:?}")))
}

fn retained_failure(harness: &mut CoreHarness, epoch: u64, fsm_gen: u64, error: &str) {
    let effects = finish_failed(harness, epoch, fsm_gen, error);
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. } | Effect::OpenBridge { .. })),
        "readiness failure must retain the current bridge"
    );
    assert_eq!(harness.core.state(), SessionState::Attached);
    assert_eq!(harness.epoch(), epoch);
    assert_eq!(harness.core.generations().bridge_generation, 1);
    assert_eq!(harness.public()["last_error"], PyValue::from(error));
}

#[test]
fn bc20_attach_readiness_failure_keeps_bridge() {
    let errors = [
        "PROMPT_UNAVAILABLE",
        "LOGIN_REQUIRED",
        "LOGIN_PROMPT_TIMEOUT",
        "BCM_PROMPT_TIMEOUT",
        "SHELL_PROMPT_TIMEOUT",
        "PRPL_PROMPT_TIMEOUT",
        "POST_LOGIN_CMD_TIMEOUT",
        "READY_NONCE_TIMEOUT",
        "READY_PROMPT_TIMEOUT",
        "LOGIN_USER_REQUIRED",
        "PASS_ENV_REQUIRED",
        "PASS_ENV_MISSING",
        "CREDENTIALS_UNRESOLVED",
        "CONSOLE_UNLOCK_IDLE_TIMEOUT",
        "CONSOLE_UNLOCK_BOOTLOADER",
        "CONSOLE_UNLOCK_PROMPT_TIMEOUT",
        "RX_FLOOD",
        "TRANSPORT_STALL",
    ];
    for error in errors {
        let (mut harness, epoch, fsm_gen) = initial_attach();
        let now = harness.clock.mono_ns();
        harness.rx.append(b"diagnostic tail", now, epoch, 31);
        harness.rx(b"diagnostic tail");
        retained_failure(&mut harness, epoch, fsm_gen, error);
        if error == "LOGIN_PROMPT_TIMEOUT" {
            assert_eq!(harness.public()["last_error_detail"], PyValue::from("diagnostic tail"));
        }
        assert_eq!(
            human_raw_rejection(&harness, epoch, fsm_gen, 800),
            None,
            "run 收尾後 human TX guard 應解除"
        );
    }
}

#[test]
fn bc20_retained_bridge_rejects_agent_until_ready() {
    let (mut harness, epoch, fsm_gen) = initial_attach();
    retained_failure(&mut harness, epoch, fsm_gen, "LOGIN_PROMPT_TIMEOUT");

    let before = harness.tx_order();
    let (reply, effects) = harness.rpc_full(SessionRequest::Submit(agent_submit("echo forbidden")));
    assert_eq!(reply.expect("submit 回覆")["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::StartOp { .. } | Effect::HumanTx { .. })),
        "ATTACHED 的 agent 命令不得出列"
    );
    assert_eq!(harness.tx_order(), before, "agent 命令必須零 TX");

    let (_reply, effects) = harness.rpc_deferred(SessionRequest::Recover {
        timeout_s: 30.0,
        force: false,
    });
    let (probe_epoch, probe_gen) = start_login(&effects).expect("recover 應重驗原 bridge");
    assert_eq!(probe_epoch, epoch);
    assert_eq!(harness.core.state(), SessionState::Attached, "probe 開始不代表 READY");
    let ready = harness.feed(ControlEvent::LoginFinished {
        epoch: probe_epoch,
        fsm_gen: probe_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), SessionState::Ready);
    assert!(ready.iter().any(|effect| matches!(effect, Effect::Notify(_))));
}

#[test]
fn bc20_unknown_failure_and_raised_keep_legacy_stop() {
    for result in [
        LoginOutcome::Failed("UNRECOGNIZED_LOGIN_FAILURE".into()),
        LoginOutcome::Raised {
            exc: "TxUnknownError".into(),
            message: "partial login write".into(),
        },
    ] {
        let (mut harness, epoch, fsm_gen) = initial_attach();
        let effects = harness.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen,
            result,
            after_rx_seq: None,
        });
        assert!(effects.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. })));
        assert_ne!(harness.core.state(), SessionState::Attached);
        assert_ne!(harness.core.state(), SessionState::Ready);
    }
}

#[test]
fn bc20_io_error_wins_before_or_after_login_failure() {
    {
        let (mut harness, epoch, fsm_gen) = initial_attach();
        let effects = harness.feed(ControlEvent::UartIoError {
            epoch,
            reason: "SERIAL_READ:5".into(),
        });
        assert!(effects.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. })));
        let late = finish_failed(&mut harness, epoch, fsm_gen, "LOGIN_PROMPT_TIMEOUT");
        assert!(!late.iter().any(|effect| matches!(effect, Effect::Notify(_))));
        assert_ne!(harness.core.state(), SessionState::Attached);
        let (stop_epoch, stop) = harness.pending_stop();
        harness.receipt(stop_epoch, stop).feed();
        let state_after_io_close = harness.core.state();
        let late = harness.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen,
            result: LoginOutcome::Ready,
            after_rx_seq: None,
        });
        assert_eq!(harness.core.state(), state_after_io_close, "晚到登入結果不得改寫 I/O 收尾狀態");
        assert!(!late.iter().any(|effect| matches!(effect, Effect::Notify(_))));
    }
    {
        let (mut harness, epoch, fsm_gen) = initial_attach();
        retained_failure(&mut harness, epoch, fsm_gen, "LOGIN_PROMPT_TIMEOUT");
        harness.feed(ControlEvent::UartIoError {
            epoch,
            reason: "SERIAL_READ:5".into(),
        });
        assert_ne!(harness.core.state(), SessionState::Ready);
        let (stop_epoch, stop) = harness.pending_stop();
        harness.receipt(stop_epoch, stop).feed();
        assert_eq!(harness.core.state(), SessionState::Attaching, "I/O 故障收尾後走既有重接流程");
        assert_ne!(
            harness.core.generations().conn_epoch,
            Some(epoch),
            "I/O 故障不得保留舊 bridge epoch"
        );
    }
}

#[test]
fn bc20_late_login_result_preserves_lifecycle() {
    let (mut harness, epoch, fsm_gen) = initial_attach();
    let (_reply, effects) = harness.rpc_deferred(SessionRequest::Release {
        source: "agent".into(),
        reason: PyValue::Str("test".into()),
    });
    assert!(effects.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. })));
    let (stop_epoch, stop) = harness.pending_stop();
    harness.receipt(stop_epoch, stop).feed();
    assert_eq!(harness.core.state(), SessionState::Released);
    let late = harness.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), SessionState::Released);
    assert!(!late.iter().any(|effect| matches!(effect, Effect::Notify(_))));
    assert_eq!(
        human_raw_rejection(&harness, epoch, fsm_gen, 799).as_deref(),
        Some("Frozen"),
        "release 已凍結原 bridge"
    );

    // 拔除先於完成事件：舊 attach run 不得重新採納 bridge。
    let (mut harness, epoch, fsm_gen) = initial_attach();
    let detached = harness.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    assert!(detached.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. })));
    let (stop_epoch, stop) = harness.pending_stop();
    harness.receipt(stop_epoch, stop).feed();
    assert_eq!(harness.core.state(), SessionState::Detached);
    harness.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), SessionState::Detached);

    // Shutdown 先於完成事件：late result 不得復活 bridge。
    let (mut harness, epoch, fsm_gen) = initial_attach();
    let (reply, _rx) = crossbeam_channel::bounded(1);
    let stopped = harness.feed(ControlEvent::Shutdown { reply });
    assert!(stopped.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. })));
    let (stop_epoch, stop) = harness.pending_stop();
    harness.receipt(stop_epoch, stop).feed();
    let state_after_shutdown = harness.core.state();
    harness.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), state_after_shutdown);

    // 經實際 ProbeStart／Matched 接管進 FLASHING；晚到 readiness 結果不得覆寫狀態。
    let mut harness = CoreHarness::new(PASSTHROUGH_PROFILE);
    harness.to_attached(None);
    let epoch = harness.epoch();
    let fsm_gen = harness.core.generations().fsm_gen;
    let tx_before_flash = harness.tx_order();
    let (probe, probe_effects) = support::flash_core::kit::probe_start_fx(&mut harness, 702);
    assert_eq!(probe.expect("FlashSyncProbeStart 應授權").epoch, epoch);
    assert!(probe_effects.is_empty(), "probe 授權不開埠、不 drain");
    let (matched, matched_effects) = support::flash_core::kit::matched_fx(&mut harness, 702);
    matched.expect("FlashSyncMatched 應由同一 probe 接管");
    // 接管使輸入世代改變，只多喚醒 console hub 重取快照（issue 484）。
    assert!(
        matched_effects.iter().all(|effect| matches!(effect, Effect::WakeConsoleHub)),
        "flash 接管不開埠、不 drain"
    );
    harness.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), SessionState::Flashing);
    assert_eq!(harness.epoch(), epoch, "flash 接管沿用原 bridge epoch");
    assert_eq!(harness.core.generations().bridge_generation, 1);
    assert_eq!(harness.tx_order(), tx_before_flash, "flash 接管與晚到結果皆零 UART TX");
}

#[test]
fn bc20_old_epoch_result_cannot_release_new_bridge_probe_guard() {
    let mut harness = CoreHarness::new(SHELL_PROFILE);
    harness.attach_device();
    let first_effects = harness.bridge_ok();
    let (old_epoch, old_fsm_gen) = start_login(&first_effects).expect("第一個 bridge 啟動 readiness run");

    let detached = harness.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    assert!(detached.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. })));
    let (stop_epoch, stop_id) = harness.pending_stop();
    harness.receipt(stop_epoch, stop_id).feed();
    assert_eq!(harness.core.state(), SessionState::Detached);

    harness.attach_device();
    let second_effects = harness.bridge_ok();
    let (new_epoch, new_fsm_gen) = start_login(&second_effects).expect("重接 bridge 啟動新 readiness run");
    assert_ne!(new_epoch, old_epoch, "重接必須建立新 epoch");
    assert_eq!(harness.core.state(), SessionState::Attaching);
    let bridge_generation_before_stale_result = harness.core.generations().bridge_generation;
    let tx_before_stale_result = harness.tx_order();
    let opens_before_stale_result = harness.fake_device.open_count();
    let closes_before_stale_result = harness.fake_device.close_count();

    let late = harness.feed(ControlEvent::LoginFinished {
        epoch: old_epoch,
        fsm_gen: old_fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), SessionState::Attaching, "舊 run 不得改寫新 bridge 狀態");
    assert_eq!(harness.epoch(), new_epoch, "新 bridge epoch 必須保留");
    assert_eq!(
        harness.core.generations().bridge_generation,
        bridge_generation_before_stale_result,
        "舊結果不得改變新 bridge generation"
    );
    assert!(
        !late.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. } | Effect::OpenBridge { .. } | Effect::Notify(_))),
        "舊 epoch 結果不得解除、排空或重開新 bridge"
    );
    assert_eq!(
        human_raw_rejection(&harness, new_epoch, new_fsm_gen, 801).as_deref(),
        Some("LoginProbeActive"),
        "舊 epoch 結果不得解除新 readiness run 的 human guard"
    );
    assert_eq!(harness.tx_order(), tx_before_stale_result, "舊結果不得產生 TX");
    assert_eq!(harness.fake_device.open_count(), opens_before_stale_result);
    assert_eq!(harness.fake_device.close_count(), closes_before_stale_result);
}

#[test]
fn bc20_retry_budget_survives_retention_and_exhaustion() {
    let (mut harness, epoch, fsm_gen) = initial_attach();
    retained_failure(&mut harness, epoch, fsm_gen, "POST_LOGIN_CMD_TIMEOUT");
    assert_eq!(harness.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(harness.public()["next_reprobe_at"], PyValue::Null);

    for attempt in 1..=10 {
        let (probe_epoch, probe_gen, _) = next_probe(&mut harness, 30, &format!("probe {attempt}"));
        assert_eq!(probe_epoch, epoch, "probe 必須沿用原 bridge epoch");
        let effects = finish_failed(&mut harness, probe_epoch, probe_gen, "POST_LOGIN_CMD_TIMEOUT");
        assert!(!effects.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. } | Effect::OpenBridge { .. })));
        assert_eq!(harness.core.state(), SessionState::Attached);
        assert_eq!(harness.core.generations().bridge_generation, 1);
        assert_eq!(harness.public()["reprobe_attempts"], PyValue::from(attempt));
    }
    assert_eq!(harness.public()["reprobe_exhausted"], PyValue::Bool(true));
    assert_eq!(harness.public()["next_reprobe_at"], PyValue::Null);
    assert!(start_login(&harness.advance(Duration::from_secs(30))).is_none());
    assert_eq!(harness.core.state(), SessionState::Attached);
    assert_eq!(harness.public()["last_error"], PyValue::from("POST_LOGIN_CMD_TIMEOUT"));
}

#[test]
fn bc20_terminal_login_error_has_no_auto_retry() {
    for error in ["LOGIN_USER_REQUIRED", "PASS_ENV_MISSING", "CONSOLE_UNLOCK_BOOTLOADER"] {
        let (mut harness, epoch, fsm_gen) = initial_attach();
        retained_failure(&mut harness, epoch, fsm_gen, error);
        assert!(start_login(&harness.advance(Duration::from_secs(30))).is_none(), "{error}");
        assert_eq!(harness.public()["reprobe_attempts"], PyValue::from(0), "{error}");
    }
}

#[test]
fn bc20_human_active_blocks_auto_probe_without_charge() {
    let mut harness = CoreHarness::new(SHELL_PROFILE);
    harness.to_attached(Some("PROMPT_UNAVAILABLE"));
    harness.connect_stream_console("active", ConsoleTransportKind::TcpTelnet);
    harness.input("active", b"whoami\n");
    assert!(harness.core.active_lease().is_some_and(|lease| lease.is_human()));
    assert!(start_login(&harness.advance(Duration::from_secs(10))).is_none());
    assert_eq!(harness.public()["state"], PyValue::from("ATTACHED"));
    assert_eq!(harness.public()["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(harness.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(harness.public()["next_reprobe_at"], PyValue::Null);
}

#[test]
fn bc20_console_join_during_probe_defers_tx() {
    let mut harness = CoreHarness::new(SHELL_PROFILE);
    harness.to_attached(Some("PROMPT_UNAVAILABLE"));
    let (epoch, fsm_gen) = start_login(&harness.advance(Duration::from_secs(4))).expect("開始自動 probe");
    assert_eq!(
        human_raw_rejection(&harness, epoch, fsm_gen, 901).as_deref(),
        Some("LoginProbeActive")
    );

    harness.connect_stream_console("join", ConsoleTransportKind::TcpTelnet);
    let tx_before = harness.tx_order();
    let during = harness.input("join", b"manual-login\r");
    assert!(!during.iter().any(|effect| matches!(effect, Effect::HumanTx { .. })));
    assert_eq!(harness.deferred_len("join"), b"manual-login\r".len());
    assert_eq!(harness.tx_order(), tx_before);
    harness.rx(b"boot continues\n");

    let done = harness.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), SessionState::Attached);
    assert!(done.iter().any(|effect| matches!(effect, Effect::HumanTx { payload, .. } if payload == b"manual-login\r")));
    assert_eq!(harness.deferred_len("join"), 0);
    assert_eq!(
        human_raw_rejection(&harness, epoch, fsm_gen, 902),
        None,
        "run 收尾後 deferred human TX 可提交"
    );
}

#[test]
fn bc20_stale_run_cannot_release_new_human_guard() {
    let mut harness = CoreHarness::new(SHELL_PROFILE);
    harness.to_attached(Some("PROMPT_UNAVAILABLE"));
    let (old_epoch, old_gen) = start_login(&harness.advance(Duration::from_secs(4))).expect("auto probe");
    let (_reply, _) = harness.rpc_deferred(SessionRequest::SessionAttach);
    let effects = harness.feed(ControlEvent::LoginFinished {
        epoch: old_epoch,
        fsm_gen: old_gen,
        result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None,
    });
    let (new_epoch, new_gen) = start_login(&effects).expect("等待者應起新的手動 probe");
    assert_eq!(new_epoch, old_epoch);
    assert_ne!(new_gen, old_gen);
    assert_eq!(
        human_raw_rejection(&harness, new_epoch, new_gen, 903).as_deref(),
        Some("LoginProbeActive")
    );

    harness.feed(ControlEvent::LoginFinished {
        epoch: old_epoch,
        fsm_gen: old_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), SessionState::Attached);
    assert_eq!(
        human_raw_rejection(&harness, new_epoch, new_gen, 904).as_deref(),
        Some("LoginProbeActive"),
        "舊世代結果不得清除新世代 guard"
    );

    harness.feed(ControlEvent::LoginFinished {
        epoch: new_epoch,
        fsm_gen: new_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), SessionState::Ready);
    assert_eq!(human_raw_rejection(&harness, new_epoch, new_gen, 905), None);
}

#[test]
fn bc20_interactive_rescue_tx_is_blocked_during_probe() {
    let mut active_probe = CoreHarness::new(SHELL_PROFILE);
    active_probe.to_attached(Some("PROMPT_UNAVAILABLE"));
    let (epoch, fsm_gen, _) = next_probe(&mut active_probe, 4, "agent rescue TX");
    for class in [TxClass::LeaseOwner, TxClass::InteractiveOpenCmd] {
        let permit = TxPermit {
            op_id: OpId(901),
            epoch,
            owner_gen: active_probe.fence.with(|f| f.owner_gen),
            fsm_gen,
            class,
            source: "agent".into(),
            cmd_id: None,
            log: true,
            secret_tx: None,
            input_epoch: None,
            replay_hold: None,
            probe_id: None,
        };
        assert_eq!(
            active_probe.fence.with(|f| Fence::admit(f, &permit)).err().map(|error| format!("{error:?}")),
            Some("LoginProbeActive".into()),
            "non-human {class:?} TX must not interleave with LoginProbe"
        );
    }

    let mut new_lease = CoreHarness::new(SHELL_PROFILE);
    new_lease.to_attached(Some("PROMPT_UNAVAILABLE"));
    let _ = next_probe(&mut new_lease, 4, "new agent rescue lease");
    let (reply, effects) = new_lease.rpc_full(SessionRequest::InteractiveOpen {
        owner: "agent".into(),
        timeout_s: 60.0,
        command: "bootcmd".into(),
        allow_attached: true,
    });
    assert_eq!(
        reply.expect("interactive_open 回覆")["error_code"],
        PyValue::from("SESSION_INTERACTIVE_BUSY")
    );
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::StartOp { .. } | Effect::HumanTx { .. })),
        "probe 在途不得開新 rescue lease 或出列 TX"
    );
}

#[test]
fn bc20_deferred_replay_holds_agent_until_settled() {
    let mut harness = CoreHarness::new(SHELL_PROFILE);
    harness.to_attached(Some("PROMPT_UNAVAILABLE"));
    harness.connect_stream_console("primary", ConsoleTransportKind::TcpTelnet);
    harness.connect_stream_console("secondary", ConsoleTransportKind::TcpTelnet);
    harness.set_auto_complete_human_tx(false);
    let (epoch, fsm_gen) = start_login(&harness.advance(Duration::from_secs(4)))
        .expect("應開始原橋自動 probe");
    harness.input("primary", b"manual-login\r");
    harness.input("secondary", b"echo second-console\r");
    assert_eq!(harness.deferred_len("primary"), b"manual-login\r".len());
    assert_eq!(harness.deferred_len("secondary"), b"echo second-console\r".len());

    let finished = harness.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(harness.core.state(), SessionState::Ready);
    let second_console = harness
        .last_human_command()
        .expect("probe 後第二 console 必須沿既有 line 路由提交命令");
    assert_eq!(second_console["source"], PyValue::from("human:secondary"));
    assert_eq!(second_console["command"], PyValue::from("echo second-console"));
    assert!(
        !finished.iter().any(|effect| matches!(effect, Effect::HumanTx { tag, .. }
            if tag.client_id == "secondary")),
        "第二 console 應走 line command，不應變成 raw UART TX"
    );
    assert!(
        finished.iter().any(|effect| matches!(effect, Effect::HumanTx { tag, payload, .. }
            if tag.class == TxClass::HumanReplay && payload == b"manual-login\r")),
        "raw owner 的 deferred bytes 應走既有 replay hold"
    );
    let hold = harness.replay_hold().expect("raw replay 應建立 hold");
    assert_eq!(hold.remaining, 1);
    assert_eq!(harness.last_human_permit().and_then(|permit| permit.replay_hold), Some(hold.hold_id));
    assert!(!finished.iter().any(|effect| matches!(effect, Effect::StartOp { .. })));

    let (_reply, agent_effects) = harness.rpc_full(SessionRequest::Submit(agent_submit("echo agent")));
    assert!(
        !agent_effects.iter().any(|effect| matches!(effect, Effect::StartOp { .. })),
        "replay 尚未結算前不得讓 agent command 超車"
    );

    let released = harness.complete_human_tx(
        sw_pal::TxOutcome::Completed(b"manual-login\r".len()),
        None,
    );
    assert!(
        released.iter().any(|effect| matches!(effect, Effect::StartOp { .. })),
        "raw replay 結算後才可恢復命令出列"
    );
}
