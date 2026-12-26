//! 不開埠；以完成結果與自建事件驗證 overlapped 狀態轉移。
use super::*;

fn reader() -> WindowsSerialReader {
    let port = Arc::new(WinPort::new(std::ptr::null_mut()));
    port.closed.store(true, Ordering::SeqCst);
    WindowsSerialReader {
        port,
        io_event: Arc::new(OwnedEvent::new(true).unwrap()),
        wake_event: Arc::new(WakeEvent::new().unwrap()),
        overlapped: overlapped_for(None),
        buffer: vec![0; 8],
        pending: false,
        pending_ops: Arc::new(AtomicUsize::new(0)),
    }
}

fn writer() -> WindowsSerialWriter {
    let port = Arc::new(WinPort::new(std::ptr::null_mut()));
    port.closed.store(true, Ordering::SeqCst);
    WindowsSerialWriter {
        port,
        io_event: Arc::new(OwnedEvent::new(true).unwrap()),
        wake_event: Arc::new(WakeEvent::new().unwrap()),
        overlapped: overlapped_for(None),
        buffer: vec![0; 8],
        pending: false,
        pending_ops: Arc::new(AtomicUsize::new(0)),
        #[cfg(feature = "test-fakes")]
        cancel_reaps: Arc::new(AtomicUsize::new(0)),
    }
}

fn completion(ok: bool, transferred: u32, win32: u32, cancel_succeeded: bool) -> Completion {
    Completion {
        ok,
        transferred,
        win32,
        cancel_succeeded,
    }
}

#[test]
fn read_completion_prioritizes_confirmed_bytes_then_timeout_and_wake() {
    let mut reader = reader();
    for ok in [false, true] {
        for wake in [false, true] {
            for timeout in [false, true] {
                assert_eq!(
                    reader
                        .read_result(completion(ok, 3, 995, true), wake, timeout)
                        .unwrap(),
                    ReadOutcome::Data(3)
                );
            }
        }
    }
    let error = reader
        .read_result(completion(true, 9, 0, false), false, false)
        .unwrap_err();
    assert_eq!(error.kind, PalErrorKind::Io);
    assert_eq!(error.py_message, "ReadFile 回報超過讀取緩衝區的 bytes");
    for (wake, timeout, expected) in [
        (false, false, ReadOutcome::TimedOut),
        (true, false, ReadOutcome::Woken),
        (false, true, ReadOutcome::TimedOut),
        (true, true, ReadOutcome::TimedOut),
    ] {
        assert_eq!(
            reader
                .read_result(completion(true, 0, 0, false), wake, timeout)
                .unwrap(),
            expected
        );
    }
    let error = reader
        .read_result(completion(false, 0, 5, false), false, false)
        .unwrap_err();
    assert_eq!(error.winerror, Some(5));
    assert_eq!(error.kind, PalErrorKind::PermissionDenied);
    assert_eq!(reader.read(&mut [], None).unwrap(), ReadOutcome::Data(0));
    reader.wake_event.signal();
    assert_eq!(reader.read(&mut [0; 1], None).unwrap(), ReadOutcome::Woken);
}

#[test]
fn aborted_read_requires_local_cancel_for_timeout_or_wake() {
    let mut reader = reader();
    let guard = Some(Duration::from_secs(30));
    for local in [false, true] {
        for wake in [false, true] {
            for timeout in [false, true] {
                let result = reader.read_result(completion(false, 0, 995, local), wake, timeout);
                if local && (wake || timeout) {
                    assert_eq!(
                        result.unwrap(),
                        if timeout { ReadOutcome::TimedOut } else { ReadOutcome::Woken }
                    );
                } else {
                    let error = result.unwrap_err();
                    assert_eq!(error.kind, PalErrorKind::Io);
                    assert_eq!(error.winerror, Some(995));
                    assert_eq!(error.py_message, win32_error(995).py_message);
                }
            }
        }
    }
    // 只用空 handle 讓 ReadFile 明確回報無效控制代碼，不曾開啟序列埠。
    let error = reader.read(&mut [0; 1], guard).unwrap_err();
    assert!(matches!(error, ReadError::Read(_)));
    let ReadError::Read(error) = error else { unreachable!() };
    assert_eq!(error.winerror, Some(6));
    assert_eq!(error.py_message, win32_error(6).py_message);
}

#[test]
fn write_completion_preserves_prefix_and_cancellation_provenance() {
    let mut writer = writer();
    let mut sent = 3;
    assert!(writer
        .complete(completion(true, 2, 0, false), &mut sent, 2, false)
        .is_none());
    assert_eq!(sent, 5);
    let result = writer
        .complete(completion(true, 3, 0, false), &mut sent, 3, false)
        .unwrap();
    assert_eq!(result.outcome, TxOutcome::Completed(8));
    assert!(result.error.is_none());
    for (done, requested, code, local, cancelled, expected, kind) in [
        (
            0,
            0,
            0,
            false,
            false,
            TxOutcome::Completed(3),
            PalErrorKind::Io,
        ),
        (
            1,
            2,
            0,
            false,
            false,
            TxOutcome::Completed(4),
            PalErrorKind::TimedOut,
        ),
        // 要求過取消、但 CancelIoEx 沒有成功（local=false）：不歸因於取消，仍是逾時的部分寫入。
        (
            1,
            2,
            0,
            false,
            true,
            TxOutcome::Completed(4),
            PalErrorKind::TimedOut,
        ),
        (
            1,
            2,
            0,
            true,
            true,
            TxOutcome::Completed(4),
            PalErrorKind::Cancelled,
        ),
        (
            1,
            2,
            995,
            true,
            true,
            TxOutcome::Completed(4),
            PalErrorKind::Cancelled,
        ),
        (
            1,
            2,
            995,
            false,
            true,
            TxOutcome::Unknown { confirmed: 3 },
            PalErrorKind::Io,
        ),
        (
            1,
            2,
            5,
            false,
            false,
            TxOutcome::Unknown { confirmed: 3 },
            PalErrorKind::Io,
        ),
        (
            3,
            2,
            0,
            false,
            false,
            TxOutcome::Unknown { confirmed: 3 },
            PalErrorKind::Io,
        ),
    ] {
        let mut sent = 3;
        let result = writer
            .complete(
                completion(code == 0, done, code, local),
                &mut sent,
                requested,
                cancelled,
            )
            .unwrap();
        assert_eq!(result.outcome, expected);
        assert_eq!(result.error.unwrap().kind, kind);
    }
    let mut sent = 0;
    let result = writer.complete_after_wait_error(
        completion(true, 2, 0, false),
        &mut sent,
        2,
        PalError::plain(PalErrorKind::Io, "wait failed"),
    );
    assert_eq!(result.outcome, TxOutcome::Completed(2));
    assert_eq!(result.error.unwrap().py_message, "wait failed");
    let result = writer.complete_after_wait_error(
        completion(false, 0, 5, false),
        &mut sent,
        2,
        PalError::plain(PalErrorKind::Io, "wait failed"),
    );
    assert_eq!(result.outcome, TxOutcome::Unknown { confirmed: 2 });
    assert_eq!(result.error.unwrap().winerror, Some(5));
    sent = 0;
    let result = writer.complete_after_wait_error(
        completion(true, 8, 0, false),
        &mut sent,
        8,
        PalError::plain(PalErrorKind::Io, "wait failed"),
    );
    assert_eq!(result.outcome, TxOutcome::Completed(8));
    assert!(result.error.is_none());
}

#[test]
fn owned_events_and_pending_counts_reset_without_serial_handles() {
    let mut reader = reader();
    let mut writer = writer();
    reader.reset_operation().unwrap();
    writer.reset_operation().unwrap();
    assert_eq!(reader.overlapped.hEvent, reader.io_event.handle);
    assert_eq!(writer.overlapped.hEvent, writer.io_event.handle);
    reader.mark_pending();
    reader.mark_pending();
    writer.mark_pending();
    writer.mark_pending();
    assert_eq!(reader.pending_ops.load(Ordering::SeqCst), 1);
    assert_eq!(writer.pending_ops.load(Ordering::SeqCst), 1);
    reader.mark_complete();
    reader.mark_complete();
    writer.mark_complete();
    writer.mark_complete();
    assert_eq!(reader.pending_ops.load(Ordering::SeqCst), 0);
    assert_eq!(writer.pending_ops.load(Ordering::SeqCst), 0);
    assert!(matches!(reader.wait(0).unwrap(), WaitResult::Timeout));
    let waker = WindowsIoWaker {
        read: Arc::downgrade(&reader.wake_event),
        write: Arc::downgrade(&writer.wake_event),
    };
    waker.wake();
    assert!(matches!(reader.wait(0).unwrap(), WaitResult::Wake));
    assert!(reader.wake_event.consume_if_signaled().unwrap());
    assert!(!reader.wake_event.consume_if_signaled().unwrap());
    assert!(writer.wake_event.consume_if_signaled().unwrap());
    // 安全性：只設定此測試自己建立、仍由 reader 持有的事件。
    assert_ne!(unsafe { SetEvent(reader.io_event.handle) }, 0);
    assert!(matches!(reader.wait(0).unwrap(), WaitResult::Io));
    reader.reset_operation().unwrap();
    assert!(matches!(reader.wait(0).unwrap(), WaitResult::Timeout));
    for (code, kind, expected) in [
        (995, PalErrorKind::Cancelled, PalError::cancelled()),
        (0, PalErrorKind::Cancelled, PalError::cancelled()),
        (
            5,
            PalErrorKind::Io,
            win32_error_with_kind(5, PalErrorKind::Io),
        ),
    ] {
        let actual = completion_error(code, kind);
        assert_eq!(actual.kind, expected.kind);
        assert_eq!(actual.py_message, expected.py_message);
        assert_eq!(actual.winerror, expected.winerror);
    }
}

#[test]
fn submit_gate_results_cover_chunking_revocation_and_errors_without_os_io() {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    struct Gate(RefCell<VecDeque<Result<SubmitStep, SubmitRevoked>>>);
    impl SubmitGate for Gate {
        fn submit(
            &self,
            _os_submit: &mut dyn FnMut() -> SubmitStep,
        ) -> Result<SubmitStep, SubmitRevoked> {
            // 以既有 gate seam 回傳完成結果；永不呼叫實際 WriteFile closure。
            self.0.borrow_mut().pop_front().expect("提交次數超出腳本")
        }
    }
    for (steps, expected, kind) in [
        (
            vec![
                Ok(SubmitStep::Accepted(64)),
                Ok(SubmitStep::Accepted(64)),
                Ok(SubmitStep::Accepted(2)),
            ],
            TxOutcome::Completed(130),
            None,
        ),
        (vec![Err(SubmitRevoked)], TxOutcome::NotSubmitted, None),
        (
            vec![Ok(SubmitStep::Accepted(64)), Err(SubmitRevoked)],
            TxOutcome::Completed(64),
            Some(PalErrorKind::Cancelled),
        ),
        (
            vec![Ok(SubmitStep::WouldBlock)],
            TxOutcome::Completed(0),
            Some(PalErrorKind::WouldBlock),
        ),
        (
            vec![Ok(SubmitStep::Failed(PalError::plain(
                PalErrorKind::Io,
                "injected failure",
            )))],
            TxOutcome::Completed(0),
            Some(PalErrorKind::Io),
        ),
        (
            vec![Ok(SubmitStep::Accepted(1))],
            TxOutcome::Completed(1),
            Some(PalErrorKind::TimedOut),
        ),
        (
            vec![Ok(SubmitStep::Accepted(65))],
            TxOutcome::Unknown { confirmed: 0 },
            Some(PalErrorKind::Io),
        ),
    ] {
        let mut writer = writer();
        let waker = Arc::new(WindowsIoWaker {
            read: Weak::new(),
            write: Arc::downgrade(&writer.wake_event),
        });
        let cancel = CancelToken::new(waker);
        let gate = Gate(RefCell::new(steps.into()));
        let bytes: Vec<_> = (0..130).collect();
        let result = writer.write_gated(&bytes, &cancel, &gate);
        assert_eq!(result.outcome, expected);
        assert_eq!(result.error.as_ref().map(|error| error.kind), kind);
        if let Some(error) = &result.error {
            assert!(!error.py_message.is_empty());
            if kind == Some(PalErrorKind::TimedOut) {
                assert_eq!(error.py_message, serial_write_timed_out().py_message);
            }
        }
        assert!(gate.0.borrow().is_empty());
        assert_eq!(writer.buffer, bytes);
        assert_eq!(writer.pending_ops.load(Ordering::SeqCst), 0);
        assert_eq!(take_debug_tx_write_count(), Some(0));
    }
    let mut writer = writer();
    let cancel = CancelToken::new(Arc::new(WindowsIoWaker {
        read: Weak::new(),
        write: Weak::new(),
    }));
    let gate = Gate(RefCell::new(VecDeque::new()));
    let empty = writer.write_gated(&[], &cancel, &gate);
    assert_eq!(empty.outcome, TxOutcome::Completed(0));
    assert!(empty.error.is_none());
    assert_eq!(take_debug_tx_write_count(), Some(0));
    cancel.cancel();
    let cancelled = writer.write_gated(b"cancelled", &cancel, &gate);
    assert_eq!(cancelled.outcome, TxOutcome::Completed(0));
    assert_eq!(cancelled.error.unwrap().kind, PalErrorKind::Cancelled);
    assert_eq!(take_debug_tx_write_count(), Some(0));
}
