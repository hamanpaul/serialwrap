//! 使用受控時鐘與 snapshot 閘門，驗證命令靜默期限的過期 prompt 身分。
#[path = "../support/mod.rs"]
mod support;
use crossbeam_channel::bounded;
use std::sync::Arc;
use std::time::Duration;
use sw_pal::traits::Clock;
use sw_proto::pyjson::PyValue;

#[test]
fn silence_cutoff_preserves_proven_stdout_after_prompt_revision_changes() {
    let h = support::ActorRig::new_with_controlled_clock(support::SHELL_PROFILE).ready();
    let before_tx = h.wal_tx_payloads().len();
    let (entered_tx, entered) = bounded(1);
    let (resume_tx, resume) = bounded(1);
    let (second_tx, second_entered) = bounded(1);
    let (second_resume_tx, second_resume) = bounded(1);
    let (completed_tx, completed) = bounded(1);
    h.reg.set_completed_hook_for_test(Box::new(move |id| {
        let _ = completed_tx.send(id.to_string());
    }));
    struct Resume(crossbeam_channel::Sender<()>);
    impl Drop for Resume {
        fn drop(&mut self) {
            let _ = self.0.try_send(());
        }
    }
    let release = Resume(resume_tx);
    let second_release = Resume(second_resume_tx);
    let second_rx = Arc::downgrade(&h.rx);
    let armed = std::sync::atomic::AtomicBool::new(false);
    h.rx.set_snapshot_wait_deadline_hook_for_test(Some(Arc::new(move || {
        if armed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let second_tx = second_tx.clone();
        let second_resume = second_resume.clone();
        second_rx
            .upgrade()
            .unwrap()
            .set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
                second_tx.send(()).unwrap();
                sw_pal::fakes::settle::stall_until_ready("穩定 RX 的靜默等待", &second_resume);
                second_resume.recv_timeout(Duration::from_secs(30)).unwrap();
            })));
    })));
    h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        entered_tx.send(()).unwrap();
        sw_pal::fakes::settle::stall_until_ready("命令 snapshot 閘門", &resume);
        resume
            .recv_timeout(Duration::from_secs(30))
            .expect("測試放行 snapshot");
    })));
    let id = h.submit_with("printf X", |request| request.timeout_s = 120.0);
    entered
        .recv_timeout(Duration::from_secs(30))
        .expect("命令完成等待已建立");
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/# ");
    h.rx.bump_prompt_revision_only_for_test();
    h.clock.advance(Duration::from_secs(31));
    drop(release);
    second_entered
        .recv_timeout(Duration::from_secs(30))
        .expect("RX 變動後重新計算靜默視窗");
    h.clock.advance(Duration::from_secs(31));
    assert!(h.clock.mono_ns() < 120_000_000_000);
    drop(second_release);
    assert_eq!(
        completed
            .recv_timeout(Duration::from_secs(30))
            .expect("靜默期限結案"),
        id
    );
    let result = h.command_get(&id);
    assert_eq!(result.get("status"), Some(&PyValue::from("error")));
    assert_eq!(
        result.get("error_code"),
        Some(&PyValue::from("PROMPT_TIMEOUT"))
    );
    // 過期候選只能證明保留輸出，不能把尾行當成已提交的 prompt 刪除。
    assert_eq!(result.get("stdout"), Some(&PyValue::from("X\nroot@t:/# ")));
    assert_eq!(result.get("partial"), Some(&PyValue::Bool(true)));
    assert_eq!(result.get("recovery_action"), Some(&PyValue::from("NONE")));
    let tx: Vec<u8> = h
        .wal_tx_payloads()
        .into_iter()
        .skip(before_tx)
        .flatten()
        .collect();
    assert_eq!(tx, b"printf X\n", "過期候選已證明 stdout 時不可送救援鍵");
    assert_eq!(h.get_state().get("state"), Some(&PyValue::from("READY")));
    assert!(!h.wal_all_rows().iter().any(|row| row.get("cmd_id").and_then(PyValue::as_str) == Some(&id)
        && matches!(row.get("meta"), Some(PyValue::Dict(meta)) if meta.get("event").and_then(PyValue::as_str) == Some("command_prompt_decision"))));
}
