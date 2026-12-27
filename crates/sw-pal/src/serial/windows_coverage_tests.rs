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

// 所有 handle 都來自本測試的具名管道；不經過序列埠 backend。
fn pipe_pair() -> (Arc<WinPort>, Arc<WinPort>) {
    use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let name: Vec<u16> = format!(
        r"\\.\pipe\serialwrap-cov-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    // 安全性：名稱有 NUL 結尾；雙端皆為本測試獨有的 overlapped byte pipe。
    let raw = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            0,
            1,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(raw, INVALID_HANDLE_VALUE);
    let server = Arc::new(WinPort::new(raw));
    let raw = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(raw, INVALID_HANDLE_VALUE);
    let client = Arc::new(WinPort::new(raw));
    // client 已連線，因此 ConnectNamedPipe 必須明確回報「已連線」。
    assert_eq!(
        unsafe { ConnectNamedPipe(server.raw(), std::ptr::null_mut()) },
        0
    );
    assert_eq!(last_error(), ERROR_PIPE_CONNECTED);
    (server, client)
}

fn pipe_reader(port: Arc<WinPort>) -> WindowsSerialReader {
    let mut value = reader();
    value.port = port;
    value
}

fn pipe_writer(port: Arc<WinPort>) -> WindowsSerialWriter {
    let mut value = writer();
    value.port = port;
    value
}

fn token(writer: &WindowsSerialWriter) -> CancelToken {
    CancelToken::new(Arc::new(WindowsIoWaker {
        read: Weak::new(),
        write: Arc::downgrade(&writer.wake_event),
    }))
}

// 只防止測試錯誤造成無界等待；通過條件是資料、完成狀態與 pending 計數。
fn guarded_write(
    writer: &mut WindowsSerialWriter,
    data: &[u8],
    cancel: &CancelToken,
    gate: &dyn SubmitGate,
) -> TxResult {
    std::thread::scope(|scope| {
        let (done, finished) = std::sync::mpsc::channel::<()>();
        let guard = scope.spawn(move || {
            if matches!(
                finished.recv_timeout(Duration::from_secs(120)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                cancel.cancel();
            }
        });
        let result = writer.write_gated(data, cancel, gate);
        drop(done);
        guard.join().unwrap();
        result
    })
}

#[test]
fn named_pipe_write_completion_and_pending_reap_preserve_wire_bytes() {
    struct Gate(std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>>);
    impl SubmitGate for Gate {
        fn submit(
            &self,
            submit: &mut dyn FnMut() -> SubmitStep,
        ) -> Result<SubmitStep, SubmitRevoked> {
            let step = submit();
            if matches!(step, SubmitStep::Pending) {
                if let Some(ready) = self.0.borrow_mut().take() {
                    ready.send(()).unwrap();
                }
            }
            Ok(step)
        }
    }
    let (server, client) = pipe_pair();
    let mut writer = pipe_writer(server);
    let cancel = token(&writer);
    let bytes: Vec<u8> = (0..8192).map(|i| (i % 251) as u8).collect();
    let (ready, pending) = std::sync::mpsc::channel();
    let gate = Gate(std::cell::RefCell::new(Some(ready)));
    std::thread::scope(|scope| {
        let bytes_ref = &bytes;
        let peer = scope.spawn(move || {
            pending
                .recv_timeout(Duration::from_secs(120))
                .expect("等待真正的 pending 寫入");
            let mut reader = pipe_reader(client);
            let mut actual = vec![0; bytes_ref.len()];
            let mut received = 0;
            while received < actual.len() {
                let step = reader
                    .read_into(
                        actual[received..].as_mut_ptr(),
                        actual.len() - received,
                        Instant::now(),
                        Some(Duration::from_secs(120)),
                    )
                    .unwrap();
                assert!(step.completion.ok, "讀取失敗：{}", step.completion.win32);
                assert!(!step.timeout && !step.wake);
                assert!(step.completion.transferred > 0);
                received += step.completion.transferred as usize;
            }
            assert_eq!(actual, *bytes_ref);
            assert_eq!(reader.pending_ops.load(Ordering::SeqCst), 0);
        });
        let result = guarded_write(&mut writer, &bytes, &cancel, &gate);
        assert_eq!(result.outcome, TxOutcome::Completed(bytes.len()));
        assert!(result.error.is_none());
        assert_eq!(take_debug_tx_write_count(), Some(bytes.len() / 64));
        assert_eq!(writer.pending_ops.load(Ordering::SeqCst), 0);
        peer.join().unwrap();
        assert!(gate.0.borrow().is_none());
    });
}

#[test]
fn named_pipe_pending_write_cancel_revocation_and_panic_reap_operations() {
    use std::cell::Cell;
    struct Gate<'a> {
        mode: u8,
        pending: Cell<bool>,
        accepted: Cell<usize>,
        cancel: &'a CancelToken,
    }
    impl SubmitGate for Gate<'_> {
        fn submit(
            &self,
            submit: &mut dyn FnMut() -> SubmitStep,
        ) -> Result<SubmitStep, SubmitRevoked> {
            let step = submit();
            match step {
                SubmitStep::Accepted(n) => self.accepted.set(self.accepted.get() + n),
                SubmitStep::Pending => {
                    self.pending.set(true);
                    match self.mode {
                        0 => self.cancel.cancel(),
                        1 => return Err(SubmitRevoked),
                        _ => panic!("提交後的測試 panic"),
                    }
                }
                _ => panic!("管道不應提交失敗：{step:?}"),
            }
            Ok(step)
        }
    }
    for mode in 0..3 {
        let (server, _client) = pipe_pair();
        let mut writer = pipe_writer(server);
        let cancel = token(&writer);
        let gate = Gate {
            mode,
            pending: Cell::new(false),
            accepted: Cell::new(0),
            cancel: &cancel,
        };
        // 不讀 peer，直到作業真的 Pending；長度有界，只用來填滿管道配額。
        let result = catch_unwind(AssertUnwindSafe(|| {
            guarded_write(&mut writer, &[7; 65536], &cancel, &gate)
        }));
        assert!(gate.pending.get(), "必須真的提交過 overlapped pending 作業");
        if mode == 2 {
            assert!(result.is_err());
        } else {
            let result = result.unwrap();
            assert_eq!(result.outcome, TxOutcome::Completed(gate.accepted.get()));
            assert_eq!(result.error.unwrap().kind, PalErrorKind::Cancelled);
        }
        assert!(!writer.pending);
        assert_eq!(writer.pending_ops.load(Ordering::SeqCst), 0);
        #[cfg(feature = "test-fakes")]
        assert_eq!(writer.cancel_reaps.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn named_pipe_read_pending_timeout_wake_and_drop_cancel_are_collected() {
    for wake in [false, true] {
        let (server, _client) = pipe_pair();
        let mut reader = pipe_reader(server);
        if wake {
            reader.wake_event.signal();
        }
        let mut byte = 0;
        let step = reader
            .read_into(&mut byte, 1, Instant::now(), Some(Duration::ZERO))
            .unwrap();
        assert!(!step.completion.ok);
        assert!(step.completion.cancel_succeeded);
        assert_eq!(step.completion.win32, 995);
        assert_eq!((step.wake, step.timeout), (wake, !wake));
        assert_eq!(reader.pending_ops.load(Ordering::SeqCst), 0);
    }
    let (server, _client) = pipe_pair();
    // OVERLAPPED 的地址直到取消收集完成都不可改變；drop 只搬移 Box 的指標。
    let mut reader = Box::new(pipe_reader(server));
    reader.reset_operation().unwrap();
    // 安全性：buffer 與 OVERLAPPED 由 reader 擁有，drop 必須先取消再釋放。
    assert_eq!(
        unsafe {
            ReadFile(
                reader.port.raw(),
                reader.buffer.as_mut_ptr(),
                1,
                std::ptr::null_mut(),
                &mut reader.overlapped,
            )
        },
        0
    );
    assert_eq!(
        last_error(),
        windows_sys::Win32::Foundation::ERROR_IO_PENDING
    );
    let completion = reader.collect(false);
    assert_eq!(completion.win32, ERROR_IO_INCOMPLETE);
    let pending = Arc::clone(&reader.pending_ops);
    assert_eq!(pending.load(Ordering::SeqCst), 1);
    drop(reader);
    assert_eq!(pending.load(Ordering::SeqCst), 0);
}

#[test]
fn pipe_handle_split_close_and_invalid_io_report_results() {
    let (port, _client) = pipe_pair();
    let handle = Box::new(WindowsSerialHandle {
        port: Arc::clone(&port),
        read_io: Arc::new(OwnedEvent::new(true).unwrap()),
        write_io: Arc::new(OwnedEvent::new(true).unwrap()),
        read_wake: Arc::new(WakeEvent::new().unwrap()),
        write_wake: Arc::new(WakeEvent::new().unwrap()),
        pending_ops: Arc::new(AtomicUsize::new(0)),
        #[cfg(feature = "test-fakes")]
        cancel_reaps: Arc::new(AtomicUsize::new(0)),
    });
    assert!(handle.is_alive());
    assert!(handle.set_baud(115200).is_err()); // 管道不能當成 COM 設定。
    let read_wake = Arc::clone(&handle.read_wake);
    let write_wake = Arc::clone(&handle.write_wake);
    let (rx, tx, waker, close) = handle.split();
    assert!(close.is_alive());
    assert!(close
        .configure(&SerialConfig::from_uart_profile(
            115200, 8, "N", 1, "none", false
        ))
        .is_err());
    assert!(!read_wake.consume_if_signaled().unwrap());
    assert!(!write_wake.consume_if_signaled().unwrap());
    waker.wake();
    assert!(read_wake.consume_if_signaled().unwrap());
    assert!(write_wake.consume_if_signaled().unwrap());
    drop(waker);
    let receipt = close.close(rx, tx);
    assert!(receipt.closed && receipt.excl_cleared);
    assert!(receipt.error.is_none());
    assert!(!port.is_open());
    assert!(port.close_once().is_ok());

    struct RevokeAfterSubmit;
    impl SubmitGate for RevokeAfterSubmit {
        fn submit(
            &self,
            submit: &mut dyn FnMut() -> SubmitStep,
        ) -> Result<SubmitStep, SubmitRevoked> {
            assert!(matches!(submit(), SubmitStep::Failed(_)));
            Err(SubmitRevoked)
        }
    }
    let mut writer = writer();
    let cancel = token(&writer);
    let result = writer.write_gated(b"invalid", &cancel, &RevokeAfterSubmit);
    assert_eq!(result.outcome, TxOutcome::Completed(0));
    assert_eq!(result.error.unwrap().winerror, Some(6));
    assert_eq!(take_debug_tx_write_count(), Some(1));
    assert_eq!(WindowsSerialBackend::default().pending_ops.load(Ordering::SeqCst), 0);
}

#[test]
fn null_handle_in_waiting_reports_invalid_handle() {
    // NULL 不會被別支測試重用，與已關閉但可能重新分配的 handle 值不同。
    let port = WinPort::new(std::ptr::null_mut());
    port.closed.store(true, Ordering::SeqCst);
    assert_eq!(port.in_waiting().unwrap_err().winerror, Some(6));
}
