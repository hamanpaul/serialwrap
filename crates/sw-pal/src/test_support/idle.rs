//! 閒置回歸與參考量測的 POSIX 輔助；描述元限制僅可用於隔離子程序。
use std::fs::File;
use std::path::Path;
pub use std::os::unix::net::UnixStream;

pub fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

pub fn clock_ticks_per_second() -> f64 {
    // SAFETY：sysconf 無指標參數，只讀取本程序的時鐘解析度。
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    assert!(hz > 0);
    hz as f64
}

/// 降低此子程序的 soft limit 並填滿描述元，必要時留下最後一格。
pub fn exhaust_descriptor_slots(spare: bool) -> Vec<File> {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY：傳入有效的 rlimit；呼叫端必須在隔離子程序執行。
    unsafe { assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0); }
    limit.rlim_cur = 128.min(limit.rlim_max);
    unsafe { assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limit), 0); }
    let mut held = Vec::new();
    while let Ok(file) = File::open("/dev/null") { held.push(file); }
    if spare { drop(held.pop().unwrap()); }
    held
}
