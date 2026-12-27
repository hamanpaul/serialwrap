#![cfg(target_os = "linux")]
//! 只建立測試 PTY；驗證 stdin 不回顯及還原，不開任何實體序列埠。
use std::{
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
fn read_code_child() {
    match std::env::var("SW_SHARE_TTY_TEST").ok().as_deref() {
        Some("line") => assert_eq!(sw_pal::share_client::read_code().unwrap(), "sw1:tty-canary"),
        Some("interrupt") => assert_eq!(
            sw_pal::share_client::read_code().unwrap_err().kind(),
            std::io::ErrorKind::Interrupted
        ),
        _ => (),
    }
}
fn attributes(fd: i32) -> libc::termios {
    let mut value = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(fd, &mut value) }, 0);
    value
}
fn check(mode: &str, input: &[u8]) {
    let (mut master_fd, mut slave_fd) = (-1, -1);
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let mut master = unsafe { File::from_raw_fd(master_fd) };
    let slave = unsafe { File::from_raw_fd(slave_fd) };
    let before = attributes(slave.as_raw_fd());
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "read_code_child", "--nocapture"])
        .env_clear()
        .env("SW_SHARE_TTY_TEST", mode)
        .stdin(slave.try_clone().unwrap())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while attributes(slave.as_raw_fd()).c_lflag & libc::ECHO != 0 {
        assert!(start.elapsed() < Duration::from_secs(5), "子程序未關閉回顯");
        std::thread::sleep(Duration::from_millis(5));
    }
    master.write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(attributes(slave.as_raw_fd()).c_lflag, before.c_lflag);
    let mut descriptor = libc::pollfd {
        fd: master_fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut echoed = [0; 256];
    let n = if unsafe { libc::poll(&mut descriptor, 1, 50) } > 0 {
        master.read(&mut echoed).unwrap()
    } else {
        0
    };
    for bytes in [
        &echoed[..n],
        output.stdout.as_slice(),
        output.stderr.as_slice(),
    ] {
        assert!(!String::from_utf8_lossy(bytes).contains("tty-canary"));
    }
}
#[test]
fn code_stdin_tty_disables_echo_and_restores_after_line() {
    check("line", b"sw1:tty-canary\n");
}
#[test]
fn code_stdin_tty_restores_after_ctrl_c() {
    check("interrupt", b"sw1:tty-canary\x03");
}
