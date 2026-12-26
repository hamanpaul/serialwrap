//! issue 280／SC-40 P2、P5、P6：只用原生 loopback TCP，不開 UART。
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;
use sw_pal::console_tcp::{bind_loopback_console, bind_loopback_console_at};
#[test]
fn p2_fixed_port_and_loopback() {
    let listener = bind_loopback_console().unwrap();
    let address: SocketAddr = listener.endpoint().parse().unwrap();
    assert!(address.ip().is_loopback());
    drop(listener);
    let mut listener = bind_loopback_console_at(address.port()).unwrap();
    assert_eq!(listener.endpoint(), address.to_string());
    let _client = TcpStream::connect(address).unwrap();
    assert!(listener.accept(Duration::from_secs(30)).unwrap().is_some());
}
#[test]
fn p5_exclusive_and_p6_immediate_restart() {
    let mut listener = bind_loopback_console().unwrap();
    let address: SocketAddr = listener.endpoint().parse().unwrap();
    assert!(bind_loopback_console_at(address.port()).is_err(), "P5 不能共用 listener");
    assert!(TcpListener::bind(address).is_err());
    let client = TcpStream::connect(address).unwrap();
    let (server, _) = listener.accept(Duration::from_secs(30)).unwrap().unwrap();
    server.close();
    drop(client);
    drop(listener);
    let restarted = bind_loopback_console_at(address.port()).unwrap();
    assert_eq!(restarted.endpoint(), address.to_string(), "P6 已連線再停止也立即重綁");
}
#[cfg(windows)]
#[test]
#[ignore = "cap:windows_native"]
fn cap_windows_native__p5_exclusive_console_bind() {
    use std::os::windows::io::{AsRawSocket, FromRawSocket};
    use windows_sys::Win32::Networking::WinSock::*;
    let listener = bind_loopback_console().unwrap();
    let address: SocketAddr = listener.endpoint().parse().unwrap();
    // 嘗試用 SO_REUSEADDR 搶占；獨占 listener 必須阻止 Winsock 的重用綁定。
    let raw = unsafe { socket(i32::from(AF_INET), SOCK_STREAM, IPPROTO_TCP) };
    assert_ne!(raw, INVALID_SOCKET);
    let attacker = unsafe { TcpListener::from_raw_socket(raw as _) };
    let one = 1i32;
    unsafe { assert_eq!(setsockopt(attacker.as_raw_socket() as _, SOL_SOCKET, SO_REUSEADDR, (&one as *const i32).cast(), 4), 0); }
    let target = SOCKADDR_IN {
        sin_family: AF_INET, sin_port: address.port().to_be(),
        sin_addr: IN_ADDR { S_un: IN_ADDR_0 { S_addr: u32::from_ne_bytes([127, 0, 0, 1]) } },
        ..SOCKADDR_IN::default()
    };
    unsafe {
        assert_eq!(bind(raw, (&target as *const SOCKADDR_IN).cast(), std::mem::size_of::<SOCKADDR_IN>() as _), SOCKET_ERROR);
    }
    drop(attacker);
    p5_exclusive_and_p6_immediate_restart();
}
