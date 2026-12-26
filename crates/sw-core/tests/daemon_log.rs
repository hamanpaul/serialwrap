//! issue 171：daemon 控制平面記錄（sw-core logger；規則 rulings v053「issue 171」表 L1～L9）。
//!
//! 每個測試名稱以列號開頭（`l2_`、`l3_`…），紅燈逐格以名稱對應。
//! logger 為行程全域狀態：所有測試先取 [`SERIAL`]，結束時還原等級並移除檔案 sink。

#![cfg(feature = "test-fakes")]

mod common;
mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use support::{ActorRig, ManagerRig, SHELL_PROFILE};
use sw_core::daemon_log::{
    self, clear_file_sink, device_change_records, install_file_sink, parse_level,
    session_change_records, set_level, Code, CodeHead, FileSink, Level, LevelSetting,
    SessionLogView, SinkOptions, LOG_FILE_NAME, MAX_RECORD_BYTES, Q, RECORDS,
};
use sw_core::dlog;
use sw_pal::fakes::clock::FakeClock;
use sw_pal::traits::{
    AppendFile, Clock, DeviceInfo, FsOps, FsRead, PalError, PalErrorKind, PalResult,
};

static SERIAL: Mutex<()> = Mutex::new(());

/// 等背景寫檔的安全上限（只在卡住時到期）。
const FLUSH_WAIT: Duration = Duration::from_secs(30);

/// 取得序列化鎖；離開時還原 WARNING 並移除檔案 sink。
struct Guard(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Drop for Guard {
    fn drop(&mut self) {
        set_level(Level::Warning);
        clear_file_sink();
        daemon_log::clear_stderr_sink();
    }
}

fn serial() -> Guard {
    let g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_level(Level::Warning);
    clear_file_sink();
    daemon_log::clear_stderr_sink();
    Guard(g)
}

fn native_fs() -> Arc<dyn FsOps> {
    sw_pal::native().fs
}

fn native_clock() -> Arc<dyn Clock> {
    sw_pal::native().clock
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// 等 sink 處理完已送出的記錄（寫檔由背景執行緒執行，讀檔或檢查提示前先等）。
fn settle(sink: &FileSink) {
    assert!(sink.flush(FLUSH_WAIT), "sink 未在 {FLUSH_WAIT:?} 內處理完記錄");
}

/// 同 [`settle`]，對象為全域 sink。
fn settle_global() {
    assert!(
        daemon_log::flush(FLUSH_WAIT),
        "全域 sink 未在 {FLUSH_WAIT:?} 內處理完記錄"
    );
}

/// 收集寫入失敗提示的出口。
fn notice_sink() -> (daemon_log::NoticeFn, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    (
        Arc::new(move |m: &str| s2.lock().unwrap().push(m.to_string())),
        seen,
    )
}

fn sink_with(
    path: PathBuf,
    fs: Arc<dyn FsOps>,
    clock: Arc<dyn Clock>,
    max: u64,
) -> (FileSink, Arc<Mutex<Vec<String>>>) {
    let (notice, seen) = notice_sink();
    let sink = FileSink::with_options(
        path,
        fs,
        clock,
        SinkOptions {
            max_bytes: max,
            notice: Some(notice),
            ..SinkOptions::default()
        },
    );
    (sink, seen)
}

/// 檢查一行記錄檔格式：`<YYYY-MM-DDTHH:MM:SS.mmm±HH:MM> <LEVEL> <body>`，回傳 `(level, body)`。
fn split_line(line: &str) -> (String, String) {
    let b = line.as_bytes();
    assert!(b.len() > 30, "記錄行過短：{line:?}");
    let ts = &line[..29];
    let digits = [
        0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18, 20, 21, 22, 24, 25, 27, 28,
    ];
    for i in digits {
        assert!(
            ts.as_bytes()[i].is_ascii_digit(),
            "時間戳格式不符：{line:?}"
        );
    }
    assert_eq!(&ts[4..5], "-", "{line:?}");
    assert_eq!(&ts[10..11], "T", "{line:?}");
    assert_eq!(&ts[19..20], ".", "{line:?}");
    assert!(matches!(&ts[23..24], "+" | "-"), "{line:?}");
    assert_eq!(&ts[26..27], ":", "{line:?}");
    assert_eq!(&line[29..30], " ", "{line:?}");
    let rest = &line[30..];
    let (lvl, body) = rest.split_once(' ').unwrap_or((rest, ""));
    (lvl.to_string(), body.to_string())
}

#[cfg(all(test, unix))]
fn mode_of(p: &Path) -> String {
    let out = std::process::Command::new("stat")
        .arg("-c")
        .arg("%a")
        .arg(p)
        .output()
        .expect("執行 stat");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[cfg(all(test, unix))]
fn chmod(p: &Path, mode: &str) {
    let ok = std::process::Command::new("chmod")
        .arg(mode)
        .arg(p)
        .status()
        .expect("執行 chmod")
        .success();
    assert!(ok, "chmod {mode} {}", p.display());
}

#[cfg(all(test, unix))]
fn is_root() -> bool {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// L2：等級解析
// ---------------------------------------------------------------------------

#[test]
fn l2_parse_level_accepts_four_names_case_insensitive() {
    let _g = serial();
    for (raw, want) in [
        ("ERROR", Level::Error),
        ("warning", Level::Warning),
        ("Info", Level::Info),
        ("debug", Level::Debug),
        ("  DEBUG  ", Level::Debug),
        ("wArNiNg", Level::Warning),
    ] {
        assert_eq!(parse_level(Some(raw)), LevelSetting::Valid(want), "{raw:?}");
    }
}

#[test]
fn l2_parse_level_empty_is_unset_and_unknown_is_invalid() {
    let _g = serial();
    for raw in [None, Some(""), Some("   "), Some("\t")] {
        assert_eq!(parse_level(raw), LevelSetting::Unset, "{raw:?}");
    }
    for raw in ["verbose", "10", "WARN", "trace", "critical", "info,debug"] {
        assert_eq!(parse_level(Some(raw)), LevelSetting::Invalid, "{raw:?}");
    }
}

#[test]
fn l2_set_level_controls_enabled() {
    let _g = serial();
    assert_eq!(daemon_log::level(), Level::Warning, "預設等級須為 WARNING");
    assert!(daemon_log::enabled(Level::Warning));
    assert!(daemon_log::enabled(Level::Error));
    assert!(!daemon_log::enabled(Level::Info));
    set_level(Level::Info);
    assert!(daemon_log::enabled(Level::Info));
    assert!(!daemon_log::enabled(Level::Debug));
    set_level(Level::Debug);
    assert!(daemon_log::enabled(Level::Debug));
    set_level(Level::Error);
    assert!(!daemon_log::enabled(Level::Warning));
    assert!(daemon_log::enabled(Level::Error));
}

// ---------------------------------------------------------------------------
// L3：檔案 sink（建立、權限、輪替、唯讀目錄、寫入失敗、並行）
// ---------------------------------------------------------------------------

#[test]
fn l3_log_path_is_state_dir_serialwrapd_log() {
    let _g = serial();
    assert_eq!(LOG_FILE_NAME, "serialwrapd.log");
    let p = daemon_log::log_path(Path::new("/x/state"));
    assert_eq!(p, PathBuf::from("/x/state/serialwrapd.log"));
}

#[test]
fn l3_record_line_format_has_timestamp_and_level() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let (sink, seen) = sink_with(path.clone(), native_fs(), native_clock(), 1 << 20);
    sink.write_record(Level::Warning, "hello world");
    settle(&sink);
    let text = read(&path);
    assert!(text.ends_with('\n'), "{text:?}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text:?}");
    let (lvl, body) = split_line(lines[0]);
    assert_eq!(lvl, "WARNING");
    assert_eq!(body, "hello world");
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(sink.notices(), 0);
}

#[test]
fn l3_multiline_body_prefixed_per_line() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let (sink, _seen) = sink_with(path.clone(), native_fs(), native_clock(), 1 << 20);
    sink.write_record(
        Level::Error,
        "Traceback (most recent call last):\n  File \"x\"\nPermissionError: y\n",
    );
    settle(&sink);
    let text = read(&path);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text:?}");
    let bodies: Vec<String> = lines
        .iter()
        .map(|l| split_line(l))
        .map(|(lv, b)| {
            assert_eq!(lv, "ERROR");
            b
        })
        .collect();
    assert_eq!(
        bodies,
        [
            "Traceback (most recent call last):",
            "  File \"x\"",
            "PermissionError: y"
        ]
    );
}

#[cfg(all(test, unix))]
#[test]
fn l3_new_file_mode_0600() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let (sink, _) = sink_with(path.clone(), native_fs(), native_clock(), 1 << 20);
    sink.write_record(Level::Warning, "x");
    settle(&sink);
    assert!(path.is_file(), "記錄檔須建立");
    assert_eq!(mode_of(&path), "600");
}

#[cfg(all(test, unix))]
#[test]
fn l3_existing_0644_file_tightened_and_appended() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    std::fs::write(&path, "old line\n").unwrap();
    chmod(&path, "644");
    let (sink, _) = sink_with(path.clone(), native_fs(), native_clock(), 1 << 20);
    sink.write_record(Level::Warning, "new");
    settle(&sink);
    assert_eq!(mode_of(&path), "600");
    let text = read(&path);
    assert!(
        text.starts_with("old line\n"),
        "既有內容須保留（append）：{text:?}"
    );
    assert!(
        text.lines()
            .nth(1)
            .map(|l| split_line(l).1 == "new")
            .unwrap_or(false),
        "{text:?}"
    );
}

#[test]
fn l3_rotation_keeps_exactly_one_generation() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let (sink, seen) = sink_with(path.clone(), native_fs(), native_clock(), 400);
    sink.allow_rotation();
    for i in 0..60 {
        sink.write_record(Level::Warning, &format!("record-{i:03}-xxxxxxxxxx"));
    }
    settle(&sink);
    let rotated = sink.rotated_path();
    assert_eq!(rotated, dir.path().join("serialwrapd.log.1"));
    assert!(
        path.is_file() && rotated.is_file(),
        "輪替後須有本代與上一代"
    );
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "只保留一代：{names:?}");
    assert!(std::fs::metadata(&path).unwrap().len() <= 400);
    assert!(std::fs::metadata(&rotated).unwrap().len() <= 400);
    // 本代最後一筆為最新記錄，上一代與本代相接。
    let cur: Vec<String> = read(&path).lines().map(|l| split_line(l).1).collect();
    let old: Vec<String> = read(&rotated).lines().map(|l| split_line(l).1).collect();
    assert_eq!(
        cur.last().map(String::as_str),
        Some("record-059-xxxxxxxxxx")
    );
    let joined: Vec<String> = old.iter().chain(cur.iter()).cloned().collect();
    let first: usize = joined[0][7..10].parse().unwrap();
    for (k, b) in joined.iter().enumerate() {
        assert_eq!(b, &format!("record-{:03}-xxxxxxxxxx", first + k));
    }
    assert!(seen.lock().unwrap().is_empty(), "輪替不得產生失敗提示");
}

#[test]
fn l3_rotation_waits_until_allowed() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let (sink, _) = sink_with(path.clone(), native_fs(), native_clock(), 200);
    for i in 0..20 {
        sink.write_record(Level::Warning, &format!("pre-lock-{i:02}-yyyyyyyy"));
    }
    settle(&sink);
    assert!(
        !sink.rotated_path().exists(),
        "取得實例鎖前不得輪替（另一個 daemon 可能正在寫同一檔）"
    );
    assert_eq!(read(&path).lines().count(), 20, "鎖前記錄不得遺失");
    sink.allow_rotation();
    sink.write_record(Level::Warning, "after-lock");
    settle(&sink);
    assert!(sink.rotated_path().is_file(), "允許後超過上限即輪替");
    assert_eq!(
        read(&path)
            .lines()
            .map(|l| split_line(l).1)
            .collect::<Vec<_>>(),
        ["after-lock"]
    );
}

#[test]
fn l3_record_capped() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let (sink, _) = sink_with(path.clone(), native_fs(), native_clock(), 1 << 20);
    sink.write_record(Level::Warning, &"z".repeat(MAX_RECORD_BYTES * 3));
    settle(&sink);
    let text = read(&path);
    assert_eq!(text.lines().count(), 1);
    assert!(
        text.len() <= MAX_RECORD_BYTES + 64,
        "單筆須截斷：{}",
        text.len()
    );
}

#[cfg(all(test, unix))]
#[test]
fn l3_readonly_dir_notice_once_and_no_file() {
    let _g = serial();
    assert!(
        !is_root(),
        "證據不足：root 下 chmod 無效，唯讀目錄路徑須以非 root 執行"
    );
    let dir = tempfile::tempdir().unwrap();
    let ro = dir.path().join("ro");
    std::fs::create_dir(&ro).unwrap();
    chmod(&ro, "555");
    let path = ro.join(LOG_FILE_NAME);
    let (sink, seen) = sink_with(path.clone(), native_fs(), native_clock(), 1 << 20);
    let t0 = Instant::now();
    for i in 0..50 {
        sink.write_record(Level::Warning, &format!("r{i}"));
    }
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "寫入失敗不得卡住呼叫端"
    );
    settle(&sink);
    chmod(&ro, "755");
    assert_eq!(
        std::fs::read_dir(&ro).unwrap().count(),
        0,
        "唯讀目錄不得留下檔案"
    );
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "失敗提示只出現一次：{seen:?}");
    assert!(seen[0].contains(&path.display().to_string()), "{seen:?}");
    assert_eq!(sink.notices(), 1);
}

#[cfg(all(test, unix))]
#[test]
fn l3_log_path_directory_is_refused_without_chmod() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    std::fs::create_dir(&path).unwrap();
    chmod(&path, "755");
    let (sink, seen) = sink_with(path.clone(), native_fs(), native_clock(), 1 << 20);
    sink.write_record(Level::Warning, "x");
    sink.write_record(Level::Warning, "y");
    settle(&sink);
    assert!(path.is_dir());
    assert_eq!(mode_of(&path), "755", "非一般檔案不得被 chmod");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// 包住原生 fs：`fail` 為真時 append 寫入回 ENOSPC 類錯誤；計數開檔次數。
struct FlakyFs {
    inner: Arc<dyn FsOps>,
    fail: Arc<AtomicBool>,
    opens: AtomicUsize,
}

struct FlakyAppend {
    inner: Box<dyn AppendFile>,
    fail: Arc<AtomicBool>,
}

impl AppendFile for FlakyAppend {
    fn write_all_flush(&mut self, b: &[u8]) -> PalResult<()> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(PalError::plain(
                PalErrorKind::Io,
                "[Errno 28] No space left on device",
            ));
        }
        self.inner.write_all_flush(b)
    }
    fn sync(&mut self) -> PalResult<()> {
        self.inner.sync()
    }
}

impl FsRead for FlakyFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> {
        self.inner.read(p)
    }
    fn exists(&self, p: &Path) -> bool {
        self.inner.exists(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        self.inner.is_dir(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        self.inner.is_file(p)
    }
    fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> {
        self.inner.list_dir(p)
    }
}

impl FsOps for FlakyFs {
    fn atomic_write(&self, p: &Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        self.inner.atomic_write(p, data, mode)
    }
    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.replace(from, to)
    }
    fn set_mode(&self, p: &Path, mode: u32) -> PalResult<()> {
        self.inner.set_mode(p, mode)
    }
    fn open_append(&self, p: &Path) -> PalResult<Box<dyn AppendFile>> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FlakyAppend {
            inner: self.inner.open_append(p)?,
            fail: self.fail.clone(),
        }))
    }
    fn open_append_private(&self, p: &Path, mode: u32) -> PalResult<(Box<dyn AppendFile>, u64)> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let (inner, size) = self.inner.open_append_private(p, mode)?;
        Ok((
            Box::new(FlakyAppend {
                inner,
                fail: self.fail.clone(),
            }),
            size,
        ))
    }
    fn file_size(&self, p: &Path) -> PalResult<Option<u64>> {
        self.inner.file_size(p)
    }
    fn remove_file_if_exists(&self, p: &Path) -> PalResult<bool> {
        self.inner.remove_file_if_exists(p)
    }
}

#[test]
fn l3_disk_write_failure_notice_once_then_recovers_after_backoff() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let fail = Arc::new(AtomicBool::new(true));
    let fs = Arc::new(FlakyFs {
        inner: native_fs(),
        fail: fail.clone(),
        opens: AtomicUsize::new(0),
    });
    let clock = FakeClock::new();
    let (sink, seen) = sink_with(path.clone(), fs.clone(), clock.clone(), 1 << 20);
    sink.write_record(Level::Warning, "lost-1");
    settle(&sink);
    let opens_after_fail = fs.opens.load(Ordering::SeqCst);
    assert!(opens_after_fail >= 1, "第一次寫入須嘗試開檔");
    for i in 0..20 {
        sink.write_record(Level::Warning, &format!("lost-backoff-{i}"));
    }
    settle(&sink);
    assert_eq!(
        fs.opens.load(Ordering::SeqCst),
        opens_after_fail,
        "退避期間不得反覆開檔（不可拖慢呼叫端）"
    );
    fail.store(false, Ordering::SeqCst);
    clock.advance(Duration::from_secs(6));
    sink.write_record(Level::Warning, "kept");
    settle(&sink);
    let text = read(&path);
    assert!(
        text.lines().any(|l| split_line(l).1 == "kept"),
        "退避後須恢復寫檔：{text:?}"
    );
    fail.store(true, Ordering::SeqCst);
    sink.write_record(Level::Warning, "lost-2");
    settle(&sink);
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "提示只出現一次：{:?}",
        seen.lock().unwrap()
    );
    assert_eq!(sink.notices(), 1);
}

#[test]
fn l3_concurrent_writers_do_not_interleave() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let (sink, _) = sink_with(path.clone(), native_fs(), native_clock(), 1 << 24);
    let sink = Arc::new(sink);
    let threads: Vec<_> = (0..8)
        .map(|t| {
            let s = sink.clone();
            std::thread::spawn(move || {
                for j in 0..300 {
                    s.write_record(Level::Warning, &format!("t{t}-{j:03}-{}", "x".repeat(40)));
                }
            })
        })
        .collect();
    for h in threads {
        h.join().unwrap();
    }
    settle(&sink);
    let text = read(&path);
    let mut per_thread: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for line in text.lines() {
        let (lvl, body) = split_line(line);
        assert_eq!(lvl, "WARNING", "{line:?}");
        let (tid, rest) = body.split_once('-').expect("記錄須完整");
        let (seq, tail) = rest.split_once('-').expect("記錄須完整");
        assert_eq!(tail, "x".repeat(40), "記錄交錯：{line:?}");
        per_thread
            .entry(tid.to_string())
            .or_default()
            .push(seq.parse().unwrap());
    }
    assert_eq!(per_thread.len(), 8);
    for (tid, seqs) in per_thread {
        assert_eq!(seqs, (0..300).collect::<Vec<_>>(), "{tid} 的記錄遺失或亂序");
    }
}

// ---------------------------------------------------------------------------
// L3：記錄檔 I/O 停住時呼叫端（RPC、RX、actor）不等待
// ---------------------------------------------------------------------------

/// 交握閘門：I/O 進入後停住，直到 `open()`。安全上限到期會自行放行並記為 `expired`，讓同步寫檔的實作
/// 以斷言失敗結束，而不是卡住整個測試。
struct Gate {
    st: Mutex<GateState>,
    cv: Condvar,
}

#[derive(Default)]
struct GateState {
    entered: bool,
    open: bool,
    expired: bool,
}

/// 閘門自行放行的安全上限。
const GATE_SAFETY: Duration = Duration::from_secs(20);
/// 呼叫端應立即返回；上限只用來把「卡住」變成斷言失敗。
const CALLER_WAIT: Duration = Duration::from_secs(10);

impl Gate {
    fn new() -> Arc<Gate> {
        Arc::new(Gate {
            st: Mutex::new(GateState::default()),
            cv: Condvar::new(),
        })
    }
    fn pass(&self) {
        let mut st = self.st.lock().unwrap();
        st.entered = true;
        self.cv.notify_all();
        let (mut st, timeout) = self
            .cv
            .wait_timeout_while(st, GATE_SAFETY, |s| !s.open)
            .unwrap();
        if timeout.timed_out() {
            st.open = true;
            st.expired = true;
        }
    }
    fn wait_entered(&self) {
        let st = self.st.lock().unwrap();
        let (st, _) = self
            .cv
            .wait_timeout_while(st, GATE_SAFETY, |s| !s.entered)
            .unwrap();
        assert!(st.entered, "記錄檔 I/O 未進入閘門");
    }
    fn open(&self) {
        self.st.lock().unwrap().open = true;
        self.cv.notify_all();
    }
    fn expired(&self) -> bool {
        self.st.lock().unwrap().expired
    }
}

/// 離開測試（含 panic）時放行，避免背景寫檔執行緒停在閘門。
struct OpenOnDrop(Arc<Gate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// 包住原生 fs：`replace`（輪替）或 append 寫入經過閘門。
struct GateFs {
    inner: Arc<dyn FsOps>,
    replace: Option<Arc<Gate>>,
    write: Option<Arc<Gate>>,
}

struct GateAppend {
    inner: Box<dyn AppendFile>,
    gate: Option<Arc<Gate>>,
}

impl AppendFile for GateAppend {
    fn write_all_flush(&mut self, b: &[u8]) -> PalResult<()> {
        if let Some(gate) = &self.gate {
            gate.pass();
        }
        self.inner.write_all_flush(b)
    }
    fn sync(&mut self) -> PalResult<()> {
        self.inner.sync()
    }
}

impl FsRead for GateFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> {
        self.inner.read(p)
    }
    fn exists(&self, p: &Path) -> bool {
        self.inner.exists(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        self.inner.is_dir(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        self.inner.is_file(p)
    }
    fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> {
        self.inner.list_dir(p)
    }
}

impl FsOps for GateFs {
    fn atomic_write(&self, p: &Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        self.inner.atomic_write(p, data, mode)
    }
    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        if let Some(gate) = &self.replace {
            gate.pass();
        }
        self.inner.replace(from, to)
    }
    fn set_mode(&self, p: &Path, mode: u32) -> PalResult<()> {
        self.inner.set_mode(p, mode)
    }
    fn open_append(&self, p: &Path) -> PalResult<Box<dyn AppendFile>> {
        Ok(Box::new(GateAppend {
            inner: self.inner.open_append(p)?,
            gate: self.write.clone(),
        }))
    }
    fn open_append_private(&self, p: &Path, mode: u32) -> PalResult<(Box<dyn AppendFile>, u64)> {
        let (inner, size) = self.inner.open_append_private(p, mode)?;
        Ok((
            Box::new(GateAppend {
                inner,
                gate: self.write.clone(),
            }),
            size,
        ))
    }
    fn file_size(&self, p: &Path) -> PalResult<Option<u64>> {
        self.inner.file_size(p)
    }
    fn remove_file_if_exists(&self, p: &Path) -> PalResult<bool> {
        self.inner.remove_file_if_exists(p)
    }
}

fn write_gated(gate: &Arc<Gate>) -> Arc<dyn FsOps> {
    Arc::new(GateFs {
        inner: native_fs(),
        replace: None,
        write: Some(gate.clone()),
    })
}

/// 在另一條執行緒執行 `f`，回傳是否在 [`CALLER_WAIT`] 內返回（閘門此時仍關著）。
fn returns_while_held(f: impl FnOnce() + Send + 'static) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        f();
        let _ = tx.send(());
    });
    rx.recv_timeout(CALLER_WAIT).is_ok()
}

#[test]
fn l3_stalled_rotation_does_not_block_caller() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let gate = Gate::new();
    let _open = OpenOnDrop(gate.clone());
    let fs = Arc::new(GateFs {
        inner: native_fs(),
        replace: Some(gate.clone()),
        write: None,
    });
    // 第一筆約 100 bytes：第二筆觸發輪替，第三筆與第二筆合計仍在上限內。
    let (sink, seen) = sink_with(path.clone(), fs, native_clock(), 120);
    sink.allow_rotation();
    let sink = Arc::new(sink);
    let caller = sink.clone();
    let returned = returns_while_held(move || {
        caller.write_record(Level::Warning, &format!("first-{}", "a".repeat(60)));
        caller.write_record(Level::Warning, "triggers-rotation");
        caller.write_record(Level::Warning, "after-rotation");
    });
    gate.wait_entered();
    assert!(returned, "輪替停住時呼叫端仍須立即返回");
    assert!(!gate.expired(), "呼叫端須在輪替放行之前返回");
    gate.open();
    settle(&sink);
    let bodies: Vec<String> = read(&path).lines().map(|l| split_line(l).1).collect();
    assert_eq!(bodies, ["triggers-rotation", "after-rotation"]);
    assert!(read(&sink.rotated_path()).contains("first-"));
    assert!(seen.lock().unwrap().is_empty(), "輪替只是較慢，不是失敗");
}

#[test]
fn l3_stalled_write_keeps_actor_and_rx_running() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let gate = Gate::new();
    let _open = OpenOnDrop(gate.clone());
    install_file_sink(Arc::new(FileSink::new(
        path.clone(),
        write_gated(&gate),
        native_clock(),
    )));
    set_level(Level::Info);
    // actor 在每次狀態轉移寫記錄：寫檔停住時仍須走到 READY，之後 RX 仍寫入 WAL mirror。
    let m = ManagerRig::single_target(SHELL_PROFILE).ready();
    gate.wait_entered();
    m.dev.push_rx(b"RX-WHILE-LOG-HELD\r\n");
    let deadline = Instant::now() + CALLER_WAIT;
    loop {
        let mirror =
            String::from_utf8_lossy(&m.wfs.contents(&m.wal.mirror_path()).unwrap_or_default())
                .into_owned();
        if mirror.contains("RX-WHILE-LOG-HELD") {
            break;
        }
        assert!(Instant::now() < deadline, "記錄檔停住時 RX 未前進");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!gate.expired(), "actor 與 RX 須在寫檔放行之前前進");
    gate.open();
    drop(m);
    settle_global();
    let text = read(&path);
    assert!(
        text.lines()
            .map(|l| split_line(l).1)
            .any(|b| b.starts_with("session_state com=COM0 ") && b.contains(" to=READY ")),
        "放行後先前的記錄仍須寫入：{text}"
    );
}

#[test]
fn l3_full_queue_drops_without_blocking_and_notices_once() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let gate = Gate::new();
    let _open = OpenOnDrop(gate.clone());
    let (sink, seen) = sink_with(path.clone(), write_gated(&gate), native_clock(), 1 << 24);
    let sink = Arc::new(sink);
    let caller = sink.clone();
    let returned = returns_while_held(move || {
        for i in 0..600 {
            caller.write_record(Level::Info, &format!("bulk-{i:03}-{}", "b".repeat(8_000)));
        }
        // 低等級記錄佔滿後，WARNING 以上仍有保留額度。
        caller.write_record(Level::Warning, "warning-kept");
    });
    assert!(returned, "佇列滿時呼叫端仍須立即返回");
    assert!(!gate.expired(), "呼叫端須在寫檔放行之前返回");
    assert_eq!(sink.notices(), 1, "佇列滿須提示一次");
    gate.open();
    settle(&sink);
    sink.write_record(Level::Warning, "after-drain");
    settle(&sink);
    let text = read(&path);
    let bulk = text.lines().filter(|l| l.contains(" INFO bulk-")).count();
    assert!(bulk > 0 && bulk < 600, "超過上限的記錄須捨棄：{bulk}");
    assert!(text.lines().any(|l| split_line(l).1 == "warning-kept"));
    assert!(text.lines().any(|l| split_line(l).1 == "after-drain"));
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "提示只出現一次：{seen:?}");
    assert!(seen[0].contains(&path.display().to_string()), "{seen:?}");
}

#[test]
fn l3_flush_is_bounded_while_write_is_held() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let gate = Gate::new();
    let _open = OpenOnDrop(gate.clone());
    let (sink, _) = sink_with(path.clone(), write_gated(&gate), native_clock(), 1 << 20);
    let sink = Arc::new(sink);
    let caller = sink.clone();
    let returned = returns_while_held(move || {
        caller.write_record(Level::Error, "held");
        assert!(
            !caller.flush(Duration::from_millis(50)),
            "寫檔停住時 flush 須於期限回報未完成"
        );
    });
    assert!(returned, "flush 不得超過期限");
    assert!(!gate.expired());
    gate.open();
    settle(&sink);
    assert_eq!(split_line(read(&path).trim_end()).1, "held");
}

#[test]
fn l3_forbid_rotation_stops_rotation() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let (sink, _) = sink_with(path.clone(), native_fs(), native_clock(), 100);
    sink.allow_rotation();
    sink.forbid_rotation();
    for i in 0..5 {
        sink.write_record(Level::Warning, &format!("released-{i}-{}", "c".repeat(60)));
    }
    settle(&sink);
    assert!(
        !sink.rotated_path().exists(),
        "釋放實例鎖後不得輪替（另一個 daemon 可能正在寫同一檔）"
    );
    assert_eq!(read(&path).lines().count(), 5);
}

// ---------------------------------------------------------------------------
// L1／L4：全域出口
// ---------------------------------------------------------------------------

#[test]
fn l1_legacy_line_also_written_to_installed_file_sink() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    install_file_sink(Arc::new(FileSink::new(
        path.clone(),
        native_fs(),
        native_clock(),
    )));
    daemon_log::line(Level::Warning, "serialwrapd: legacy warning");
    let traceback = "Traceback (most recent call last):\nValueError: x\n";
    daemon_log::fatal(traceback, traceback);
    settle_global();
    let lines: Vec<(String, String)> = read(&path).lines().map(split_line).collect();
    assert_eq!(
        lines,
        [
            (
                "WARNING".to_string(),
                "serialwrapd: legacy warning".to_string()
            ),
            (
                "ERROR".to_string(),
                "Traceback (most recent call last):".to_string()
            ),
            ("ERROR".to_string(), "ValueError: x".to_string()),
        ]
    );
}

#[test]
fn l4_dlog_writes_level_id_and_fields() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    install_file_sink(Arc::new(FileSink::new(
        path.clone(),
        native_fs(),
        native_clock(),
    )));
    set_level(Level::Info);
    dlog!(Level::Info, "daemon_lock", "lock={}", Q("/run/x.lock"));
    dlog!(Level::Debug, "rpc", "method={}", Code("health.ping"));
    dlog!(Level::Info, "daemon_stopping");
    settle_global();
    let lines: Vec<(String, String)> = read(&path).lines().map(split_line).collect();
    assert_eq!(
        lines,
        [
            (
                "INFO".to_string(),
                "daemon_lock lock=\"/run/x.lock\"".to_string()
            ),
            ("INFO".to_string(), "daemon_stopping".to_string()),
        ],
        "DEBUG 未啟用時不得寫出"
    );
}

#[test]
fn l4_session_state_and_gate_records() {
    let _g = serial();
    let base = SessionLogView {
        state: "ATTACHING",
        quiet: false,
        boot_evidence: false,
        reconfirm: false,
        bootloader: false,
        reprobe_at: None,
        reprobe_attempts: 0,
    };
    let ready = SessionLogView {
        state: "READY",
        ..base
    };
    assert_eq!(
        session_change_records("COM0", "t:COM0", &base, &ready, "LoginFinished", None, 0),
        [(
            Level::Info,
            "session_state com=COM0 sid=t:COM0 from=ATTACHING to=READY event=LoginFinished reason=-".to_string()
        )]
    );
    let rec = SessionLogView {
        state: "RECOVERING",
        ..ready
    };
    assert_eq!(
        session_change_records(
            "COM0",
            "t:COM0",
            &ready,
            &rec,
            "UartIoError",
            Some("UART_IO_ERROR: [Errno 5] read failed on root@fake"),
            0
        ),
        [(
            Level::Info,
            "session_state com=COM0 sid=t:COM0 from=READY to=RECOVERING event=UartIoError reason=UART_IO_ERROR".to_string()
        )],
        "reason 只取代碼第一段，不轉述錯誤細節"
    );
    let quiet = SessionLogView {
        quiet: true,
        reconfirm: true,
        ..ready
    };
    assert_eq!(
        session_change_records("COM0", "t:COM0", &ready, &quiet, "Data", None, 0),
        [
            (
                Level::Info,
                "session_gate com=COM0 gate=quiet action=enter event=Data".to_string()
            ),
            (
                Level::Info,
                "session_gate com=COM0 gate=reconfirm action=enter event=Data".to_string()
            ),
        ]
    );
    let boot = SessionLogView {
        boot_evidence: true,
        bootloader: true,
        ..quiet
    };
    assert_eq!(
        session_change_records("COM0", "t:COM0", &quiet, &boot, "Timer", None, 0),
        [
            (
                Level::Info,
                "session_gate com=COM0 gate=boot_evidence action=enter event=Timer".to_string()
            ),
            (
                Level::Info,
                "session_gate com=COM0 gate=bootloader action=enter event=Timer".to_string()
            ),
        ]
    );
    assert_eq!(
        session_change_records("COM0", "t:COM0", &boot, &ready, "Timer", None, 0),
        [
            (
                Level::Info,
                "session_gate com=COM0 gate=quiet action=exit event=Timer".to_string()
            ),
            (
                Level::Info,
                "session_gate com=COM0 gate=boot_evidence action=exit event=Timer".to_string()
            ),
            (
                Level::Info,
                "session_gate com=COM0 gate=reconfirm action=exit event=Timer".to_string()
            ),
            (
                Level::Info,
                "session_gate com=COM0 gate=bootloader action=exit event=Timer".to_string()
            ),
        ]
    );
    assert!(session_change_records("COM0", "t:COM0", &ready, &ready, "Data", None, 0).is_empty());
}

#[test]
fn l5_reprobe_scheduling_record_is_debug() {
    let _g = serial();
    let before = SessionLogView {
        state: "ATTACHED",
        quiet: false,
        boot_evidence: false,
        reconfirm: false,
        bootloader: false,
        reprobe_at: None,
        reprobe_attempts: 0,
    };
    let after = SessionLogView {
        reprobe_at: Some(10_000_000_000 + 3_000_000_000),
        reprobe_attempts: 1,
        ..before
    };
    assert_eq!(
        session_change_records(
            "COM2",
            "p:COM2",
            &before,
            &after,
            "OpFinished",
            None,
            10_000_000_000
        ),
        [(
            Level::Debug,
            "reprobe_scheduled com=COM2 attempt=1 in_ms=3000".to_string()
        )]
    );
}

#[test]
fn l4_device_added_removed_changed_records() {
    let _g = serial();
    let dev = |by: &str, real: &str| {
        (
            by.to_string(),
            DeviceInfo {
                usb: None,
                by_id: by.to_string(),
                real_path: real.to_string(),
                aliases: Vec::new(),
            },
        )
    };
    let prev: BTreeMap<_, _> = [
        dev("/s/by-id/A", "/dev/ttyA"),
        dev("/s/by-id/B", "/dev/ttyB"),
    ]
    .into();
    let new: BTreeMap<_, _> = [
        dev("/s/by-id/B", "/dev/ttyB9"),
        dev("/s/by-id/C", "/dev/ttyC"),
    ]
    .into();
    assert_eq!(
        device_change_records(&prev, &new),
        [
            (
                Level::Info,
                "device_removed by_id=\"/s/by-id/A\"".to_string()
            ),
            (
                Level::Info,
                "device_changed by_id=\"/s/by-id/B\" path=\"/dev/ttyB9\"".to_string()
            ),
            (
                Level::Info,
                "device_added by_id=\"/s/by-id/C\" path=\"/dev/ttyC\"".to_string()
            ),
        ]
    );
    assert!(device_change_records(&new, &new).is_empty());
}

#[test]
fn l4_manager_rig_logs_ready_transition_and_devices_without_uart_data() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    install_file_sink(Arc::new(FileSink::new(
        path.clone(),
        native_fs(),
        native_clock(),
    )));
    set_level(Level::Info);
    let m = ManagerRig::single_target(SHELL_PROFILE).ready();
    m.mgr.update_devices(&[]);
    m.wait_state("COM0", "DETACHED");
    drop(m);
    settle_global();
    let text = read(&path);
    let bodies: Vec<String> = text.lines().map(|l| split_line(l).1).collect();
    assert!(
        bodies
            .iter()
            .any(|b| b == "device_added by_id=\"/s/by-id/usb-A\" path=\"/dev/ttyOLD\""),
        "{text}"
    );
    assert!(
        bodies
            .iter()
            .any(|b| b.starts_with("session_state com=COM0 ") && b.contains(" to=READY ")),
        "{text}"
    );
    assert!(
        bodies
            .iter()
            .any(|b| b == "device_removed by_id=\"/s/by-id/usb-A\""),
        "{text}"
    );
    assert!(
        bodies
            .iter()
            .any(|b| b.starts_with("session_state com=COM0 ") && b.contains(" to=DETACHED ")),
        "{text}"
    );
    // L6：UART 內容（prompt）不得出現。
    assert!(!text.contains("root@t"), "記錄不得含 UART 資料：{text}");
}

/// 目前記錄檔中 `gate` 的進出順序（`enter`／`exit`）與觸發事件。
fn gate_actions(path: &Path, gate: &str) -> Vec<(String, String)> {
    settle_global();
    read(path)
        .lines()
        .map(|l| split_line(l).1)
        .filter(|b| b.starts_with("session_gate ") && b.contains(&format!(" gate={gate} ")))
        .map(|b| {
            let field = |k: &str| {
                b.split(' ')
                    .find_map(|kv| kv.strip_prefix(k))
                    .unwrap_or_default()
                    .to_string()
            };
            (field("action="), field("event="))
        })
        .collect()
}

fn info_sink_at(path: &Path) {
    install_file_sink(Arc::new(FileSink::new(
        path.to_path_buf(),
        native_fs(),
        native_clock(),
    )));
    set_level(Level::Info);
}

#[test]
fn l4_quiet_gate_expiry_without_rx_logs_exit() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    info_sink_at(&path);
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.inject_rx_reader_processed(b"\r\nU-Boot 2024.01 (Jan 01)\r\n");
    h.wait_for("banner 已進入 quiet", |h| {
        h.get_state()
            .get("boot_quiet_remaining_s")
            .is_some_and(|v| *v != sw_proto::pyjson::PyValue::Null)
    });
    assert_eq!(
        gate_actions(&path, "quiet"),
        [("enter".to_string(), "Data".to_string())]
    );
    // 之後沒有新的 RX，只有時間前進：180 s 視窗自然到期。
    h.advance(Duration::from_secs(182));
    let actions = gate_actions(&path, "quiet");
    assert_eq!(
        actions.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
        ["enter", "exit"],
        "quiet 自然到期須記一次退出：{actions:?}"
    );
    // 到期後第一個事件是計時器或 Tick，不是 RX。
    assert!(matches!(actions[1].1.as_str(), "Timer" | "Tick"), "{actions:?}");
}

#[test]
fn l4_boot_evidence_gate_expiry_without_rx_logs_exit() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    info_sink_at(&path);
    let h = ActorRig::new_with_controlled_clock(SHELL_PROFILE).ready();
    // 非同步 reboot：prompt 立即回來，進入開機證據等待（60 s 寬限）。
    h.dev
        .on_tx_reply(b"reboot\n", b"reboot\r\nroot@t:/# ");
    let id = h.submit_ok("reboot");
    let done = h.wait_done(&id);
    assert_eq!(done.get("status").and_then(|v| v.as_str()), Some("done"));
    // registry 先完成，OpFinished 才由 actor 處理；等 gate 狀態可見後再檢查日誌。
    h.wait_for("actor 已建立開機證據等待", |h| {
        h.get_state().get("boot_evidence_wait_remaining_s")
            .is_some_and(|v| *v != sw_proto::pyjson::PyValue::Null)
    });
    assert_eq!(
        gate_actions(&path, "boot_evidence")
            .iter()
            .map(|(a, _)| a.as_str())
            .collect::<Vec<_>>(),
        ["enter"]
    );
    // 沒有 banner，只有時間前進：寬限自然到期。
    h.advance(Duration::from_secs(62));
    let actions = gate_actions(&path, "boot_evidence");
    assert_eq!(
        actions.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
        ["enter", "exit"],
        "開機證據等待自然到期須記一次退出：{actions:?}"
    );
}

// ---------------------------------------------------------------------------
// L6：顯示輔助
// ---------------------------------------------------------------------------

#[test]
fn l6_q_quotes_escapes_and_caps() {
    let _g = serial();
    assert_eq!(Q("/dev/ttyA").to_string(), "\"/dev/ttyA\"");
    assert_eq!(
        Q("a\"b\\c\nd\re\tf\u{1b}").to_string(),
        "\"a\\\"b\\\\c\\nd\\re\\tf\\x1b\""
    );
    let long = "y".repeat(1000);
    let shown = Q(&long).to_string();
    assert!(shown.chars().count() <= 260, "{}", shown.len());
    assert!(shown.ends_with("…\""), "{shown}");
}

#[test]
fn l6_code_filters_and_caps() {
    let _g = serial();
    assert_eq!(Code("command.submit").to_string(), "command.submit");
    assert_eq!(Code("").to_string(), "-");
    assert_eq!(Code("a b\nc").to_string(), "a?b?c");
    assert_eq!(Code(&"m".repeat(200)).to_string().len(), 64);
    assert_eq!(
        CodeHead("PROMPT_TIMEOUT: got 'root@x'").to_string(),
        "PROMPT_TIMEOUT"
    );
    assert_eq!(CodeHead("LOGIN_FAILED").to_string(), "LOGIN_FAILED");
    assert_eq!(CodeHead("").to_string(), "-");
}

// ---------------------------------------------------------------------------
// L9：契約與原始碼一致
// ---------------------------------------------------------------------------

/// 讀 `contracts/daemon_logging.yaml` 的 `rust_records` 區段：回 `(revision, [(id, level)], 區段全文)`。
fn contract_rust_records() -> (u32, Vec<(String, String)>, String) {
    let text = std::fs::read_to_string(common::repo_path("contracts/daemon_logging.yaml")).unwrap();
    let revision = text
        .lines()
        .find_map(|l| l.strip_prefix("revision:"))
        .map(|v| v.trim().parse().unwrap())
        .unwrap();
    let mut section = String::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with("rust_records:") {
            inside = true;
        } else if inside && !line.is_empty() && !line.starts_with(' ') && !line.starts_with('#') {
            break;
        }
        if inside {
            section.push_str(line);
            section.push('\n');
        }
    }
    let mut out = Vec::new();
    let mut id: Option<String> = None;
    for line in section.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("- id:") {
            id = Some(v.trim().to_string());
        } else if let Some(v) = t.strip_prefix("level:") {
            if let Some(i) = id.take() {
                out.push((i, v.trim().to_string()));
            }
        }
    }
    (revision, out, section)
}

#[test]
fn l9_contract_revision_and_records_match_registry() {
    let _g = serial();
    let (revision, records, section) = contract_rust_records();
    assert!(
        revision >= 2,
        "新增 rust_records 須推進 revision：{revision}"
    );
    let want: Vec<(String, String)> = RECORDS
        .iter()
        .map(|r| (r.id.to_string(), r.level.as_str().to_string()))
        .collect();
    assert!(!want.is_empty(), "RECORDS 不得為空");
    assert_eq!(
        records, want,
        "contracts/daemon_logging.yaml rust_records 須與 RECORDS 逐筆一致"
    );
    assert!(
        section.contains("journal"),
        "須註明 systemd 模式寫入 journal"
    );
}

#[test]
fn l9_required_records_registered_with_rule_levels() {
    let _g = serial();
    let level_of = |id: &str| RECORDS.iter().find(|r| r.id == id).map(|r| r.level);
    for id in [
        "daemon_start",
        "daemon_lock",
        "daemon_listening",
        "daemon_stopping",
        "daemon_stop",
        "session_state",
        "session_gate",
        "device_added",
        "device_removed",
        "device_changed",
    ] {
        assert_eq!(level_of(id), Some(Level::Info), "L4 {id}");
    }
    for id in [
        "rpc",
        "rpc_conn_open",
        "rpc_conn_close",
        "reprobe_scheduled",
    ] {
        assert_eq!(level_of(id), Some(Level::Debug), "L5 {id}");
    }
    assert_eq!(level_of("log_level_invalid"), Some(Level::Warning), "L2");
}

/// 掃 `dir` 下所有 `.rs` 的 `dlog!(Level::X, "id"`。
fn scan_dlog(dir: &Path, out: &mut Vec<(String, String, String)>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            scan_dlog(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            let src = std::fs::read_to_string(&p).unwrap();
            let mut rest = src.as_str();
            while let Some(at) = rest.find("dlog!(") {
                rest = &rest[at + 6..];
                let args: String = rest.chars().take(200).collect();
                let args = args.trim_start();
                let Some(after) = args.find("Level::").map(|i| &args[i + 7..]) else {
                    continue;
                };
                let lvl: String = after
                    .chars()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .collect();
                let Some(q) = after.find('"') else { continue };
                let id: String = after[q + 1..].chars().take_while(|c| *c != '"').collect();
                if lvl == "X" {
                    continue; // 本檔註解範例
                }
                out.push((p.display().to_string(), lvl, id));
            }
        }
    }
}

#[test]
fn l9_every_dlog_call_uses_registered_id_and_level() {
    let _g = serial();
    let mut found = Vec::new();
    for crate_dir in ["crates/sw-core/src", "crates/sw-daemon/src"] {
        scan_dlog(&common::repo_path(crate_dir), &mut found);
    }
    assert!(!found.is_empty(), "產品碼須有 dlog! 記錄點");
    for (file, lvl, id) in &found {
        let spec = RECORDS.iter().find(|r| r.id == id.as_str());
        let Some(spec) = spec else {
            panic!("{file}：dlog! id {id:?} 未登記於 RECORDS");
        };
        let want = match spec.level {
            Level::Debug => "Debug",
            Level::Info => "Info",
            Level::Warning => "Warning",
            Level::Error => "Error",
        };
        assert_eq!(lvl, want, "{file}：{id} 的等級與 RECORDS 不符");
    }
    let daemon_log_src =
        std::fs::read_to_string(common::repo_path("crates/sw-core/src/daemon_log.rs")).unwrap();
    for r in RECORDS {
        let used = found.iter().any(|(_, _, id)| id == r.id)
            || daemon_log_src.matches(&format!("\"{}\"", r.id)).count() >= 2;
        assert!(used, "RECORDS 的 {} 沒有任何記錄點", r.id);
    }
}

#[test]
fn l2_level_roundtrip_and_path_accessor() {
    let _g = serial();
    for lvl in [Level::Debug, Level::Info, Level::Warning, Level::Error] {
        set_level(lvl);
        assert_eq!(daemon_log::level(), lvl);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let sink = FileSink::new(path.clone(), native_fs(), native_clock());
    assert_eq!(sink.path(), path.as_path());
}

#[test]
fn l3_emit_escapes_newlines_and_truncates_utf8_boundaries() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let sink = Arc::new(FileSink::new(path.clone(), native_fs(), native_clock()));
    install_file_sink(sink.clone());
    set_level(Level::Info);

    // emit 內含換行與回車須轉義為單行
    daemon_log::emit(Level::Info, "daemon_start", format_args!("a\nb\rc"));
    // emit 與 format_lines 對超過 8192 bytes 的多字節 UTF-8 須在字元邊界安全截斷
    let wide = "中".repeat(MAX_RECORD_BYTES);
    daemon_log::emit(Level::Info, "daemon_start", format_args!("v={wide}"));
    sink.write_record(Level::Warning, &format!("x{wide}"));
    settle(&sink);

    let text = read(&path);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "三筆皆須維持單行：{lines:?}");
    assert_eq!(split_line(lines[0]), ("INFO".to_string(), "daemon_start a\\nb\\rc".to_string()));
    let (lvl1, body1) = split_line(lines[1]);
    assert_eq!(lvl1, "INFO");
    assert!(body1.starts_with("daemon_start v=中"));
    assert!(body1.len() <= MAX_RECORD_BYTES, "record 截斷上限：{}", body1.len());
    let (lvl2, body2) = split_line(lines[2]);
    assert_eq!(lvl2, "WARNING");
    assert!(body2.starts_with("x中"));
    assert!(body2.len() <= MAX_RECORD_BYTES, "format_lines 截斷上限：{}", body2.len());
}

#[test]
fn l3_writer_panic_is_contained_and_queue_overflow_drops_low_level_first() {
    let _g = serial();
    // 1. 寫檔執行緒內 FsOps panic 須被 catch_unwind 攔住、提示一次，退避後恢復寫檔
    struct PanicOnceFs {
        inner: Arc<dyn FsOps>,
        should_panic: AtomicBool,
    }
    impl FsRead for PanicOnceFs {
        fn read(&self, p: &Path) -> PalResult<Vec<u8>> { self.inner.read(p) }
        fn exists(&self, p: &Path) -> bool { self.inner.exists(p) }
        fn is_dir(&self, p: &Path) -> bool { self.inner.is_dir(p) }
        fn is_file(&self, p: &Path) -> bool { self.inner.is_file(p) }
        fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> { self.inner.list_dir(p) }
    }
    impl FsOps for PanicOnceFs {
        fn atomic_write(&self, p: &Path, d: &[u8], m: Option<u32>) -> PalResult<()> {
            self.inner.atomic_write(p, d, m)
        }
        fn set_mode(&self, p: &Path, m: u32) -> PalResult<()> { self.inner.set_mode(p, m) }
        fn open_append(&self, p: &Path) -> PalResult<Box<dyn AppendFile>> { self.inner.open_append(p) }
        fn open_append_private(&self, p: &Path, mode: u32) -> PalResult<(Box<dyn AppendFile>, u64)> {
            if self.should_panic.swap(false, Ordering::SeqCst) {
                panic!("測試注入 open_append_private panic");
            }
            self.inner.open_append_private(p, mode)
        }
        fn file_size(&self, p: &Path) -> PalResult<Option<u64>> { self.inner.file_size(p) }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let clock = FakeClock::new();
    let fs = Arc::new(PanicOnceFs {
        inner: native_fs(),
        should_panic: AtomicBool::new(true),
    });
    let (sink, seen) = sink_with(path.clone(), fs, clock.clone(), 1 << 20);
    sink.write_record(Level::Warning, "triggers-panic");
    settle(&sink);
    let notices = seen.lock().unwrap().clone();
    assert_eq!(notices.len(), 1, "panic 須提示一次：{notices:?}");
    assert!(notices[0].contains("寫入時發生內部錯誤"), "{notices:?}");
    clock.advance(Duration::from_secs(6));
    sink.write_record(Level::Warning, "after-panic-recovered");
    settle(&sink);
    assert!(
        read(&path).lines().any(|l| split_line(l).1 == "after-panic-recovered"),
        "退避後寫檔執行緒須持續運作"
    );

    // 2. 寫檔停住且佇列灌滿超過 LOW_LEVEL_QUEUE_BYTES（3/4 MAX_QUEUE_BYTES）：低等級（INFO）先被捨棄並提示一次，
    //    之後連續寫入總量遠超殘餘空間、但小於預留 1/4 額度的 WARNING 須全數落檔，而追加的 INFO 仍須被捨棄。
    let dir2 = tempfile::tempdir().unwrap();
    let path2 = dir2.path().join(LOG_FILE_NAME);
    let gate = Gate::new();
    let _open = OpenOnDrop(gate.clone());
    let (sink2, seen2) = sink_with(path2.clone(), write_gated(&gate), native_clock(), 1 << 24);
    sink2.write_record(Level::Warning, "block-writer");
    gate.wait_entered();
    let big = "i".repeat(4000);
    for _ in 0..260 {
        sink2.write_record(Level::Info, &big);
    }
    assert_eq!(sink2.notices(), 1, "INFO 超過 3/4 佇列上限須捨棄並提示一次");
    assert!(
        seen2.lock().unwrap().iter().any(|m| m.contains("佇列已滿")),
        "{:?}",
        seen2.lock().unwrap()
    );
    // 40 筆 × ~4000 bytes ≈ 160 KiB：遠大於 LOW_LEVEL_QUEUE_BYTES 殘餘空間（< 4 KiB），且落在預留的 256 KiB 額度內。
    let warn_pad = "w".repeat(3970);
    for i in 0..40 {
        sink2.write_record(Level::Warning, &format!("reserved-warning-{i:02}-{warn_pad}"));
    }
    sink2.write_record(Level::Info, "info-still-dropped-in-warning-reserve");
    assert_eq!(sink2.notices(), 1, "預留額度內的 WARNING 不得觸發新的提示");
    gate.open();
    settle(&sink2);
    let content = read(&path2);
    let bodies: Vec<String> = content.lines().map(|l| split_line(l).1).collect();
    let landed_big_info = bodies.iter().filter(|b| b.as_str() == big).count();
    assert!(landed_big_info < 260, "超額 INFO 須被捨棄，實際落檔 {landed_big_info}");
    assert!(
        !bodies.iter().any(|b| b == "info-still-dropped-in-warning-reserve"),
        "超過 LOW_LEVEL_QUEUE_BYTES 後的 INFO 仍須被捨棄"
    );
    for i in 0..40 {
        let prefix = format!("reserved-warning-{i:02}-");
        assert!(
            bodies.iter().any(|b| b.starts_with(&prefix)),
            "預留給 WARNING 的 1/4 佇列額度須完整保留第 {i} 筆高優先級記錄"
        );
    }
}

// ---------------------------------------------------------------------------
// F1（FR-io-01）：單一步驟開檔——不取代、不截斷、拒寫符號連結與非一般檔案、輪替照舊
// ---------------------------------------------------------------------------

/// 交錯首次開檔用包裝：落敗者在首次開檔流程中停在 `gate`，等勝方完成首寫後再續行。
struct RaceOpenFs {
    inner: Arc<dyn FsOps>,
    gate: Arc<Gate>,
    tripped: AtomicBool,
    atomic_writes: AtomicUsize,
}

impl RaceOpenFs {
    fn new(inner: Arc<dyn FsOps>, gate: Arc<Gate>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            gate,
            tripped: AtomicBool::new(false),
            atomic_writes: AtomicUsize::new(0),
        })
    }

    fn pause_once(&self) {
        if !self.tripped.swap(true, Ordering::SeqCst) {
            self.gate.pass();
        }
    }
}

impl FsRead for RaceOpenFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> {
        self.inner.read(p)
    }
    fn exists(&self, p: &Path) -> bool {
        let ex = self.inner.exists(p);
        if !ex {
            self.pause_once();
        }
        ex
    }
    fn is_dir(&self, p: &Path) -> bool {
        self.inner.is_dir(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        self.inner.is_file(p)
    }
    fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> {
        self.inner.list_dir(p)
    }
}

impl FsOps for RaceOpenFs {
    fn atomic_write(&self, p: &Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        self.atomic_writes.fetch_add(1, Ordering::SeqCst);
        self.inner.atomic_write(p, data, mode)
    }
    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.replace(from, to)
    }
    fn set_mode(&self, p: &Path, mode: u32) -> PalResult<()> {
        self.inner.set_mode(p, mode)
    }
    fn open_append(&self, p: &Path) -> PalResult<Box<dyn AppendFile>> {
        self.inner.open_append(p)
    }
    fn open_append_private(&self, p: &Path, mode: u32) -> PalResult<(Box<dyn AppendFile>, u64)> {
        self.pause_once();
        self.inner.open_append_private(p, mode)
    }
    fn file_size(&self, p: &Path) -> PalResult<Option<u64>> {
        self.inner.file_size(p)
    }
    fn remove_file_if_exists(&self, p: &Path) -> PalResult<bool> {
        self.inner.remove_file_if_exists(p)
    }
}

/// F1(a)：兩個 sink 交錯首次開檔；落敗者退出後，勝方先寫與續寫的內容仍須都在正式路徑。
#[test]
fn f1_interleaved_first_open_keeps_winner_records_at_official_path() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let gate = Gate::new();
    let _open = OpenOnDrop(gate.clone());
    let loser_fs = RaceOpenFs::new(native_fs(), gate.clone());
    let (loser, loser_seen) = sink_with(path.clone(), loser_fs.clone(), native_clock(), 1 << 20);
    let (winner, winner_seen) = sink_with(path.clone(), native_fs(), native_clock(), 1 << 20);

    // 落敗者先開始開檔，看到尚未建檔後停在閘門。
    loser.write_record(Level::Info, "loser-start");
    gate.wait_entered();

    // 勝方此時建檔並寫入第一筆記錄（模擬取得實例鎖的 daemon）。
    winner.write_record(Level::Info, "winner-before");
    settle(&winner);

    // 放行落敗者完成寫入並退出（模擬收到 DAEMON_ALREADY_RUNNING 後結束）。
    gate.open();
    settle(&loser);
    drop(loser);

    // 勝方以既有的常駐 handle 繼續寫入。
    winner.write_record(Level::Info, "winner-after");
    settle(&winner);

    let bodies: Vec<String> = read(&path).lines().map(|l| split_line(l).1).collect();
    assert!(
        bodies.iter().any(|b| b == "winner-before"),
        "勝方先寫的記錄不應被落敗者覆蓋遺失：{bodies:?}"
    );
    assert!(
        bodies.iter().any(|b| b == "winner-after"),
        "落敗者退出後，勝方續寫的記錄仍須落在正式路徑：{bodies:?}"
    );
    assert!(
        bodies.iter().any(|b| b == "loser-start"),
        "落敗者在退出前寫入的記錄也應保留：{bodies:?}"
    );
    assert_eq!(
        loser_fs.atomic_writes.load(Ordering::SeqCst),
        0,
        "開檔不得走 atomic_write 覆蓋路徑"
    );
    assert!(winner_seen.lock().unwrap().is_empty());
    assert!(loser_seen.lock().unwrap().is_empty());
}

/// F1(b)：既有檔內容保留、不取代 inode、不截斷。
#[test]
fn f1_existing_file_preserved_without_replace_or_truncate() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let prefix = "preexisting-line-1\npreexisting-line-2\n";
    std::fs::write(&path, prefix).unwrap();
    #[cfg(all(test, unix))]
    let inode_before = {
        let out = std::process::Command::new("stat")
            .arg("-c")
            .arg("%i")
            .arg(&path)
            .output()
            .expect("執行 stat");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    let gate = Gate::new();
    gate.open();
    let fs = RaceOpenFs::new(native_fs(), gate);
    let (sink, seen) = sink_with(path.clone(), fs.clone(), native_clock(), 1 << 20);
    sink.write_record(Level::Warning, "appended-after-existing");
    settle(&sink);

    let text = read(&path);
    assert!(
        text.starts_with(prefix),
        "既有檔內容必須完整保留：{text:?}"
    );
    let tail_lines: Vec<String> = text[prefix.len()..]
        .lines()
        .map(|l| split_line(l).1)
        .collect();
    assert_eq!(tail_lines, ["appended-after-existing"]);
    assert_eq!(fs.atomic_writes.load(Ordering::SeqCst), 0);
    assert!(seen.lock().unwrap().is_empty());
    #[cfg(all(test, unix))]
    {
        let out = std::process::Command::new("stat")
            .arg("-c")
            .arg("%i")
            .arg(&path)
            .output()
            .expect("執行 stat");
        let inode_after = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert_eq!(inode_after, inode_before, "既有檔不得被替換為新 inode");
        assert_eq!(mode_of(&path), "600");
    }
}

/// F1(c)：符號連結（含懸空與指向既有檔）與 FIFO 等非一般檔案一律拒絕，不動目標並照契約提示一次。
#[cfg(all(test, unix))]
#[test]
fn f1_symlink_and_non_regular_refused_with_contract_notice() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();

    // (1) 懸空符號連結：不得被 atomic_write 替換，也不得建立目標檔。
    let dangling_target = dir.path().join("dangling-target.txt");
    let dangling_link = dir.path().join("dangling.log");
    assert!(std::process::Command::new("ln")
        .arg("-s")
        .arg(&dangling_target)
        .arg(&dangling_link)
        .status()
        .expect("執行 ln -s")
        .success());
    let (sink1, seen1) = sink_with(dangling_link.clone(), native_fs(), native_clock(), 1 << 20);
    sink1.write_record(Level::Warning, "must-not-write");
    sink1.write_record(Level::Warning, "must-not-write-2");
    settle(&sink1);
    assert!(
        !dangling_target.exists(),
        "懸空符號連結的目標檔不得被建立"
    );
    assert!(
        std::fs::symlink_metadata(&dangling_link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "懸空符號連結不得被覆蓋為一般檔案"
    );
    let notices1 = seen1.lock().unwrap().clone();
    assert_eq!(notices1.len(), 1, "應照契約只提示一次：{notices1:?}");
    assert!(
        notices1[0].starts_with("serialwrapd: 無法寫入記錄檔 ")
            && notices1[0].contains(&dangling_link.display().to_string()),
        "提示格式須符合契約：{notices1:?}"
    );

    // (2) 指向既有一般檔的符號連結：目標內容與權限皆不動，照契約提示一次。
    let victim = dir.path().join("victim.txt");
    std::fs::write(&victim, "untouched\n").unwrap();
    chmod(&victim, "644");
    let live_link = dir.path().join("live.log");
    assert!(std::process::Command::new("ln")
        .arg("-s")
        .arg(&victim)
        .arg(&live_link)
        .status()
        .expect("執行 ln -s")
        .success());
    let (sink2, seen2) = sink_with(live_link.clone(), native_fs(), native_clock(), 1 << 20);
    sink2.write_record(Level::Warning, "must-not-follow");
    settle(&sink2);
    assert_eq!(read(&victim), "untouched\n", "符號連結目標內容不得被寫入");
    assert_eq!(mode_of(&victim), "644", "符號連結目標權限不得被改動");
    assert!(std::fs::symlink_metadata(&live_link)
        .unwrap()
        .file_type()
        .is_symlink());
    let notices2 = seen2.lock().unwrap().clone();
    assert_eq!(notices2.len(), 1, "{notices2:?}");
    assert!(notices2[0].starts_with("serialwrapd: 無法寫入記錄檔 "));

    // (3) FIFO（非一般檔案且無讀取端）：必須立即拒絕且不阻塞，照契約提示一次。
    let fifo = dir.path().join("pipe.log");
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("執行 mkfifo")
        .success());
    let (sink3, seen3) = sink_with(fifo.clone(), native_fs(), native_clock(), 1 << 20);
    sink3.write_record(Level::Warning, "must-not-block-fifo");
    settle(&sink3);
    assert!(!std::fs::symlink_metadata(&fifo).unwrap().file_type().is_file());
    let notices3 = seen3.lock().unwrap().clone();
    assert_eq!(notices3.len(), 1, "{notices3:?}");
    assert!(notices3[0].starts_with("serialwrapd: 無法寫入記錄檔 "));
}

/// F1(d)：單一步驟開檔後，輪替行為與新檔權限照舊。
#[test]
fn f1_rotation_still_works_and_preserves_0600() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let (sink, seen) = sink_with(path.clone(), native_fs(), native_clock(), 240);
    sink.allow_rotation();
    for i in 0..30 {
        sink.write_record(Level::Warning, &format!("rot-{i:02}-xxxxxxxxxx"));
    }
    settle(&sink);
    let rotated = sink.rotated_path();
    assert!(path.is_file() && rotated.is_file());
    assert!(seen.lock().unwrap().is_empty());
    let cur: Vec<String> = read(&path).lines().map(|l| split_line(l).1).collect();
    let old: Vec<String> = read(&rotated).lines().map(|l| split_line(l).1).collect();
    assert_eq!(cur.last().map(String::as_str), Some("rot-29-xxxxxxxxxx"));
    let joined: Vec<String> = old.iter().chain(cur.iter()).cloned().collect();
    let first: usize = joined[0][4..6].parse().unwrap();
    for (k, b) in joined.iter().enumerate() {
        assert_eq!(b, &format!("rot-{:02}-xxxxxxxxxx", first + k));
    }
    #[cfg(all(test, unix))]
    {
        assert_eq!(mode_of(&path), "600");
        assert_eq!(mode_of(&rotated), "600");
    }
}

// ---------------------------------------------------------------------------
// F4（FR-io-04）：stderr 獨立有界非同步寫入（丟棄計數、恢復補行、檔案滿載隔離、fatal 順序）
// ---------------------------------------------------------------------------

#[test]
fn f4_stderr_sink_drops_when_blocked_and_reports_exact_count_on_recovery() {
    let _g = serial();
    let gate = Gate::new();
    let _open = OpenOnDrop(gate.clone());
    let out = Arc::new(Mutex::new(Vec::<String>::new()));
    let gate_w = gate.clone();
    let out_w = out.clone();
    let first_only = Arc::new(AtomicBool::new(false));
    let first_w = first_only.clone();
    // 佇列上限 512 bytes（INFO／DEBUG 上限 384 bytes），足以容納少數行並讓後續行明確丟棄。
    let sink = Arc::new(daemon_log::StderrSink::with_writer(
        Arc::new(move |bytes: &[u8]| {
            if !first_w.swap(true, Ordering::SeqCst) {
                gate_w.pass();
            }
            out_w
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(bytes).into_owned());
        }),
        512,
    ));

    // 第一筆會停在寫入閘門；呼叫端隨即塞入 40 筆 DEBUG 記錄，不得阻塞。
    let s = sink.clone();
    let returned = returns_while_held(move || {
        s.write_line(Level::Debug, "DEBUG first\n".to_string());
        for i in 0..40 {
            s.write_line(
                Level::Debug,
                format!("DEBUG bulk-{i:02}-{}\n", "x".repeat(40)),
            );
        }
    });
    gate.wait_entered();
    assert!(returned, "stderr 寫入停住時呼叫端不得阻塞");
    assert!(!gate.expired());
    assert!(
        !sink.flush(Duration::from_millis(30)),
        "stderr 仍卡住時 flush 須於期限返回 false"
    );

    // 放行恢復寫入並沖刷。
    gate.open();
    assert!(sink.flush(FLUSH_WAIT), "恢復後 flush 須完成");
    let lines = out.lock().unwrap().clone();
    let kept_bulk = lines
        .iter()
        .filter(|l| l.starts_with("DEBUG bulk-"))
        .count();
    let expected_dropped = 40usize - kept_bulk;
    assert!(expected_dropped > 0, "必須確實觸發丟棄：{lines:?}");
    let drop_line = lines
        .iter()
        .find(|l| l.contains("已捨棄"))
        .unwrap_or_else(|| panic!("恢復後必須補一行丟棄計數：{lines:?}"));
    assert!(
        drop_line.contains(&format!("已捨棄 {expected_dropped} 行")),
        "丟棄計數須與實際捨棄筆數一致（預期 {expected_dropped}）：{drop_line:?}"
    );

    // Drop 後寫入執行緒須自然結束，不得永久殘留（以 write_fn 持有的弱參考判定）。
    let weak = Arc::downgrade(&out);
    drop(out);
    drop(sink);
    let deadline = Instant::now() + FLUSH_WAIT;
    while weak.strong_count() > 0 {
        assert!(
            Instant::now() < deadline,
            "StderrSink 釋放後 daemon-stderr 執行緒未在期限內結束"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// V053-bbf36f6-4：丟棄提示行寫在第一筆被捨棄的行原本的位置——丟棄前已入佇的行先寫完才寫提示，
/// 丟棄之後才入佇的行排在提示之後。
#[test]
fn f4_stderr_drop_notice_written_at_position_of_first_dropped_line() {
    let _g = serial();
    let gate = Gate::new();
    let _open = OpenOnDrop(gate.clone());
    let out = Arc::new(Mutex::new(Vec::<String>::new()));
    let gate_w = gate.clone();
    let out_w = out.clone();
    let first_only = Arc::new(AtomicBool::new(false));
    let first_w = first_only.clone();
    // 上限 512 bytes：WARNING 以上可用 512、INFO／DEBUG 只能用到 384，故 DEBUG 先被丟、之後的 WARNING 仍可入佇。
    let sink = daemon_log::StderrSink::with_writer(
        Arc::new(move |bytes: &[u8]| {
            if !first_w.swap(true, Ordering::SeqCst) {
                gate_w.pass();
            }
            out_w
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(bytes).into_owned());
        }),
        512,
    );

    // 第一筆停在寫入閘門（已出佇），之後的行全留在佇列。
    sink.write_line(Level::Warning, "WARNING first\n".to_string());
    gate.wait_entered();
    for i in 0..40 {
        sink.write_line(Level::Debug, format!("DEBUG bulk-{i:02}-{}\n", "x".repeat(40)));
    }
    sink.write_line(Level::Warning, "WARNING after-drop\n".to_string());

    gate.open();
    assert!(sink.flush(FLUSH_WAIT), "恢復後 flush 須完成");
    assert!(!gate.expired());
    let lines = out.lock().unwrap().clone();
    let kept: Vec<&String> = lines.iter().filter(|l| l.starts_with("DEBUG bulk-")).collect();
    assert!(!kept.is_empty() && kept.len() < 40, "須有保留也有丟棄：{lines:?}");
    let mut expected: Vec<String> = vec!["WARNING first\n".to_string()];
    expected.extend(kept.iter().map(|l| (*l).clone()));
    expected.push(format!(
        "serialwrapd: stderr 寫入阻塞，已捨棄 {} 行診斷記錄\n",
        40 - kept.len()
    ));
    expected.push("WARNING after-drop\n".to_string());
    assert_eq!(lines, expected, "提示行須排在丟棄前已入佇的行之後、丟棄後入佇的行之前");
}

#[test]
fn f4_file_sink_full_queue_notice_does_not_block_caller_when_stderr_stalled() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let file_gate = Gate::new();
    let _open_f = OpenOnDrop(file_gate.clone());
    let err_gate = Gate::new();
    let _open_e = OpenOnDrop(err_gate.clone());
    let err_out = Arc::new(Mutex::new(Vec::<String>::new()));

    let eg = err_gate.clone();
    let eo = err_out.clone();
    let err_sink = Arc::new(daemon_log::StderrSink::with_writer(
        Arc::new(move |bytes: &[u8]| {
            eg.pass();
            eo.lock()
                .unwrap()
                .push(String::from_utf8_lossy(bytes).into_owned());
        }),
        4096,
    ));
    daemon_log::install_stderr_sink(err_sink);
    // 先把 stderr 寫入執行緒卡在閘門。
    daemon_log::line(Level::Warning, "occupy-stderr");
    err_gate.wait_entered();

    // 不給自訂 notice（走預設 stderr 路徑）：塞滿 FileSink 佇列觸發 notify，呼叫端仍不得被塞住的 stderr 擋住。
    let fsink = Arc::new(FileSink::new(
        path.clone(),
        write_gated(&file_gate),
        native_clock(),
    ));
    let f = fsink.clone();
    let returned = returns_while_held(move || {
        for i in 0..600 {
            f.write_record(Level::Info, &format!("f4-fill-{i:03}-{}", "y".repeat(8_000)));
        }
    });
    assert!(
        returned,
        "FileSink 滿載觸發預設 stderr 提示時，不得在呼叫端同步寫入已塞滿的 stderr"
    );
    assert!(!err_gate.expired());
    assert!(!file_gate.expired());
    assert_eq!(fsink.notices(), 1);

    err_gate.open();
    file_gate.open();
    assert!(fsink.flush(FLUSH_WAIT));
    assert!(daemon_log::flush(FLUSH_WAIT));
    let _ = daemon_log::clear_stderr_sink();
    let lines = err_out.lock().unwrap().clone();
    assert!(
        lines.iter().any(|l| l.contains("無法寫入記錄檔")),
        "恢復後滿載提示須出現在 stderr：{lines:?}"
    );
}

#[test]
fn f4_fatal_flushes_preceding_stderr_lines_before_sync_fatal_text() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LOG_FILE_NAME);
    let out = Arc::new(Mutex::new(Vec::<String>::new()));
    let out_w = out.clone();
    let err_sink = Arc::new(daemon_log::StderrSink::with_writer(
        Arc::new(move |bytes: &[u8]| {
            out_w
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(bytes).into_owned());
        }),
        4096,
    ));
    daemon_log::install_stderr_sink(err_sink);
    install_file_sink(Arc::new(FileSink::new(
        path.clone(),
        native_fs(),
        native_clock(),
    )));

    daemon_log::line(Level::Warning, "serialwrapd: no profiles loaded");
    daemon_log::fatal(
        "serialwrapd: DAEMON_ALREADY_RUNNING\n",
        "serialwrapd: DAEMON_ALREADY_RUNNING",
    );
    let _ = daemon_log::clear_stderr_sink();
    let _ = clear_file_sink();

    let lines = out.lock().unwrap().clone();
    assert_eq!(
        lines,
        [
            "serialwrapd: no profiles loaded\n",
            "serialwrapd: DAEMON_ALREADY_RUNNING\n",
        ],
        "fatal 須先沖刷先前排隊的 stderr 行再同步寫出致命訊息"
    );
}
