//! 只使用測試自行建立的 loopback 連線。
use super::*;
use std::io::{Read, Write};

#[test]
fn loopback_listener_data_wake_eof_and_socket_errors() {
    let mut listener = bind_at(0).unwrap();
    assert!(listener.endpoint().starts_with("127.0.0.1:"));
    assert!(listener.accept(Duration::ZERO).unwrap().is_none());
    let mut peer = TcpStream::connect(listener.endpoint()).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let (mut io, address) = listener.accept(Duration::from_secs(30)).unwrap().unwrap();
    assert_eq!(address, peer.local_addr().unwrap().to_string());
    assert!(io.has_external_peer(None));
    assert!(matches!(io.mux_handle().0, MuxHandleInner::WinSocket(_)));
    assert!(matches!(
        listener.mux_handle().0,
        MuxHandleInner::WinSocket(_)
    ));
    let mut buf = [0u8; 8];
    assert_eq!(
        io.read(&mut [], Some(Duration::ZERO)).unwrap(),
        ReadOutcome::Data(0)
    );
    assert_eq!(
        io.read(&mut buf, Some(Duration::ZERO)).unwrap(),
        ReadOutcome::TimedOut
    );
    peer.write_all(b"frompeer").unwrap();
    let mut received = 0;
    while received < buf.len() {
        let ReadOutcome::Data(count) = io
            .read(&mut buf[received..], Some(Duration::from_secs(30)))
            .unwrap()
        else {
            panic!("資料尚未讀完即停止");
        };
        assert!(count > 0);
        received += count;
    }
    assert_eq!(&buf, b"frompeer");
    assert_eq!(io.try_write(b"").unwrap(), 0);
    let mut sent = 0;
    while sent < 8 {
        let count = io.try_write(&b"response"[sent..]).unwrap();
        assert!(count > 0);
        sent += count;
    }
    peer.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"response");
    io.waker().wake();
    assert_eq!(
        io.read(&mut buf, Some(Duration::from_secs(30))).unwrap(),
        ReadOutcome::Woken
    );
    peer.shutdown(std::net::Shutdown::Write).unwrap();
    assert_eq!(
        io.read(&mut buf, Some(Duration::from_secs(30))).unwrap(),
        ReadOutcome::Eof
    );
    io.close();
    // P5：accepted socket 以零 linger 關閉，對端收到的是連線重設，固定 port 才能立即重綁。
    assert_eq!(
        peer.read(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::ConnectionReset
    );
    assert_eq!(
        read_socket(INVALID_SOCKET, &mut buf).unwrap_err().winerror,
        Some(10038)
    );
    assert_eq!(
        write_socket(INVALID_SOCKET, b"x").unwrap_err().winerror,
        Some(10038)
    );
    assert!(is_would_block(&std::io::Error::from_raw_os_error(10035)));
}
