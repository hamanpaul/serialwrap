//! 直接驅動讀寫佇列；只用自建 loopback wake socket，不開啟 COM。
use super::*;
use crate::console_pty::Readiness;

fn state() -> (Arc<Com0comState>, Sender<ReaderEvent>) {
    let (sender, receiver) = bounded(4);
    (
        Arc::new(Com0comState {
            absent_completions: AtomicU32::new(0),
            reads: Mutex::new(ReadQueue {
                receiver,
                buffered: VecDeque::new(),
                error: None,
                closed: false,
            }),
            write_error: Mutex::new(None),
            write_start: Mutex::new(()),
            local_wake: WinWakePair::new().unwrap(),
            mux_wake: Mutex::new(None),
            stopping: AtomicBool::new(false),
            counters: CommApiCounters::default(),
        }),
        sender,
    )
}

#[test]
fn bounded_chunks_partial_reads_failure_once_then_eof() {
    let (state, tx) = state();
    // 即使 closed 轉移退化，錯誤與 EOF 斷言也會在有限期限後失敗。
    let guard = Some(Duration::from_secs(30));
    assert!(!state.collect());
    assert_eq!(state.read_ready(&mut [0; 1]).unwrap(), None);
    assert_eq!(state.read(&mut [], guard).unwrap(), ReadOutcome::Data(0));
    assert_eq!(
        state.read(&mut [0; 1], Some(Duration::ZERO)).unwrap(),
        ReadOutcome::TimedOut
    );
    assert_eq!(
        state.wait_readable(Some(Duration::ZERO)).unwrap(),
        Readiness::TimedOut
    );
    tx.send(ReaderEvent::Data(b"first".to_vec())).unwrap();
    tx.send(ReaderEvent::Data(b"second".to_vec())).unwrap();
    tx.send(ReaderEvent::Failed(PalError::plain(
        PalErrorKind::Io,
        "read failure",
    )))
    .unwrap();
    assert!(state.collect());
    assert!(state.collect());
    assert_eq!(tx.len(), 2);
    assert_eq!(
        state.wait_readable(Some(Duration::ZERO)).unwrap(),
        Readiness::Ready
    );
    let mut part = [0; 2];
    assert_eq!(state.read(&mut part, guard).unwrap(), ReadOutcome::Data(2));
    assert_eq!(&part, b"fi");
    let mut rest = [0; 8];
    assert_eq!(state.read(&mut rest, guard).unwrap(), ReadOutcome::Data(3));
    assert_eq!(&rest[..3], b"rst");
    assert_eq!(state.read(&mut rest, guard).unwrap(), ReadOutcome::Data(6));
    assert_eq!(&rest[..6], b"second");
    let error = state.read(&mut rest, guard).unwrap_err();
    assert_eq!(error.kind, PalErrorKind::Io);
    assert_eq!(error.py_message, "read failure");
    assert_eq!(state.read(&mut rest, guard).unwrap(), ReadOutcome::Eof);
    drop(tx);
    assert!(state.collect());
}

#[test]
fn local_and_mux_wakes_and_first_writer_error_are_preserved() {
    let (state, tx) = state();
    state.notify();
    assert_eq!(
        state.wait_readable(Some(Duration::from_secs(30))).unwrap(),
        Readiness::Woken
    );
    state.notify();
    assert_eq!(
        state
            .read(&mut [0; 8], Some(Duration::from_secs(30)))
            .unwrap(),
        ReadOutcome::Woken
    );
    tx.send(ReaderEvent::Data(b"data".to_vec())).unwrap();
    state.notify();
    assert_eq!(
        state.wait_readable(Some(Duration::from_secs(30))).unwrap(),
        Readiness::Ready
    );
    let mut buffer = [0; 4];
    assert_eq!(state.read(&mut buffer, None).unwrap(), ReadOutcome::Data(4));
    assert_eq!(&buffer, b"data");
    state.local_wake.drain();
    let mux = WinWakePair::new().unwrap();
    *state.mux_wake.lock().unwrap() = Some(Arc::downgrade(&mux));
    assert!(!state.writer_failed());
    state.fail_writer(PalError::plain(PalErrorKind::Io, "first"));
    state.fail_writer(PalError::plain(PalErrorKind::TimedOut, "second"));
    assert!(state.writer_failed());
    assert_eq!(
        state
            .write_error
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .py_message,
        "first"
    );
    let mut descriptor = windows_sys::Win32::Networking::WinSock::WSAPOLLFD {
        fd: mux.read_socket(),
        events: windows_sys::Win32::Networking::WinSock::POLLRDNORM,
        revents: 0,
    };
    assert!(poll_sockets(
        std::slice::from_mut(&mut descriptor),
        Some(Duration::from_secs(30))
    )
    .unwrap());
    assert_ne!(descriptor.revents, 0);
    mux.drain();
    let (stopped, _) = self::state();
    stopped.stopping.store(true, Ordering::SeqCst);
    stopped.fail_writer(PalError::plain(PalErrorKind::Io, "ignored"));
    assert!(!stopped.writer_failed());
    drop(mux);
    state.notify();
    assert_eq!(
        state.wait_readable(Some(Duration::from_secs(30))).unwrap(),
        Readiness::Woken
    );
    assert_eq!(state.counters.set_comm_state.load(Ordering::SeqCst), 0);
    assert_eq!(
        state.counters.escape_comm_function.load(Ordering::SeqCst),
        0
    );
}

#[test]
fn console_port_names_validate_without_opening_ports() {
    for (name, expected) in [
        ("COM22", r"\\.\COM22"),
        ("com23", r"\\.\COM23"),
        (r"\\.\COM22", r"\\.\COM22"),
    ] {
        assert_eq!(console_port_path(name).unwrap(), expected);
    }
    for name in ["", "COM", "COMx", "ttyUSB0", "COM２２", "COM22/other"] {
        let error = console_port_path(name).unwrap_err();
        assert_eq!(error.kind, PalErrorKind::InvalidInput);
        assert_eq!(error.py_message, format!("com0com 埠須為 COMn：{name}"));
    }
}

#[test]
fn console_queue_and_registry_are_isolated_from_other_tests() {
    use crate::console_pty::ConsoleIo;
    use std::process::Command;
    const ROLE: &str = "SW_COV_CONSOLE_QUEUE_CHILD";
    if std::env::var_os(ROLE).is_none() {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "console_com0com::windows::coverage_v053::console_queue_and_registry_are_isolated_from_other_tests", "--nocapture"])
            .env_clear().env(ROLE, "1");
        for key in ["SYSTEMROOT", "TEMP", "TMP", "LLVM_PROFILE_FILE"] {
            if let Some(value) = std::env::var_os(key) {
                child.env(key, value);
            }
        }
        let result = child.output().unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("console 佇列與登記結果已驗證"));
        return;
    }
    let id = 77;
    let (state, tx) = state();
    registry()
        .lock()
        .unwrap()
        .insert(id, Arc::downgrade(&state));
    let (writer_tx, writer_rx) = bounded(1);
    let mut io = Box::new(Com0comConsoleIo {
        id,
        file: tempfile::tempfile().unwrap(),
        state: state.clone(),
        writer_tx: Some(writer_tx),
        writer: None,
        reader: None,
    });
    assert!(io.has_external_peer(None));
    assert!(matches!(io.mux_handle().0, MuxHandleInner::Com0com(77)));
    assert_eq!(api_call_counts(id), (0, 0));
    assert!(!writer_failed(id));
    assert!(!collect_readable(id));
    assert_eq!(io.try_write(&[]).unwrap(), 0);
    let bytes = vec![0x5a; WRITER_BUFFER_BYTES + 1];
    assert_eq!(io.try_write(&bytes).unwrap(), WRITER_BUFFER_BYTES);
    assert_eq!(io.try_write(b"full").unwrap(), 0);
    assert_eq!(writer_rx.recv().unwrap(), bytes[..WRITER_BUFFER_BYTES]);
    assert!(send_event(
        &tx,
        &state,
        ReaderEvent::Data(b"queued".to_vec())
    ));
    assert!(collect_readable(id));
    assert_eq!(
        io.wait_readable(Some(Duration::ZERO)).unwrap(),
        Readiness::Ready
    );
    let mut buffer = [0; 6];
    assert_eq!(io.read(&mut buffer, None).unwrap(), ReadOutcome::Data(6));
    assert_eq!(&buffer, b"queued");
    state.local_wake.drain();
    io.waker().wake();
    assert_eq!(
        io.wait_readable(Some(Duration::from_secs(30))).unwrap(),
        Readiness::Woken
    );
    let mux = WinWakePair::new().unwrap();
    bind_mux_waker(id, &mux).unwrap();
    assert!(state
        .mux_wake
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .upgrade()
        .is_some());
    unbind_mux_waker(id);
    assert!(state.mux_wake.lock().unwrap().is_none());
    unbind_mux_waker(999);
    assert_eq!(
        bind_mux_waker(999, &mux).unwrap_err().kind,
        PalErrorKind::NotFound
    );
    assert_eq!(api_call_counts(999), (0, 0));
    assert!(!collect_readable(999));
    assert!(!writer_failed(999));
    drop(writer_rx);
    assert_eq!(
        io.try_write(b"disconnected").unwrap_err().py_message,
        "com0com console writer 已停止"
    );
    io.writer_tx.take();
    assert_eq!(
        io.try_write(b"missing").unwrap_err().py_message,
        "com0com console writer 已關閉"
    );
    state.stopping.store(true, Ordering::SeqCst);
    assert_eq!(
        io.try_write(b"stopping").unwrap_err().kind,
        PalErrorKind::Cancelled
    );
    state.fail_writer(PalError::plain(PalErrorKind::Io, "ignored"));
    assert!(!writer_failed(id));
    state.stopping.store(false, Ordering::SeqCst);
    state.fail_writer(PalError::plain(PalErrorKind::Io, "retained"));
    assert!(writer_failed(id));
    assert_eq!(io.try_write(b"error").unwrap_err().py_message, "retained");
    // Drop 只取消自己建立的暫存檔 handle；沒有開啟或查詢 COM。
    io.close();
    assert!(state.stopping.load(Ordering::SeqCst));
    assert!(state_for(id).is_none());
    assert_eq!(api_call_counts(id), (0, 0));
    drop(state);
    let (disconnected, sender) = self::state();
    let (tx, rx) = bounded(1);
    drop(rx);
    assert!(!send_event(&tx, &disconnected, ReaderEvent::Data(vec![1])));
    drop(sender);
    let event = create_event().unwrap();
    assert_eq!(unsafe { WaitForSingleObject(event.0, 0) }, WAIT_TIMEOUT);
    println!("console 佇列與登記結果已驗證");
}
