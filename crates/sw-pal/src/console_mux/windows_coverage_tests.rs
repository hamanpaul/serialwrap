//! 以自建 TCP 連線驗證 Windows mux，不開啟 COM 埠。
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

struct ForeignListener {
    handle: MuxHandleInner,
    dropped: Arc<AtomicBool>,
}
impl Drop for ForeignListener {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}
impl ConsoleListener for ForeignListener {
    fn endpoint(&self) -> String {
        "測試用無 socket listener".into()
    }
    fn accept(&mut self, _: Duration) -> PalResult<Option<(Box<dyn ConsoleIo>, String)>> {
        Ok(None)
    }
    fn mux_handle(&self) -> MuxHandle {
        MuxHandle(self.handle)
    }
}

#[test]
fn invalid_handles_duplicates_and_wrong_slot_kinds_are_rejected_and_dropped() {
    let mut mux = WinConsoleMux::create().unwrap();
    for handle in [MuxHandleInner::Fake(123), MuxHandleInner::Com0com(u64::MAX)] {
        let dropped = Arc::new(AtomicBool::new(false));
        let error = mux
            .add_listener(
                1,
                Box::new(ForeignListener {
                    handle,
                    dropped: dropped.clone(),
                }),
            )
            .unwrap_err();
        assert_eq!(error.kind, PalErrorKind::Unsupported);
        assert_eq!(error.py_message, "ConsoleMux：handle 不屬於此 PAL");
        assert!(dropped.load(Ordering::SeqCst));
        assert!(mux.remove(1).is_none());
    }
    let listener = crate::console_tcp::windows::bind_at(0).unwrap();
    let endpoint = listener.endpoint();
    mux.add_listener(1, listener).unwrap();
    let dropped = Arc::new(AtomicBool::new(false));
    let error = mux
        .add_listener(
            1,
            Box::new(ForeignListener {
                handle: MuxHandleInner::Fake(123),
                dropped: dropped.clone(),
            }),
        )
        .unwrap_err();
    assert_eq!(error.kind, PalErrorKind::InvalidInput);
    assert_eq!(error.py_message, "ConsoleMux：id 1 已登記");
    assert!(dropped.load(Ordering::SeqCst));
    for id in [1, 99] {
        let error = mux.read(id, &mut [0; 1]).unwrap_err();
        assert_eq!(error.kind, PalErrorKind::NotFound);
        assert_eq!(error.py_message, format!("ConsoleMux：未登記的 io id {id}"));
        let error = mux.try_write(id, b"x").unwrap_err();
        assert_eq!(error.kind, PalErrorKind::NotFound);
        assert_eq!(error.py_message, format!("ConsoleMux：未登記的 io id {id}"));
    }
    let error = mux.accept(99).err().unwrap();
    assert_eq!(error.kind, PalErrorKind::NotFound);
    assert_eq!(error.py_message, "ConsoleMux：未登記的 listener id 99");
    match mux.remove(1) {
        Some(MuxEntry::Listener(listener)) => assert_eq!(listener.endpoint(), endpoint),
        _ => panic!("拒絕重複 id 不得覆蓋原 listener"),
    }
    assert!(mux.remove(1).is_none());
}

#[test]
fn loopback_events_payload_and_coalesced_wake_are_observed() {
    let mut mux = WinConsoleMux::create().unwrap();
    let listener = crate::console_tcp::windows::bind_at(0).unwrap();
    let endpoint = listener.endpoint().parse().unwrap();
    mux.add_listener(1, listener).unwrap();
    let mut peer = TcpStream::connect_timeout(&endpoint, Duration::from_secs(120)).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(120)))
        .unwrap();
    assert!(mux
        .wait(Duration::from_secs(120))
        .unwrap()
        .contains(&MuxEvent::Acceptable(1)));
    let (io, address) = mux.accept(1).unwrap().unwrap();
    assert_eq!(address, peer.local_addr().unwrap().to_string());
    mux.add_io(2, io).unwrap();
    assert!(mux.accept(1).unwrap().is_none());
    let error = mux.accept(2).err().unwrap();
    assert_eq!(error.kind, PalErrorKind::NotFound);
    assert_eq!(error.py_message, "ConsoleMux：未登記的 listener id 2");
    let mut buffer = [0; 4];
    assert_eq!(mux.read(2, &mut buffer).unwrap(), ReadOutcome::TimedOut);
    peer.write_all(b"read").unwrap();
    let mut count = 0;
    while count < buffer.len() {
        assert!(mux
            .wait(Duration::from_secs(120))
            .unwrap()
            .contains(&MuxEvent::Readable(2)));
        match mux.read(2, &mut buffer[count..]).unwrap() {
            ReadOutcome::Data(n) if n > 0 => count += n,
            other => panic!("可讀事件必須交回資料：{other:?}"),
        }
    }
    assert_eq!(&buffer, b"read");
    mux.set_write_interest(2, true);
    let mut count = 0;
    while count < 4 {
        assert!(mux
            .wait(Duration::from_secs(120))
            .unwrap()
            .contains(&MuxEvent::Writable(2)));
        let written = mux.try_write(2, &b"sent"[count..]).unwrap();
        assert!(written > 0);
        count += written;
    }
    mux.set_write_interest(2, false);
    peer.read_exact(&mut buffer).unwrap();
    assert_eq!(&buffer, b"sent");
    assert!(matches!(mux.remove(2), Some(MuxEntry::Io(_))));
    assert_eq!(
        peer.read(&mut buffer).unwrap_err().kind(),
        std::io::ErrorKind::ConnectionReset,
        "移出後 Drop 必須關閉連線（P5：零 linger，對端收到連線重設）"
    );
    assert!(matches!(mux.remove(1), Some(MuxEntry::Listener(_))));
    let wake = mux.waker();
    wake.wake();
    wake.wake();
    assert_eq!(
        mux.wait(Duration::from_secs(120)).unwrap(),
        vec![MuxEvent::Woken]
    );
    assert!(mux.wait(Duration::ZERO).unwrap().is_empty());
}

#[test]
fn native_and_plain_io_errors_keep_their_fields() {
    let error = map_std_io_error(std::io::Error::from_raw_os_error(10061));
    assert_eq!(error.kind, PalErrorKind::ConnectionRefused);
    assert_eq!(error.winerror, Some(10061));
    assert_eq!(error.os_code, Some(10061));
    let error = map_std_io_error(std::io::Error::other("本測試的自訂錯誤"));
    assert_eq!(error.kind, PalErrorKind::Io);
    assert_eq!(error.winerror, None);
    assert_eq!(error.py_message, "本測試的自訂錯誤");
}
