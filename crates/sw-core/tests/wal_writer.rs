//! slice21 Task 7：sw-core `WalWriter` 行為測試（BC-01、DF-03、DF-17；R2-F3 部分寫入協定）。
//!
//! 斷言來源：`docs/rust-refactor/plans/06-slice21-daemon-core.md` Task 7 與凍結的 WAL 契約。
//! 以 `FakeWalFs`、`FakeClock` 驗證序列化、重建、輪替、失敗復原與讀取語意。

#![cfg(feature = "test-fakes")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

mod common;

use common::repo_path;
use sw_core::wal::{
    rows_to_text_lines, WalAppend, WalAppendReq, WalConfig, WalHealthFanout, WalHealthSink,
    WalWriter,
};
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::wal_fs::FakeWalFs;
use sw_pal::{FileIdentity, PalError, WalFs};
use sw_proto::pyjson::{loads, PyDict, PyInt, PyValue};

const DIR: &str = "/w";
const WAL: &str = "/w/raw.wal.ndjson";
const MIRROR: &str = "/w/raw.mirror.log";
/// 預設 rotate 門檻（`DEFAULT_WAL_ROTATE_BYTES`，§1.1.3）。
const DEFAULT_ROTATE: u64 = 67_108_864;
/// 測試用小門檻（rotate 行為）。
const ROTATE_200: u64 = 200;
const MONO_1: u64 = 5_798_622_898_976;
/// 2026-10-15T03:06:17.663778Z
const WALL_1: i64 = 1_792_033_577_663_778;
/// 2026-10-15T03:06:17Z 的 UTC 歸檔後綴（DF-03：`%Y%m%d-%H%M%S`）。
const SUFFIX_1: &str = "20261015-030617";
const ENOSPC_MSG: &str = "[Errno 28] No space left on device";

// ---------------------------------------------------------------------------
// 共用輔助
// ---------------------------------------------------------------------------

fn p(s: &str) -> &Path {
    Path::new(s)
}

fn writer(rotate: u64) -> (WalWriter, Arc<FakeWalFs>, Arc<FakeClock>) {
    let fs = FakeWalFs::new();
    let clock = FakeClock::at(MONO_1, WALL_1);
    let w = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: rotate,
        },
        fs.clone(),
        clock.clone(),
    );
    (w, fs, clock)
}

/// 模擬目錄身分初次查詢失敗，之後恢復，再確認目錄確實消失。
struct TransientDirIdentityFs {
    inner: Arc<FakeWalFs>,
    dir_identity_state: AtomicUsize,
    fail_next_read: AtomicUsize,
}

impl WalFs for TransientDirIdentityFs {
    fn open_append(&self, path: &Path) -> sw_pal::PalResult<Box<dyn sw_pal::WalFile>> {
        self.inner.open_append(path)
    }

    fn path_identity(&self, path: &Path) -> sw_pal::PalResult<Option<FileIdentity>> {
        if path == p(DIR) {
            return match self.dir_identity_state.load(Ordering::SeqCst) {
                0 => Err(PalError::io(5, "[Errno 5] Input/output error")),
                1 => Ok(Some(FileIdentity(1, 2))),
                _ => Ok(None),
            };
        }
        self.inner.path_identity(path)
    }

    fn size(&self, path: &Path) -> sw_pal::PalResult<Option<u64>> {
        self.inner.size(path)
    }

    fn tail_needs_termination(&self, path: &Path) -> sw_pal::PalResult<bool> {
        Ok(self.inner.tail_needs_termination(path))
    }

    fn read_all(&self, path: &Path) -> sw_pal::PalResult<Option<Vec<u8>>> {
        if self.fail_next_read.swap(0, Ordering::SeqCst) != 0 {
            return Err(PalError::io(5, "[Errno 5] Input/output error"));
        }
        self.inner.read_all(path)
    }

    fn open_read(&self, path: &Path) -> sw_pal::PalResult<Option<Box<dyn sw_pal::WalReadFile>>> {
        if self.fail_next_read.swap(0, Ordering::SeqCst) != 0 {
            return Err(PalError::io(5, "[Errno 5] Input/output error"));
        }
        self.inner.open_read(path)
    }

    fn rename_noreplace_or_suffix(
        &self,
        from: &Path,
        base_to: &Path,
    ) -> sw_pal::PalResult<PathBuf> {
        self.inner.rename_noreplace_or_suffix(from, base_to)
    }

    fn sync_dir(&self, dir: &Path) -> sw_pal::PalResult<()> {
        self.inner.sync_dir(dir)
    }

    fn ensure_dir(&self, dir: &Path) -> sw_pal::PalResult<()> {
        self.inner.ensure_dir(dir)
    }

    fn dir_writable(&self, dir: &Path) -> bool {
        self.inner.dir_writable(dir)
    }
}

fn req<'a>(dir: &'a str, source: &'a str, payload: &'a [u8]) -> WalAppendReq<'a> {
    WalAppendReq {
        com: "COM0",
        dir,
        source,
        payload,
        cmd_id: None,
        loss_flag: false,
        meta: None,
    }
}

fn enospc() -> PalError {
    PalError::io(28, ENOSPC_MSG)
}

fn eacces() -> PalError {
    PalError::io(13, "[Errno 13] Permission denied")
}

fn eio() -> PalError {
    PalError::io(5, "[Errno 5] Input/output error")
}

fn read_bytes(fs: &FakeWalFs, path: &str) -> Vec<u8> {
    fs.contents(p(path))
        .unwrap_or_else(|| panic!("{path} 應存在"))
}

fn read_text(fs: &FakeWalFs, path: &str) -> String {
    String::from_utf8(read_bytes(fs, path)).expect("WAL 檔案應為 UTF-8（payload 已 base64）")
}

/// 逐行解析為 JSON object；非 object 行（殘行、壞行）略過。
fn dict_lines(text: &str) -> Vec<PyDict> {
    text.lines()
        .filter_map(|l| match loads(l) {
            Ok(PyValue::Dict(d)) => Some(d),
            _ => None,
        })
        .collect()
}

fn parse_dict(line: &str) -> PyDict {
    match loads(line) {
        Ok(PyValue::Dict(d)) => d,
        other => panic!("預期 JSON object，實得 {other:?}：{line}"),
    }
}

fn seq_of(d: &PyDict) -> Option<i64> {
    d.get("seq").and_then(PyValue::as_i64)
}

fn str_of<'a>(d: &'a PyDict, k: &str) -> Option<&'a str> {
    d.get(k).and_then(PyValue::as_str)
}

fn seqs(text: &str) -> Vec<i64> {
    dict_lines(text).iter().filter_map(seq_of).collect()
}

fn meta_of(d: &PyDict) -> &PyDict {
    match d.get("meta") {
        Some(PyValue::Dict(m)) => m,
        other => panic!("預期 meta 為 object，實得 {other:?}"),
    }
}

fn first_meta_line(text: &str) -> PyDict {
    dict_lines(text)
        .into_iter()
        .find(|d| str_of(d, "dir") == Some("META"))
        .expect("現行檔應含 META 行")
}

fn seq_list(rows: &[PyDict]) -> Vec<i64> {
    rows.iter().filter_map(seq_of).collect()
}

fn int_list(v: Option<&PyValue>) -> Option<Vec<i64>> {
    v?.as_array()?.iter().map(PyValue::as_i64).collect()
}

fn pv_dict(v: &PyValue) -> &PyDict {
    match v {
        PyValue::Dict(d) => d,
        other => panic!("預期 object，實得 {other:?}"),
    }
}

fn has_archive(fs: &FakeWalFs, base: &str, suffix: &str) -> bool {
    fs.contents(p(&format!("{base}.{suffix}"))).is_some()
}

const MS_60: Duration = Duration::from_millis(60);

/// 健康狀態 fence 的測試替身（以 `WalHealthSink` 模擬 session fence；TxWriter／Fence 屬 Task 9）。
#[derive(Default)]
struct Fence(Mutex<bool>);

impl Fence {
    fn flag(&self) -> bool {
        *self.0.lock().unwrap()
    }
}

impl WalHealthSink for Fence {
    fn set_wal_unhealthy(&self, unhealthy: bool) {
        *self.0.lock().unwrap() = unhealthy;
    }
}

// ---------------------------------------------------------------------------
// 程式碼案例（5）
// ---------------------------------------------------------------------------

#[test]
fn rx_record_bytes_match_python_golden() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    let a = w.append(req("RX", "uart", b"hello\r\n\x1b[0m\x0b\x7f\xff"));
    assert_eq!(
        a,
        WalAppend {
            seq: 1,
            ok: true,
            loss_flag: false
        }
    );
    assert_eq!(
        read_text(&fs, WAL),
        "{\"cmd_id\":null,\"com\":\"COM0\",\"crc32\":\"a81bc28c\",\"dir\":\"RX\",\"len\":14,\"loss_flag\":false,\"meta\":{},\"mono_ts_ns\":5798622898976,\"payload_b64\":\"aGVsbG8NChtbMG0Lf/8=\",\"seq\":1,\"source\":\"uart\",\"wall_ts\":\"2026-10-15T03:06:17.663778+00:00\"}\n"
    );
    assert_eq!(
        read_bytes(&fs, MIRROR),
        b"hello\r\n\\x1b[0m\\x0b\\x7f\\xff".to_vec()
    );
}

#[test]
fn meta_empty_payload_and_sorted_meta_keys() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    let mut m = PyDict::new();
    m.insert("z", PyValue::from(1_i64));
    m.insert("a", PyValue::from("中"));
    w.append(WalAppendReq {
        com: "COM0",
        dir: "TX",
        source: "agent:x",
        payload: "é".as_bytes(),
        cmd_id: Some("c1"),
        loss_flag: false,
        meta: Some(m),
    });
    let mut ev = PyDict::new();
    ev.insert("event", PyValue::from("x"));
    w.append(WalAppendReq {
        com: "COM0",
        dir: "META",
        source: "system",
        payload: b"",
        cmd_id: None,
        loss_flag: false,
        meta: Some(ev),
    });
    let text = read_text(&fs, WAL);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(
        lines[0].starts_with("{\"cmd_id\":\"c1\",\"com\":\"COM0\",\"crc32\":\"0e048d3e\",\"dir\":\"TX\",\"len\":2,\"loss_flag\":false,\"meta\":{\"a\":\"中\",\"z\":1},"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("\"crc32\":\"00000000\",\"dir\":\"META\",\"len\":0,"),
        "{}",
        lines[1]
    );
    assert!(lines[1].contains("\"payload_b64\":\"\","), "{}", lines[1]);
    // META（空 payload）不寫 mirror
    assert_eq!(read_bytes(&fs, MIRROR), b"\\xc3\\xa9".to_vec());

    let (empty_writer, empty_fs, _) = writer(DEFAULT_ROTATE);
    assert!(empty_writer.append(req("META", "system", b"")).ok);
    assert_eq!(
        empty_fs.contents(p(MIRROR)),
        Some(Vec::new()),
        "空 payload 也要 best-effort 建立 mirror handle"
    );
}

#[test]
fn external_unlink_writes_recreate_meta_then_record() {
    let (w, fs, clock) = writer(DEFAULT_ROTATE);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let warning_sink = warnings.clone();
    w.set_warn_sink(Arc::new(move |line| {
        warning_sink.lock().unwrap().push(line.to_string());
    }));
    for _ in 0..3 {
        w.append(req("RX", "device", b"x"));
    }
    fs.external_unlink(p(WAL));
    clock.advance(MS_60); // 超過 50 ms 節流
    let a = w.append(req("RX", "device", b"y"));
    assert_eq!(a.seq, 5);
    let text = read_text(&fs, WAL);
    let first = parse_dict(text.lines().next().expect("重建後檔案至少含一行"));
    assert_eq!(seq_of(&first), Some(4));
    assert_eq!(str_of(&first, "dir"), Some("META"));
    // P1 T05 凍結：外層 com 為 "WAL"，不出現在 COM0 的 tail
    assert_eq!(str_of(&first, "com"), Some("WAL"));
    assert_eq!(str_of(&first, "source"), Some("system"));
    assert_eq!(first.get("loss_flag"), Some(&PyValue::Bool(true)));
    let meta = meta_of(&first);
    assert_eq!(
        str_of(meta, "event"),
        Some("WAL_RECREATED_AFTER_EXTERNAL_UNLINK")
    );
    assert_eq!(str_of(meta, "reason"), Some("external_unlink"));
    assert_eq!(
        int_list(meta.get("potentially_lost_seq_range")),
        Some(vec![1, 3])
    );
    assert_eq!(meta.get("range_known"), Some(&PyValue::Bool(true)));
    assert_eq!(w.health().recreated_count, 1);
    assert_eq!(
        warnings.lock().unwrap().as_slice(),
        &["WAL 目錄 /w 消失，已重建並續寫（原因：[Errno 2] WAL 檔案路徑消失: '/w'）；消失期間的紀錄無法復原"]
    );

    let (failed_writer, failed_fs, failed_clock) = writer(DEFAULT_ROTATE);
    failed_fs.fail_next_writes(p(WAL), 2, eio());
    let failed = failed_writer.append(req("RX", "device", b"not-written"));
    assert!(!failed.ok && failed.seq == 1);
    failed_fs.external_unlink(p(WAL));
    failed_clock.advance(MS_60);
    failed_writer.append(req("RX", "device", b"after-unlink"));
    let unknown = first_meta_line(&read_text(&failed_fs, WAL));
    assert_eq!(
        meta_of(&unknown).get("potentially_lost_seq_range"),
        Some(&PyValue::Null),
        "從未成功寫入的 seq 不得成為遺失範圍起點"
    );
    assert_eq!(
        meta_of(&unknown).get("range_known"),
        Some(&PyValue::Bool(false))
    );
}

#[test]
fn reopen_failure_marks_unhealthy_and_trips_sink() {
    struct Recorder(Mutex<Vec<bool>>);
    impl WalHealthSink for Recorder {
        fn set_wal_unhealthy(&self, unhealthy: bool) {
            self.0.lock().unwrap().push(unhealthy);
        }
    }
    let (w, fs, clock) = writer(DEFAULT_ROTATE);
    let fan = WalHealthFanout::new();
    w.set_health_sink(fan.clone());
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let warning_sink = warnings.clone();
    w.set_warn_sink(Arc::new(move |line| {
        warning_sink.lock().unwrap().push(line.to_string());
    }));
    let sink = Arc::new(Recorder(Mutex::new(Vec::new())));
    fan.register(sink.clone());
    w.append(req("RX", "device", b"x"));
    fs.external_unlink(p(WAL));
    fs.fail_next_opens(p(WAL), 3, enospc());
    clock.advance(MS_60);
    let a = w.append(req("RX", "device", b"y"));
    assert!(!a.ok && a.loss_flag);
    let h = w.health();
    assert!(!h.healthy);
    assert_eq!(h.unhealthy_reason, Some("recreate_failed"));
    assert_eq!(
        h.last_write_error.as_deref(),
        Some("OSError: [Errno 28] No space left on device")
    );
    // register 時初始化為 false，之後轉為 true
    assert_eq!(*sink.0.lock().unwrap(), vec![false, true]);
    assert_eq!(
        warnings.lock().unwrap().as_slice(),
        &["WAL 重建失敗（best-effort 延後重試）：[Errno 28] No space left on device"]
    );
}

#[test]
fn wal_partial_write_suffix_failure_terminates_tail_next_record_parses() {
    // R2-F3；對應 P1 T02 test_partial_write_suffix_failure_terminates_tail
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    fs.fail_next_write_partial(p(WAL), 10, enospc()); // 第一次只寫出 JSON 前綴 10 bytes 即 ENOSPC
    fs.fail_next_writes(p(WAL), 1, enospc()); // 補寫剩餘部分也失敗
    let a = w.append(req("RX", "device", b"x"));
    assert_eq!(
        a,
        WalAppend {
            seq: 1,
            ok: false,
            loss_flag: true
        }
    );
    let calls = fs.write_calls(p(WAL));
    let line1 = calls[0].clone();
    // 只補寫 data[sent..]，絕不整行重寫
    assert_eq!(calls, vec![line1.clone(), line1[10..].to_vec()]);
    // 補寫在同一 handle，不重開
    assert_eq!(fs.open_calls(p(WAL)), 1);
    // 檔案只有前綴，沒有「前綴＋完整行」
    assert_eq!(read_bytes(&fs, WAL), line1[..10].to_vec());
    let h = w.health();
    assert_eq!(h.write_failures, 1);
    // 補寫失敗不得標為健康
    assert!(!h.healthy);
    assert_eq!(h.unhealthy_reason, Some("write_failed"));
    assert_eq!(
        h.last_write_error.as_deref(),
        Some("OSError: [Errno 28] No space left on device")
    );

    let b = w.append(req("RX", "device", b"y"));
    assert_eq!(
        b,
        WalAppend {
            seq: 2,
            ok: true,
            loss_flag: false
        }
    );
    let calls = fs.write_calls(p(WAL));
    assert_eq!(calls.len(), 3);
    // 先終結殘行（dirty_tail，arch §5.8 第 5 點）
    assert_eq!(calls[2][0], b'\n');
    let mut expect = line1[..10].to_vec();
    expect.extend_from_slice(&calls[2]);
    let bytes = read_bytes(&fs, WAL);
    assert_eq!(bytes, expect);
    let text = String::from_utf8(bytes).unwrap();
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    assert_eq!(lines.len(), 2);
    // 殘行獨立成行，讀取端判為無效
    assert!(loads(lines[0]).is_err());
    let rec = parse_dict(lines[1]);
    assert_eq!(seq_of(&rec), Some(2));
    // 無串接的 NDJSON 行
    assert!(lines.iter().all(|l| l.matches("\"seq\":").count() <= 1));
    // 讀取 API 略過殘行、只回 seq 2
    let (rows, _) = w.tail_raw_with_meta(None, None, 100).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(seq_of(&rows[0]), Some(2));
    let h = w.health();
    assert!(h.healthy);
    assert_eq!(h.unhealthy_reason, None);
}

// ---------------------------------------------------------------------------
// 表格案例（35）
// ---------------------------------------------------------------------------

#[test]
fn wall_ts_omits_zero_microseconds() {
    let fs = FakeWalFs::new();
    let clock = FakeClock::at(MONO_1, 1_792_033_577_000_000); // ...:17.000000
    let w = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        fs.clone(),
        clock.clone(),
    );
    w.append(req("RX", "uart", b"x"));
    let text = read_text(&fs, WAL);
    assert!(
        text.contains("\"wall_ts\":\"2026-10-15T03:06:17+00:00\""),
        "{text}"
    );
}

#[test]
fn rotate_before_write_at_threshold_utc_suffix() {
    let (w, fs, _) = writer(ROTATE_200);
    w.append(req("RX", "uart", b"x"));
    let size = read_bytes(&fs, WAL).len();
    assert!(
        size as u64 >= ROTATE_200,
        "前置條件：第一筆後檔案應已達 rotate 門檻（實際 {size}）"
    );
    // 寫前檢查 → 輪替
    w.append(req("RX", "uart", b"x"));
    assert!(has_archive(&fs, WAL, SUFFIX_1), "WAL 應以 UTC 後綴歸檔");
    // 新檔第一筆 seq = 舊檔最後 seq + 1
    assert_eq!(seqs(&read_text(&fs, WAL)).first(), Some(&2));
    // mirror 依自身大小獨立判斷：未達門檻不輪替
    assert!(!has_archive(&fs, MIRROR, SUFFIX_1));
    assert_eq!(read_bytes(&fs, MIRROR), b"xx".to_vec());
}

#[test]
fn rotate_collision_adds_numeric_suffix() {
    let (w, fs, _) = writer(ROTATE_200);
    w.append(req("RX", "uart", b"x")); // seq 1
    w.append(req("RX", "uart", b"x")); // seq 2：輪替 → seq 1 歸檔
    w.append(req("RX", "uart", b"x")); // seq 3：同一秒再次輪替 → seq 2 歸檔為 .1
    let a1 = read_text(&fs, &format!("{WAL}.{SUFFIX_1}"));
    let a2 = read_text(&fs, &format!("{WAL}.{SUFFIX_1}.1"));
    assert_eq!(seqs(&a1), vec![1]);
    assert_eq!(seqs(&a2), vec![2]);
    assert_eq!(seqs(&read_text(&fs, WAL)), vec![3]);
}

#[test]
fn rotate_rename_failure_marks_record() {
    let (w, fs, _) = writer(ROTATE_200);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let warning_sink = warnings.clone();
    w.set_warn_sink(Arc::new(move |line| {
        warning_sink.lock().unwrap().push(line.to_string());
    }));
    w.append(req("RX", "uart", b"x")); // seq 1，達門檻
    fs.fail_next_renames(1, eacces());
    let a = w.append(req("RX", "uart", b"x")); // 輪替 rename 失敗 → best-effort 續用原檔
    assert_eq!(
        a,
        WalAppend {
            seq: 2,
            ok: true,
            loss_flag: false
        }
    );
    assert!(!has_archive(&fs, WAL, SUFFIX_1), "rename 失敗不得產生歸檔");
    let cur = read_text(&fs, WAL);
    let last = dict_lines(&cur)
        .into_iter()
        .last()
        .expect("現行檔應含 seq 2");
    assert_eq!(seq_of(&last), Some(2));
    assert_eq!(last.get("rotation_failed"), Some(&PyValue::Bool(true)));
    // Python 以 os.path.join 建立 WAL 路徑（origin/main sw_core/wal.py:71）。
    let wal_path = format!("/w{}raw.wal.ndjson", std::path::MAIN_SEPARATOR);
    assert_eq!(
        warnings.lock().unwrap().as_slice(),
        &[format!("WAL 輪替失敗（best-effort 續用既有檔案，不殺 reader）：{wal_path}：[Errno 13] Permission denied")]
    );
    // 續用原路徑：後續 append 仍寫入，歸檔＋現行合計無遺失
    w.append(req("RX", "uart", b"x"));
    let mut all = if has_archive(&fs, WAL, SUFFIX_1) {
        seqs(&read_text(&fs, &format!("{WAL}.{SUFFIX_1}")))
    } else {
        Vec::new()
    };
    all.extend(seqs(&read_text(&fs, WAL)));
    assert_eq!(all, vec![1, 2, 3]);
}

#[test]
fn mirror_failure_retries_only_mirror() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    fs.fail_next_writes(p(MIRROR), 1, eacces());
    let a = w.append(req("RX", "uart", b"hello"));
    assert!(a.ok);
    assert_eq!(a.seq, 1);
    // WAL 只一行 seq=1（DF-17：不因 mirror 重試而重寫 WAL）
    assert_eq!(seqs(&read_text(&fs, WAL)), vec![1]);
    assert_eq!(fs.write_calls(p(WAL)).len(), 1);
    // mirror 經一次重試後有內容
    assert_eq!(read_bytes(&fs, MIRROR), b"hello".to_vec());
    assert_eq!(w.health().write_failures, 0);
}

#[test]
fn mirror_retry_failure_counts_write_failure() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let warning_sink = warnings.clone();
    w.set_warn_sink(Arc::new(move |line| {
        warning_sink.lock().unwrap().push(line.to_string());
    }));
    fs.fail_next_writes(p(MIRROR), 2, eacces()); // 首次＋重試皆失敗
    w.append(req("RX", "uart", b"hello"));
    // WAL 仍寫入
    assert_eq!(seqs(&read_text(&fs, WAL)), vec![1]);
    let h = w.health();
    assert_eq!(h.write_failures, 1);
    assert_eq!(
        h.last_write_error.as_deref(),
        Some("PermissionError: [Errno 13] Permission denied")
    );
    assert_eq!(
        warnings.lock().unwrap().as_slice(),
        &["WAL append 寫入失敗（best-effort 略過）：[Errno 13] Permission denied"]
    );
}

#[test]
fn mirror_identity_reopened_without_meta() {
    let (w, fs, clock) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "uart", b"a"));
    fs.external_unlink(p(MIRROR));
    clock.advance(MS_60);
    w.append(req("RX", "uart", b"b"));
    // mirror 重建並含新內容
    assert_eq!(read_bytes(&fs, MIRROR), b"b".to_vec());
    // WAL 無 META、recreated_count 不變（P1 T05 第 1 點）
    let text = read_text(&fs, WAL);
    assert!(!text.contains("\"dir\":\"META\""), "{text}");
    assert_eq!(w.health().recreated_count, 0);
}

#[test]
fn mirror_unlink_is_checked_without_waiting_for_identity_interval() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "uart", b"before"));
    fs.external_unlink(p(MIRROR));
    w.append(req("RX", "uart", b"after"));

    assert_eq!(read_bytes(&fs, MIRROR), b"after".to_vec());
    assert_eq!(fs.open_calls(p(MIRROR)), 2);
}

#[test]
fn identity_check_precedes_rotation_when_rotation_is_due() {
    let (w, fs, clock) = writer(ROTATE_200);
    w.append(req("RX", "device", b"a")); // seq 1，檔案已達 R
    let replacement = "Y\n".repeat(120).into_bytes(); // 240 bytes ≥ R；identity 改變
    fs.external_replace(p(WAL), &replacement);
    clock.advance(MS_60);
    // 同一筆同時：identity 變更 ＋ 達門檻
    w.append(req("RX", "device", b"b"));
    // 替換檔先被輪替歸檔（替換證據在輪替前確認，未被 META 汙染）
    assert_eq!(read_bytes(&fs, &format!("{WAL}.{SUFFIX_1}")), replacement);
    // 原遺失範圍 [file_first_seq, seq] = [1, 1]，META 寫入新現行檔
    let cur = read_text(&fs, WAL);
    let m = first_meta_line(&cur);
    assert_eq!(seq_of(&m), Some(2));
    assert_eq!(str_of(meta_of(&m), "reason"), Some("replaced"));
    assert_eq!(
        int_list(meta_of(&m).get("potentially_lost_seq_range")),
        Some(vec![1, 1])
    );
    assert_eq!(seqs(&cur), vec![2, 3]);
}

#[test]
fn identity_query_error_at_rotate_threshold_keeps_current_file() {
    let (w, fs, clock) = writer(ROTATE_200);
    w.append(req("RX", "device", b"a")); // 達門檻
    fs.fail_identity_queries(p(WAL), eio());
    clock.advance(MS_60);
    let a = w.append(req("RX", "device", b"b"));
    assert_eq!(
        a,
        WalAppend {
            seq: 2,
            ok: true,
            loss_flag: false
        }
    );
    // 保留現行 handle：同一檔案續寫，略過本次輪替
    assert_eq!(seqs(&read_text(&fs, WAL)), vec![1, 2]);
    assert!(!has_archive(&fs, WAL, SUFFIX_1));
    // 不寫 META、不設 unhealthy
    assert!(!read_text(&fs, WAL).contains("WAL_RECREATED_AFTER_EXTERNAL_UNLINK"));
    let h = w.health();
    assert!(h.healthy);
    assert_eq!(h.unhealthy_reason, None);
}

#[test]
fn replacement_at_rotate_threshold_keeps_meta_current() {
    let (w, fs, clock) = writer(ROTATE_200);
    w.append(req("RX", "device", b"a")); // seq 1
    let replacement = "Y\n".repeat(100).into_bytes(); // 恰為 200 bytes = R
    assert_eq!(replacement.len() as u64, ROTATE_200);
    fs.external_replace(p(WAL), &replacement);
    clock.advance(MS_60);
    w.append(req("RX", "device", b"b")); // META seq 2（replaced，範圍 [1,1]）＋紀錄 seq 3
                                         // 替換證據在輪替前確認：替換檔歸檔
    assert_eq!(read_bytes(&fs, &format!("{WAL}.{SUFFIX_1}")), replacement);
    let cur = read_text(&fs, WAL);
    let m = first_meta_line(&cur);
    assert_eq!(str_of(meta_of(&m), "reason"), Some("replaced"));
    // 遺失範圍仍從前檔 file_first_seq（= 1）開始
    assert_eq!(
        int_list(meta_of(&m).get("potentially_lost_seq_range")),
        Some(vec![1, 1])
    );
    assert_eq!(seqs(&cur), vec![2, 3]);
}

#[test]
fn replacement_unterminated_tail_keeps_meta_parseable() {
    let (w, fs, clock) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "device", b"a")); // seq 1
    fs.external_replace(p(WAL), b"partial-no-newline");
    clock.advance(MS_60);
    // 先終結殘行 → META seq 2 → 紀錄 seq 3
    w.append(req("RX", "device", b"b"));
    assert!(read_bytes(&fs, WAL).starts_with(b"partial-no-newline\n"));
    let (rows, _) = w.tail_raw_with_meta(None, None, 100).unwrap();
    // tail 略過殘行，仍讀得到獨立 META 與後續紀錄
    assert_eq!(rows.len(), 2);
    assert_eq!(seq_of(&rows[0]), Some(2));
    assert_eq!(str_of(&rows[0], "dir"), Some("META"));
    assert_eq!(seq_of(&rows[1]), Some(3));

    let (retry_writer, retry_fs, retry_clock) = writer(DEFAULT_ROTATE);
    retry_writer.append(req("RX", "device", b"a"));
    retry_fs.external_replace(p(WAL), b"replacement\n");
    retry_clock.advance(MS_60);
    retry_fs.fail_next_write_partial(p(WAL), 10, eio());
    retry_fs.fail_next_writes(p(WAL), 1, eio());
    let failed = retry_writer.append(req("RX", "device", b"first-recreate"));
    assert!(!failed.ok && failed.loss_flag);
    retry_clock.advance(Duration::from_millis(20));
    assert!(
        retry_writer
            .append(req("RX", "device", b"second-recreate"))
            .ok
    );
    let bytes = read_bytes(&retry_fs, WAL);
    assert!(!bytes.windows(2).any(|pair| pair == b"\n\n"));
    let (rows, _) = retry_writer.tail_raw_with_meta(None, None, 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(str_of(&rows[0], "dir"), Some("META"));
    assert_eq!(seq_of(&rows[1]), Some(5));
}

#[test]
fn second_unlink_range_starts_at_first_meta_seq() {
    let (w, fs, clock) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "device", b"a")); // seq 1
    fs.external_unlink(p(WAL));
    clock.advance(MS_60);
    w.append(req("RX", "device", b"b")); // META seq 2（範圍 [1,1]）＋紀錄 seq 3
    fs.external_unlink(p(WAL));
    clock.advance(MS_60);
    let a = w.append(req("RX", "device", b"c")); // META seq 4＋紀錄 seq 5
    assert_eq!(a.seq, 5);
    let metas: Vec<PyDict> = dict_lines(&read_text(&fs, WAL))
        .into_iter()
        .filter(|d| str_of(d, "dir") == Some("META"))
        .collect();
    assert_eq!(metas.len(), 1);
    // 第二筆 META 範圍從第一筆 META seq（= 2）起算，終點為重建前最後 seq（= 3）
    assert_eq!(
        int_list(meta_of(&metas[0]).get("potentially_lost_seq_range")),
        Some(vec![2, 3])
    );
}

#[test]
fn zero_identity_and_unlinked_handle_classify_external_unlink() {
    // 子案 A：path identity 為 (0,0) sentinel
    {
        let (w, fs, clock) = writer(DEFAULT_ROTATE);
        w.append(req("RX", "device", b"a"));
        fs.force_path_identity(p(WAL), Some(FileIdentity(0, 0)));
        clock.advance(MS_60);
        w.append(req("RX", "device", b"b"));
        let m = first_meta_line(&read_text(&fs, WAL));
        assert_eq!(str_of(meta_of(&m), "reason"), Some("external_unlink"));
    }
    // 子案 B：路徑 identity 仍相同，但 handle 已 unlinked()==true（Windows pending-delete 語意）
    {
        let (w, fs, clock) = writer(DEFAULT_ROTATE);
        w.append(req("RX", "device", b"a"));
        let pending = fs.hold_external_reader(p(WAL));
        fs.external_unlink(p(WAL));
        clock.advance(MS_60);
        let a = w.append(req("RX", "device", b"b"));
        assert!(
            !a.ok && a.loss_flag,
            "DeletePending 仍被外部 reader 持有時不得重建"
        );
        assert_eq!(w.health().unhealthy_reason, Some("recreate_failed"));
        assert_eq!(fs.open_attempts(p(WAL)), 2, "應辨識刪除並嘗試重建一次");
        drop(pending);
        clock.advance(Duration::from_millis(20));
        w.append(req("RX", "device", b"c"));
        let m = first_meta_line(&read_text(&fs, WAL));
        assert_eq!(
            str_of(meta_of(&m), "reason"),
            Some("external_unlink"),
            "pending-delete reader 關閉後應保留原失效原因"
        );
    }
}

#[test]
fn recreate_retry_schedule_uses_monotonic_gaps() {
    let (w, fs, clock) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "device", b"a")); // seq 1
    fs.external_unlink(p(WAL));
    let opened_before_recreate = fs.open_attempts(p(WAL));
    fs.fail_next_opens(p(WAL), 12, enospc()); // 之後所有開檔嘗試皆失敗
    clock.advance(MS_60);
    let a = w.append(req("RX", "device", b"b")); // 首次偵測 → 開檔嘗試 #1
    assert!(!a.ok);
    assert_eq!(fs.open_attempts(p(WAL)), opened_before_recreate + 1);
    // 前三次失敗後 10／50／200 ms，之後 1／2／5／5 s（上限 5 s）
    let gaps_ms: [u64; 8] = [10, 50, 200, 1_000, 2_000, 5_000, 5_000, 5_000];
    for (i, gap) in gaps_ms.iter().enumerate() {
        clock.advance(Duration::from_millis(*gap - 1));
        w.append(req("RX", "device", b"x"));
        assert_eq!(
            fs.open_attempts(p(WAL)),
            opened_before_recreate + 1 + i,
            "未到期（間隔 {gap} ms 內）不得開檔"
        );
        clock.advance(Duration::from_millis(1));
        w.append(req("RX", "device", b"x"));
        assert_eq!(
            fs.open_attempts(p(WAL)),
            opened_before_recreate + 2 + i,
            "到期 append 恰嘗試一次（第 {} 次間隔 {gap} ms）",
            i + 1
        );
    }
    // 到期 append 最多嘗試一次：一次跨越多個期限也只開一次
    clock.advance(Duration::from_secs(30));
    w.append(req("RX", "device", b"x"));
    assert_eq!(
        fs.open_attempts(p(WAL)),
        opened_before_recreate + 2 + gaps_ms.len()
    );
}

#[test]
fn lazy_open_idle_file_absent() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    assert!(fs.contents(p(WAL)).is_none());
    let h = w.health();
    assert!(!h.wal_file_exists);
    assert!(h.healthy);
}

#[test]
fn enospc_on_open_handle_trips_all_fences() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    let fan = WalHealthFanout::new();
    w.set_health_sink(fan.clone());
    let fences: Vec<Arc<Fence>> = (0..3).map(|_| Arc::new(Fence::default())).collect();
    for f in &fences {
        fan.register(f.clone());
    }
    assert!(w.append(req("RX", "device", b"a")).ok);
    // 已開 handle 上：首次＋重試共兩次皆 ENOSPC
    fs.fail_next_writes(p(WAL), 2, enospc());
    let a = w.append(req("RX", "device", b"b"));
    assert!(!a.ok && a.loss_flag);
    assert!(fences.iter().all(|f| f.flag()), "三個 fence 皆應 unhealthy");
    assert_eq!(w.health().unhealthy_reason, Some("write_failed"));
    // 下一筆成功 → 三者恢復
    let b = w.append(req("RX", "device", b"c"));
    assert!(b.ok);
    assert!(fences.iter().all(|f| !f.flag()), "三個 fence 皆應恢復");
    assert_eq!(w.health().unhealthy_reason, None);
}

#[test]
fn new_session_inherits_wal_unhealthy() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    let fan = WalHealthFanout::new();
    w.set_health_sink(fan.clone());
    w.append(req("RX", "device", b"a"));
    fs.fail_next_writes(p(WAL), 2, enospc());
    w.append(req("RX", "device", b"b"));
    assert!(fan.current());
    // 新建 session 的 fence 繼承目前 unhealthy 值
    let late = Arc::new(Fence::default());
    fan.register(late.clone());
    assert!(late.flag());
}

#[test]
fn identity_throttle_ignores_wall_jump() {
    let (w, fs, clock) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "device", b"a"));
    // wall 倒退 1 h；節流只看 mono
    clock.set_wall_us(WALL_1 - 3_600 * 1_000_000);
    clock.advance(MS_60);
    fs.external_unlink(p(WAL));
    // 必須做 identity 檢查（不因 wall 倒退被跳過）→ 產生 META
    w.append(req("RX", "device", b"b"));
    assert!(
        read_text(&fs, WAL).contains("WAL_RECREATED_AFTER_EXTERNAL_UNLINK"),
        "wall 倒退不得使 identity 檢查被跳過"
    );
}

#[test]
fn meta_not_in_com0_tail() {
    let (w, fs, clock) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "device", b"a")); // COM0 seq 1
    fs.external_unlink(p(WAL));
    clock.advance(MS_60);
    w.append(req("RX", "device", b"b")); // META seq 2（com WAL）＋紀錄 seq 3（COM0）
    let c0 = w.tail_raw_with_meta(None, Some("COM0"), 100).unwrap().0;
    assert!(c0.iter().all(|r| str_of(r, "dir") != Some("META")));
    assert!(c0.iter().any(|r| seq_of(r) == Some(3)));
    // com=None 時含 META
    let all = w.tail_raw_with_meta(None, None, 100).unwrap().0;
    assert!(all.iter().any(|r| str_of(r, "dir") == Some("META")));
}

#[test]
fn wal_contract_golden_matches_p1() {
    // P1 沒有產出 WAL golden；本 Task 以 Python 基線擷取檔補齊，空集合仍須失敗。
    let dir = repo_path("contracts/golden/wal");
    let mut cases: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .map(|e| e.expect("read_dir entry").path())
            .filter(|f| f.extension().is_some_and(|x| x == "json"))
            .collect(),
        Err(e) => panic!(
            "上游缺漏（§0.3 P1 T02–T05）：{} 不可讀（{e}）；P1 凍結的 WAL 紀錄位元組 golden 未交付",
            dir.display()
        ),
    };
    assert!(!cases.is_empty(), "{} 不得為空", dir.display());
    cases.sort();

    for case_path in cases {
        let document = std::fs::read_to_string(&case_path).expect("Python WAL golden 應可讀");
        let golden = match loads(&document) {
            Ok(PyValue::Dict(d)) => d,
            other => panic!("Python WAL golden 應為 JSON object：{other:?}"),
        };
        let case_name = str_of(&golden, "case").expect("golden case 名稱");
        assert_eq!(
            golden.get("initial_seq").and_then(PyValue::as_i64),
            Some(0),
            "Python golden 必須由空 WAL 目錄開始：{case_name}"
        );
        let mono_ns = golden
            .get("mono_ts_ns")
            .and_then(PyValue::as_i64)
            .expect("golden mono_ts_ns") as u64;
        let wall_us = golden
            .get("wall_unix_us")
            .and_then(PyValue::as_i64)
            .expect("golden wall_unix_us");
        let requests = golden
            .get("requests")
            .and_then(PyValue::as_array)
            .expect("golden requests 陣列");

        let fs = FakeWalFs::new();
        let clock = FakeClock::at(mono_ns, wall_us);
        let w = WalWriter::open(
            WalConfig {
                dir: PathBuf::from(DIR),
                rotate_bytes: DEFAULT_ROTATE,
            },
            fs.clone(),
            clock,
        );

        for (index, request) in requests.iter().enumerate() {
            let request = match request {
                PyValue::Dict(d) => d,
                other => panic!("{case_name} request {index} 應為 object：{other:?}"),
            };
            let com = str_of(request, "com").expect("request com");
            let dir = str_of(request, "dir").expect("request dir");
            let source = str_of(request, "source").expect("request source");
            let payload = decode_hex(str_of(request, "payload_hex").expect("request payload_hex"));
            let cmd_id = match request.get("cmd_id") {
                Some(PyValue::Null) => None,
                Some(PyValue::Str(value)) => Some(value.as_str()),
                other => panic!("{case_name} request {index} cmd_id 格式錯誤：{other:?}"),
            };
            let loss_flag = request
                .get("loss_flag")
                .and_then(PyValue::as_bool)
                .expect("request loss_flag");
            let meta = match request.get("meta") {
                Some(PyValue::Null) => None,
                Some(PyValue::Dict(value)) => Some(value.clone()),
                other => panic!("{case_name} request {index} meta 格式錯誤：{other:?}"),
            };
            let result = w.append(WalAppendReq {
                com,
                dir,
                source,
                payload: &payload,
                cmd_id,
                loss_flag,
                meta,
            });
            assert!(
                result.ok,
                "Python golden {case_name} request {index} append 失敗"
            );
        }

        let expected_wal = decode_hex(str_of(&golden, "wal_hex").expect("golden wal_hex"));
        let expected_mirror = decode_hex(str_of(&golden, "mirror_hex").expect("golden mirror_hex"));
        w.shutdown().expect("golden WalWriter shutdown");
        assert_eq!(
            read_bytes(&fs, WAL),
            expected_wal,
            "Python WAL bytes：{case_name}"
        );
        assert_eq!(
            read_bytes(&fs, MIRROR),
            expected_mirror,
            "Python mirror bytes：{case_name}"
        );
    }
}

#[test]
fn wal_writer_replays_python_line_fixtures() {
    let path = repo_path("contracts/golden/wal_line.tsv");
    let tsv = std::fs::read_to_string(&path).expect("Python WAL 位元組 golden 應可讀");
    let rows = tsv
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let eligible = rows
        .iter()
        .enumerate()
        .filter_map(|(index, columns)| {
            if columns.len() != 4 || columns[1] != "to_line" {
                return None;
            }
            let input = String::from_utf8(decode_hex(columns[2])).ok()?;
            let fields = input.split('\u{1f}').collect::<Vec<_>>();
            if fields.len() != 13 || fields[3].is_empty() || !fields[12].is_empty() {
                return None;
            }
            let payload = sw_proto::pycompat::a2b_base64_lenient(fields[9].as_bytes()).ok()?;
            let len_matches = fields[7].parse::<usize>().ok() == Some(payload.len());
            let crc_matches = fields[8] == sw_proto::wal_types::crc32_hex(&payload);
            (len_matches && crc_matches).then_some(index)
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 50, "Python WAL TSV fixture 總列數");
    assert_eq!(
        eligible.len(),
        4,
        "符合 WalAppendReq 的 Python 位元組 fixtures"
    );

    for index in eligible {
        let columns = &rows[index];
        let fixture_name = columns[0];
        let input = String::from_utf8(decode_hex(columns[2])).expect("輸入應為 UTF-8");
        let fields = input.split('\u{1f}').collect::<Vec<_>>();
        assert_eq!(fields.len(), 13, "WAL 輸入欄位數：{fixture_name}");
        assert!(
            !fields[3].is_empty(),
            "WalAppendReq 必須有 COM：{fixture_name}"
        );
        assert!(
            fields[12].is_empty(),
            "此 fixture 不要求輪替失敗：{fixture_name}"
        );

        let fs = FakeWalFs::new();
        let seq = fields[0].parse::<u64>().expect("seq 應為 u64");
        if seq > 1 {
            fs.seed(p(WAL), format!("{{\"seq\":{}}}\n", seq - 1).as_bytes());
        }
        let mono_ns = fields[1].parse().expect("mono_ts_ns 應為 u64");
        let clock = FakeClock::at(mono_ns, WALL_1);
        let w = WalWriter::open(
            WalConfig {
                dir: PathBuf::from(DIR),
                rotate_bytes: DEFAULT_ROTATE,
            },
            fs.clone(),
            clock,
        );
        let payload = sw_proto::pycompat::a2b_base64_lenient(fields[9].as_bytes())
            .expect("payload_b64 應為合法 base64");
        assert_eq!(
            fields[7].parse::<usize>().unwrap(),
            payload.len(),
            "{fixture_name}"
        );
        assert_eq!(
            fields[8],
            sw_proto::wal_types::crc32_hex(&payload),
            "{fixture_name}"
        );
        let meta = match loads(fields[11]).expect("meta_json 應為合法 JSON") {
            PyValue::Dict(dict) => dict,
            other => panic!("meta_json 應為 object，實得 {other:?}"),
        };
        let loss_flag = fields[10] == "true";
        let append = w.append(WalAppendReq {
            com: fields[3],
            dir: fields[4],
            source: fields[5],
            payload: &payload,
            cmd_id: (!fields[6].is_empty()).then_some(fields[6]),
            loss_flag,
            meta: Some(meta),
        });
        assert!(append.ok, "WalWriter append 應成功：{fixture_name}");
        assert_eq!(append.seq.to_string(), fields[0], "{fixture_name}");
        assert_eq!(append.loss_flag, loss_flag, "{fixture_name}");

        let mut expected =
            String::from_utf8(decode_hex(columns[3])).expect("golden 輸出應為 UTF-8");
        expected = expected.replace(fields[2], &sw_proto::pycompat::iso_utc_now(WALL_1));
        let mut expected = expected.into_bytes();
        expected.push(b'\n');
        let actual = read_text(&fs, WAL);
        assert_eq!(
            actual.lines().last().unwrap_or_default().as_bytes(),
            &expected[..expected.len() - 1],
            "Python WAL golden：{fixture_name}"
        );
    }
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0, "hex 長度應為偶數");
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let pair = std::str::from_utf8(pair).expect("hex 內容應為 ASCII");
            u8::from_str_radix(pair, 16).expect("hex 位元組應合法")
        })
        .collect()
}

#[test]
fn startup_unterminated_wal_tail_is_terminated_before_append() {
    let fs = FakeWalFs::new();
    fs.seed(p(WAL), b"partial-record");
    let clock = FakeClock::at(MONO_1, WALL_1);
    let w = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        fs.clone(),
        clock,
    );

    let appended = w.append(req("RX", "uart", b"recovered"));
    assert!(appended.ok);
    assert!(read_bytes(&fs, WAL).starts_with(b"partial-record\n{"));
    let (rows, _) = w.tail_raw_with_meta(None, None, 100).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(seq_of(&rows[0]), Some(1));
}

#[test]
fn damaged_first_nonempty_line_keeps_recreate_range_unknown() {
    let fs = FakeWalFs::new();
    fs.seed(p(WAL), b"damaged\n{\"seq\":7}\n");
    let clock = FakeClock::at(MONO_1, WALL_1);
    let w = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        fs.clone(),
        clock.clone(),
    );
    assert_eq!(w.current_seq(), 7);

    fs.external_unlink(p(WAL));
    clock.advance(MS_60);
    w.append(req("RX", "uart", b"next"));
    let meta = first_meta_line(&read_text(&fs, WAL));
    let event = meta_of(&meta);
    assert_eq!(event.get("range_known"), Some(&PyValue::Bool(false)));
    assert_eq!(
        event.get("potentially_lost_seq_range"),
        Some(&PyValue::Null)
    );
}

#[test]
fn health_query_does_not_republish_an_old_fanout_snapshot() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    let fence = Arc::new(Fence::default());
    let fanout = WalHealthFanout::new();
    fanout.register(fence.clone());
    w.set_health_sink(fanout);
    fs.fail_next_writes(p(WAL), 2, eio());
    w.append(req("RX", "uart", b"fail"));
    assert!(fence.flag());

    let _ = w.health();
    assert!(fence.flag(), "健康查詢不得解除 WAL 寫入失敗的 fence");
}

#[test]
fn health_fanout_serializes_register_and_status_notifications() {
    struct BlockingSink {
        events: Mutex<Vec<bool>>,
        initial_seen: mpsc::Sender<()>,
        release_initial: Mutex<mpsc::Receiver<()>>,
        unhealthy_seen: mpsc::Sender<()>,
    }
    impl WalHealthSink for BlockingSink {
        fn set_wal_unhealthy(&self, unhealthy: bool) {
            self.events.lock().unwrap().push(unhealthy);
            if unhealthy {
                let _ = self.unhealthy_seen.send(());
            } else {
                let _ = self.initial_seen.send(());
                self.release_initial.lock().unwrap().recv().unwrap();
            }
        }
    }

    let fanout = WalHealthFanout::new();
    let (initial_tx, initial_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (unhealthy_tx, unhealthy_rx) = mpsc::channel();
    let sink = Arc::new(BlockingSink {
        events: Mutex::new(Vec::new()),
        initial_seen: initial_tx,
        release_initial: Mutex::new(release_rx),
        unhealthy_seen: unhealthy_tx,
    });

    let register_fanout = fanout.clone();
    let register_sink: Arc<dyn WalHealthSink> = sink.clone();
    let register = thread::spawn(move || register_fanout.register(register_sink));
    initial_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("register 應先送出初始健康狀態");

    let update_fanout = fanout.clone();
    let update = thread::spawn(move || update_fanout.set_wal_unhealthy(true));
    let update_overtook_register = unhealthy_rx.recv_timeout(Duration::from_millis(25)).is_ok();
    release_tx.send(()).unwrap();
    register.join().unwrap();
    update.join().unwrap();

    assert!(
        !update_overtook_register,
        "較新的狀態不得越過註冊初始化通知"
    );
    assert_eq!(*sink.events.lock().unwrap(), vec![false, true]);
}

#[test]
fn wal_write_failure_twice_sets_loss_flag_and_consumes_seq() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let warning_sink = warnings.clone();
    w.set_warn_sink(Arc::new(move |line| {
        warning_sink.lock().unwrap().push(line.to_string());
    }));
    fs.fail_next_writes(p(WAL), 2, eio()); // 首次＋重試皆失敗
    let a = w.append(req("RX", "device", b"x"));
    assert_eq!(
        a,
        WalAppend {
            seq: 1,
            ok: false,
            loss_flag: true
        }
    );
    assert_eq!(w.health().write_failures, 1);
    assert_eq!(
        warnings.lock().unwrap().as_slice(),
        &["WAL append 寫入失敗（best-effort 略過）：[Errno 5] Input/output error"]
    );
    // seq 缺口保留（04 §1.7）
    let b = w.append(req("RX", "device", b"y"));
    assert_eq!(b.seq, 2);
    assert!(b.ok);
}

#[test]
fn wal_partial_write_then_failure_completes_suffix_only() {
    // R2-F3；對應 P1 test_partial_write_then_eio_completes_suffix_only
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    fs.fail_next_write_partial(p(WAL), 10, eio());
    let a = w.append(req("RX", "device", b"x"));
    assert_eq!(
        a,
        WalAppend {
            seq: 1,
            ok: true,
            loss_flag: false
        }
    );
    let calls = fs.write_calls(p(WAL));
    let line = calls[0].clone();
    assert_eq!(calls, vec![line.clone(), line[10..].to_vec()]);
    assert_eq!(fs.open_calls(p(WAL)), 1, "同 handle 補寫、不重開");
    assert_eq!(read_bytes(&fs, WAL), line, "恰一行（不含「前綴＋完整行」）");
    let text = read_text(&fs, WAL);
    assert!(loads(text.trim_end_matches('\n')).is_ok());
    assert_eq!(text.matches("\"seq\":1,").count(), 1);
    assert_eq!(w.health().write_failures, 0);
    assert!(w.health().healthy);
}

#[test]
fn wal_zero_sent_failure_rewrites_whole_line_after_reopen() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    fs.fail_next_writes(p(WAL), 1, eio()); // sent == 0
    let a = w.append(req("RX", "device", b"x"));
    assert_eq!(
        a,
        WalAppend {
            seq: 1,
            ok: true,
            loss_flag: false
        }
    );
    let calls = fs.write_calls(p(WAL));
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1], "關閉→重開後整行重寫一次");
    // 初次開檔＋重開 = 2 次成功開檔
    assert_eq!(fs.open_calls(p(WAL)), 2);
    assert_eq!(read_bytes(&fs, WAL), calls[0]);
    assert_eq!(w.health().write_failures, 0);

    let (retry_writer, retry_fs, _) = writer(DEFAULT_ROTATE);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let warning_sink = warnings.clone();
    retry_writer.set_warn_sink(Arc::new(move |line| {
        warning_sink.lock().unwrap().push(line.to_string());
    }));
    retry_fs.fail_next_opens(
        p(WAL),
        1,
        PalError::io(2, "[Errno 2] No such file or directory"),
    );
    let first = retry_writer.append(req("RX", "device", b"recovered"));
    assert!(first.ok && first.seq == 1);
    assert_eq!(retry_writer.health().recreated_count, 1);
    assert_eq!(seqs(&read_text(&retry_fs, WAL)), vec![1]);
    assert_eq!(
        warnings.lock().unwrap().as_slice(),
        &["WAL 目錄 /w 消失，已重建並續寫（原因：[Errno 2] No such file or directory）；消失期間的紀錄無法復原"]
    );

    let second = retry_writer.append(req("RX", "device", b"after-meta"));
    assert!(second.ok && second.seq == 3);
    assert_eq!(retry_writer.health().recreated_count, 1);
    let rows = dict_lines(&read_text(&retry_fs, WAL));
    assert_eq!(seq_of(&rows[0]), Some(1));
    assert_eq!(seq_of(&rows[1]), Some(2));
    assert_eq!(str_of(meta_of(&rows[1]), "reason"), Some("dir_missing"));
    assert_eq!(seq_of(&rows[2]), Some(3));

    let (mirror_writer, mirror_fs, _) = writer(DEFAULT_ROTATE);
    mirror_fs.fail_next_opens(
        p(MIRROR),
        1,
        PalError::io(2, "[Errno 2] No such file or directory"),
    );
    let first = mirror_writer.append(req("RX", "device", b"mirror-recovered"));
    assert!(first.ok && first.seq == 1);
    assert_eq!(mirror_writer.health().recreated_count, 1);
    let second = mirror_writer.append(req("RX", "device", b"no-wal-meta"));
    assert!(second.ok && second.seq == 2);
    assert_eq!(seqs(&read_text(&mirror_fs, WAL)), vec![1, 2]);
}

#[test]
fn wal_reopen_retry_partial_sets_dirty_tail() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    fs.fail_next_writes(p(WAL), 1, eio()); // 首次 sent == 0
    fs.fail_next_write_partial(p(WAL), 7, eio()); // 整行重寫時又只寫 7 bytes
    let a = w.append(req("RX", "device", b"x"));
    assert_eq!(
        a,
        WalAppend {
            seq: 1,
            ok: false,
            loss_flag: true
        }
    );
    let calls = fs.write_calls(p(WAL));
    // 不做第三次嘗試
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    let line1 = calls[0].clone();
    assert_eq!(read_bytes(&fs, WAL), line1[..7].to_vec());

    let b = w.append(req("RX", "device", b"y"));
    assert_eq!(
        b,
        WalAppend {
            seq: 2,
            ok: true,
            loss_flag: false
        }
    );
    let calls = fs.write_calls(p(WAL));
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2][0], b'\n');
    let text = read_text(&fs, WAL);
    let parts: Vec<&str> = text.split_terminator('\n').collect();
    assert_eq!(parts.len(), 2);
    assert!(loads(parts[0]).is_err(), "第一行為殘行，判為無效");
    assert_eq!(seq_of(&parse_dict(parts[1])), Some(2));
}

#[test]
fn mirror_partial_write_completes_suffix_only() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    fs.fail_next_write_partial(p(MIRROR), 3, eacces());
    let a = w.append(req("RX", "uart", b"hello"));
    assert!(a.ok);
    // mirror：無重複前綴，只補寫 p[3..]
    assert_eq!(read_bytes(&fs, MIRROR), b"hello".to_vec());
    assert_eq!(
        fs.write_calls(p(MIRROR)),
        vec![b"hello".to_vec(), b"lo".to_vec()]
    );
    // WAL 只一行 seq=1（DF-17）
    assert_eq!(seqs(&read_text(&fs, WAL)), vec![1]);
    assert_eq!(fs.write_calls(p(WAL)).len(), 1);
    assert_eq!(w.health().write_failures, 0);
}

#[test]
fn startup_seq_is_max_int_seq_in_current_file() {
    let fs = FakeWalFs::new();
    fs.seed(
        p(WAL),
        b"{\"seq\":5,\"dir\":\"RX\"}\n{\"seq\":9,\"dir\":\"RX\"}\n{\"seq\":7,\"dir\":\"RX\"}\n{\"seq\":9223372036854775808,\"dir\":\"RX\"}\nnot json\n{\"seq\":\"x\"}\n",
    );
    let clock = FakeClock::at(MONO_1, WALL_1);
    let w = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        fs.clone(),
        clock.clone(),
    );
    let beyond_i64 = i64::MAX as u64 + 1;
    assert_eq!(w.current_seq(), beyond_i64);
    let a = w.append(req("RX", "device", b"a"));
    assert_eq!(a.seq, beyond_i64 + 1);
    assert_eq!(w.available_from_seq(), Some(5));
    let rows = w
        .tail_raw_with_meta(Some(i128::from(i64::MAX)), None, 10)
        .unwrap()
        .0;
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0].get("seq"),
        Some(&PyValue::Int(PyInt::Small(i128::from(beyond_i64))))
    );
    assert_eq!(
        rows[1].get("seq"),
        Some(&PyValue::Int(PyInt::Small(i128::from(beyond_i64 + 1))))
    );

    let overflow_fs = FakeWalFs::new();
    overflow_fs.seed(p(WAL), b"{\"seq\":18446744073709551616,\"dir\":\"RX\"}\n");
    let overflow_writer = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        overflow_fs.clone(),
        clock,
    );
    assert_eq!(overflow_writer.current_seq(), u64::MAX);
    assert_eq!(
        overflow_writer.health().unhealthy_reason,
        Some("write_failed"),
        "無法表示的既有 seq 應使 writer fail closed"
    );
    let before = read_bytes(&overflow_fs, WAL);
    let overflow = overflow_writer.append(req("RX", "device", b"must-not-duplicate"));
    assert!(!overflow.ok && overflow.loss_flag);
    assert_eq!(overflow.seq, u64::MAX);
    assert_eq!(read_bytes(&overflow_fs, WAL), before);
}

#[test]
fn reset_renames_nonempty_files_independent_suffix() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "uart", b"a"));
    w.append(req("RX", "uart", b"b")); // seq 1、2；WAL 與 mirror 皆非空
                                       // 同秒既有 WAL 歸檔 → WAL 後綴取 .1
    fs.seed(p(&format!("{WAL}.{SUFFIX_1}")), b"old\n");
    let r = w.reset().expect("reset 應成功");
    assert_eq!(r.previous_seq, 2);
    assert_eq!(r.rotated_suffix, format!("{SUFFIX_1}.1"));
    // mirror 依自身既有歸檔獨立取後綴（無既有歸檔 → 無 .1）
    assert!(has_archive(&fs, MIRROR, SUFFIX_1));
    assert!(fs.contents(p(WAL)).is_none(), "WAL 已歸檔");
    let a = w.append(req("RX", "uart", b"c"));
    assert_eq!(a.seq, 1, "reset 後下一筆 seq = 1");

    // 空檔不改名
    let (w2, fs2, _) = writer(DEFAULT_ROTATE);
    let r2 = w2.reset().expect("空檔 reset 應成功");
    assert_eq!(r2.previous_seq, 0);
    assert!(fs2.list_dir(p(DIR)).is_empty(), "空檔不得改名");

    let (w3, fs3, clock3) = writer(DEFAULT_ROTATE);
    w3.append(req("RX", "uart", b"before-reset"));
    fs3.external_unlink(p(WAL));
    fs3.fail_next_opens(p(WAL), 1, enospc());
    clock3.advance(MS_60);
    assert!(!w3.append(req("RX", "uart", b"recreate-pending")).ok);
    w3.reset().expect("pending recreate 時 reset 仍應完成");
    clock3.advance(Duration::from_millis(20));
    assert!(w3.append(req("RX", "uart", b"after-reset")).ok);
    let pending_rows = dict_lines(&read_text(&fs3, WAL));
    assert_eq!(str_of(&pending_rows[0], "dir"), Some("META"));
    assert_eq!(
        str_of(meta_of(&pending_rows[0]), "reason"),
        Some("external_unlink")
    );
    assert_eq!(seq_of(&pending_rows[0]), Some(1));
    assert_eq!(seq_of(&pending_rows[1]), Some(2));
}

#[test]
fn reset_rename_error_propagates_and_keeps_seq() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "uart", b"a"));
    w.append(req("RX", "uart", b"b"));
    fs.fail_next_renames(1, eacces());
    assert!(w.reset().is_err());
    assert_eq!(w.current_seq(), 2);
}

#[test]
fn health_keys_order() {
    let (w, _fs, _) = writer(DEFAULT_ROTATE);
    let d = w.health().to_pydict();
    let keys: Vec<&str> = d.0.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "wal_dir",
            "wal_path",
            "wal_dir_exists",
            "wal_file_exists",
            "wal_dir_writable",
            "current_seq",
            "write_failures",
            "last_write_error",
            "recreated_count",
            "rotate_retry",
            "rotate_deferred",
            "deferred_delete_pending",
            "healthy",
            "unhealthy_reason",
        ]
    );
}

#[test]
fn health_missing_file_after_writes_unhealthy() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "device", b"a"));
    fs.external_unlink(p(WAL)); // 尚未 append 觸發重建
    let h = w.health();
    assert!(!h.healthy);
    assert!(!h.wal_file_exists);
}

#[test]
fn directory_identity_recovers_after_transient_startup_error() {
    let fs = FakeWalFs::new();
    let faulted_fs = Arc::new(TransientDirIdentityFs {
        inner: fs.clone(),
        dir_identity_state: AtomicUsize::new(0),
        fail_next_read: AtomicUsize::new(0),
    });
    let clock = FakeClock::at(MONO_1, WALL_1);
    let w = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        faulted_fs.clone(),
        clock,
    );

    faulted_fs.dir_identity_state.store(1, Ordering::SeqCst);
    assert!(w.append(req("RX", "device", b"alive")).ok);
    assert!(w.health().wal_dir_exists);

    faulted_fs.dir_identity_state.store(2, Ordering::SeqCst);
    fs.set_dir_writable(p(DIR), false);
    fs.external_unlink(p(WAL));
    fs.external_unlink(p(MIRROR));
    assert!(!w.health().wal_dir_exists);
}

#[test]
fn open_failure_at_startup_marks_unhealthy() {
    let fs = FakeWalFs::new();
    fs.set_dir_writable(p(DIR), false);
    let clock = FakeClock::at(MONO_1, WALL_1);
    let fence = Arc::new(Fence::default());
    let fan = WalHealthFanout::new();
    fan.register(fence.clone());
    // 不 panic、不開檔（lazy）
    let w = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        fs.clone(),
        clock.clone(),
    );
    w.set_health_sink(fan.clone());
    assert!(fence.flag(), "啟動即不可寫：fanout 應立即通知既有 fence");
    let h = w.health();
    assert!(!h.healthy);
    assert_eq!(h.unhealthy_reason, Some("dir_unwritable"));
    assert!(fs.contents(p(WAL)).is_none());
    let a = w.append(req("RX", "device", b"a"));
    assert!(!a.ok && a.loss_flag);
    // WAL 與 mirror 是兩條獨立路徑；此處兩者的開檔都失敗，應各計一次。
    assert_eq!(w.health().write_failures, 2);
    // 記憶體不保留未寫紀錄
    assert!(fs.contents(p(WAL)).is_none());

    let read_fs = FakeWalFs::new();
    read_fs.seed(p(WAL), b"{\"seq\":7,\"dir\":\"RX\"}\n");
    let faulted_fs = Arc::new(TransientDirIdentityFs {
        inner: read_fs.clone(),
        dir_identity_state: AtomicUsize::new(1),
        fail_next_read: AtomicUsize::new(1),
    });
    let read_fence = Arc::new(Fence::default());
    let read_fanout = WalHealthFanout::new();
    read_fanout.register(read_fence.clone());
    let read_writer = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        faulted_fs,
        FakeClock::at(MONO_1, WALL_1),
    );
    read_writer.set_health_sink(read_fanout);
    assert!(!read_writer.health().healthy);
    assert_eq!(read_writer.health().unhealthy_reason, Some("write_failed"));
    assert!(read_fence.flag(), "啟動 WAL 讀取失敗應通知所有 fence");
    assert_eq!(read_writer.current_seq(), 0);
    let recovered = read_writer.append(req("RX", "device", b"after-read"));
    assert!(recovered.ok);
    assert_eq!(recovered.seq, 8, "重讀既有 WAL 後才可繼續序號");
    assert!(!read_fence.flag(), "成功重讀後應清除 unhealthy 狀態");
    assert_eq!(seqs(&read_text(&read_fs, WAL)), vec![7, 8]);
}

#[test]
fn tail_latest_and_range_semantics() {
    let (w, _fs, _) = writer(DEFAULT_ROTATE);
    for _ in 0..4 {
        w.append(req("RX", "uart", b"x")); // COM0：seq 1..4
    }
    w.append(WalAppendReq {
        com: "COM1",
        dir: "RX",
        source: "uart",
        payload: b"x",
        cmd_id: None,
        loss_flag: false,
        meta: None,
    }); // seq 5

    let (rows, truncated) = w.tail_raw_with_meta(None, None, 2).unwrap();
    assert_eq!(seq_list(&rows), vec![4, 5]);
    assert!(truncated);

    let (rows, truncated) = w.tail_raw_with_meta(Some(2), None, 2).unwrap();
    assert_eq!(seq_list(&rows), vec![3, 4]);
    assert!(truncated);

    let (rows, truncated) = w.tail_raw_with_meta(Some(4), None, 2).unwrap();
    assert_eq!(seq_list(&rows), vec![5]);
    assert!(!truncated);

    // limit=0（latest）→ 空且 truncated
    let (rows, truncated) = w.tail_raw_with_meta(None, None, 0).unwrap();
    assert!(rows.is_empty());
    assert!(truncated);

    // com 過濾只回該 com
    let (rows, _) = w.tail_raw_with_meta(None, Some("COM1"), 100).unwrap();
    assert_eq!(seq_list(&rows), vec![5]);
    let (rows, _) = w.tail_raw_with_meta(None, Some("COM0"), 100).unwrap();
    assert_eq!(seq_list(&rows), vec![1, 2, 3, 4]);
}

#[test]
fn rows_to_text_lines_keeps_crlf_quirk() {
    // WAL-1.11 KEEP：partial 尾段保留為最後一行（Python 同行為：尾段計算會多出最後一字元）
    let rows = vec![
        PyDict::from_pairs(vec![(
            "payload_b64".to_string(),
            PyValue::from("aGVsbG8NChtbMG0Lf/8="), // b"hello\r\n\x1b[0m\x0b\x7f\xff"
        )]),
        PyDict::from_pairs(vec![(
            "payload_b64".to_string(),
            PyValue::from("w6k="), // "é"
        )]),
    ];
    assert_eq!(
        rows_to_text_lines(&rows),
        vec![
            "hello".to_string(),
            "\\x1b[0m\\x0b\\x7f\\xff\\xc3\\xa9".to_string(),
            "9".to_string(),
        ]
    );
}

#[test]
fn shutdown_syncs_then_closes() {
    let (w, fs, _) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "device", b"a"));
    w.shutdown().expect("shutdown 應成功");
    assert!(fs.sync_calls(p(WAL)) >= 1, "shutdown 必須 fsync");
    // 關閉後 append 回 ok:false（SC-11）
    let a = w.append(req("RX", "device", b"b"));
    assert!(!a.ok);
}

#[test]
fn recreate_meta_matches_contract_schema() {
    let (w, fs, clock) = writer(DEFAULT_ROTATE);
    w.append(req("RX", "device", b"a"));
    fs.external_unlink(p(WAL));
    clock.advance(MS_60);
    w.append(req("RX", "device", b"b"));
    let rec = first_meta_line(&read_text(&fs, WAL));

    let schema_text = std::fs::read_to_string(repo_path("contracts/wal_meta_events.schema.json"))
        .expect("P1 契約 schema 應存在");
    let schema = loads(&schema_text).expect("schema 應為合法 JSON");
    let entries = pv_dict(&schema)
        .get("oneOf")
        .and_then(PyValue::as_array)
        .expect("oneOf 應為陣列");
    let entry = entries
        .iter()
        .find(|e| {
            e.get("title").and_then(PyValue::as_str) == Some("WAL_RECREATED_AFTER_EXTERNAL_UNLINK")
        })
        .expect("schema 應含 WAL_RECREATED_AFTER_EXTERNAL_UNLINK");
    let entry = pv_dict(entry);

    // 外層紀錄（x-outer-record）
    let outer = pv_dict(entry.get("x-outer-record").expect("x-outer-record"));
    for k in ["dir", "source", "com"] {
        assert_eq!(
            str_of(&rec, k),
            outer.get(k).and_then(PyValue::as_str),
            "外層 {k}"
        );
    }
    assert_eq!(rec.get("loss_flag"), outer.get("loss_flag"));

    // required 全部存在；additionalProperties:false
    let props = pv_dict(entry.get("properties").expect("properties"));
    let meta = meta_of(&rec);
    let required = entry
        .get("required")
        .and_then(PyValue::as_array)
        .expect("required");
    for k in required.iter().filter_map(PyValue::as_str) {
        assert!(meta.get(k).is_some(), "缺 required 鍵 {k}");
    }
    assert_eq!(
        entry.get("additionalProperties"),
        Some(&PyValue::Bool(false))
    );
    for k in meta.0.keys() {
        assert!(
            props.get(k).is_some(),
            "額外鍵 {k} 違反 additionalProperties:false"
        );
    }

    // event const
    assert_eq!(
        meta.get("event"),
        props.get("event").and_then(|x| x.get("const"))
    );

    // reason 必須落在 enum
    let reason_enum = props
        .get("reason")
        .and_then(|x| x.get("enum"))
        .and_then(PyValue::as_array)
        .expect("reason enum");
    let reason = str_of(meta, "reason").expect("reason 為字串");
    assert!(
        reason_enum.iter().any(|v| v.as_str() == Some(reason)),
        "reason {reason} 不在 enum"
    );

    // previous_identity：字串且符合 pattern（external_unlink 有舊 identity）
    let pattern = props
        .get("previous_identity")
        .and_then(|x| x.get("pattern"))
        .and_then(PyValue::as_str)
        .expect("previous_identity pattern");
    assert_eq!(pattern, "^[0-9]+:[0-9]+$");
    let pi = str_of(meta, "previous_identity").expect("previous_identity 應為字串");
    let mut parts = pi.splitn(2, ':');
    let ok = matches!(
        (parts.next(), parts.next()),
        (Some(a), Some(b))
            if !a.is_empty()
                && !b.is_empty()
                && a.bytes().all(|c| c.is_ascii_digit())
                && b.bytes().all(|c| c.is_ascii_digit())
    );
    assert!(ok, "previous_identity {pi:?} 不符 pattern");

    // range_known 與 potentially_lost_seq_range 的 if/then
    assert_eq!(meta.get("range_known"), Some(&PyValue::Bool(true)));
    let range = int_list(meta.get("potentially_lost_seq_range")).expect("range 應為整數陣列");
    assert_eq!(range.len(), 2);
    assert!(range[0] >= 1 && range[0] <= range[1]);
}

/// parity-amendments-2026-10-26 #61：暫時性輪替失敗（EACCES）計入 health `rotate_retry`（`wal.py` `_rotate_retry_count`）；
/// 單次失敗仍在立即退避段（`WAL_ROTATE_RETRY_BACKOFF_S` 第 1 段），未轉入延遲佇列，故另兩鍵為 0。
#[test]
fn health_rotate_retry_counts_transient_rename_failure() {
    let (w, fs, _) = writer(ROTATE_200);
    w.set_warn_sink(Arc::new(|_| {}));
    w.append(req("RX", "uart", b"x"));
    fs.fail_next_renames(1, eacces());
    w.append(req("RX", "uart", b"x"));
    let d = w.health().to_pydict();
    assert_eq!(d.get("rotate_retry"), Some(&PyValue::Int(PyInt::Small(1))));
    assert_eq!(d.get("rotate_deferred"), Some(&PyValue::Int(PyInt::Small(0))));
    assert_eq!(
        d.get("deferred_delete_pending"),
        Some(&PyValue::Int(PyInt::Small(0)))
    );
}

// ---------------------------------------------------------------------------
// OD-19：輪替干擾的有界退避與延遲佇列（`origin/feature/rust-refactor` `wal.py`
// `_rotate_if_needed`／`_schedule_rotate_retry_locked`／`tick`；審查 F10、#88 F12）
// ---------------------------------------------------------------------------

fn health_int(w: &WalWriter, key: &str) -> i64 {
    w.health()
        .to_pydict()
        .get(key)
        .and_then(PyValue::as_i64)
        .unwrap_or_else(|| panic!("health 缺 {key}"))
}

fn rotate_counts(w: &WalWriter) -> (i64, i64, i64) {
    (
        health_int(w, "rotate_retry"),
        health_int(w, "rotate_deferred"),
        health_int(w, "deferred_delete_pending"),
    )
}

/// 讓現行檔超過 200 bytes 門檻（一筆 RX 行約 200 bytes）。
fn grow_past_rotate(w: &WalWriter) {
    w.append(req("RX", "uart", b"x"));
    w.append(req("RX", "uart", b"x"));
}

#[test]
fn rotate_backoff_defers_after_three_transient_failures() {
    // Python：前 3 次 EACCES 依 (0.01, 0.05, 0.2) s 退避，第 4 次轉入延遲佇列 → 4/1/1。
    let (w, fs, clock) = writer(ROTATE_200);
    w.set_warn_sink(Arc::new(|_| {}));
    grow_past_rotate(&w);
    let before = rotate_counts(&w);
    assert_eq!(before, (0, 0, 0), "門檻前不得計數");
    fs.fail_next_renames(1000, eacces());
    clock.advance(Duration::from_millis(300));
    for backoff_ms in [11u64, 51, 201, 0] {
        w.append(req("RX", "uart", b"x"));
        clock.advance(Duration::from_millis(backoff_ms));
    }
    assert_eq!(rotate_counts(&w), (4, 1, 1));
    // 已延遲：1 s 內再 append 不嘗試、不計數。
    w.append(req("RX", "uart", b"x"));
    assert_eq!(rotate_counts(&w), (4, 1, 1));
    // 延遲間隔 1 s 到期後再試一次（仍失敗）：retry 加 1，deferred 不重複計（只在轉入時加一）。
    clock.advance(Duration::from_millis(1001));
    w.append(req("RX", "uart", b"x"));
    assert_eq!(rotate_counts(&w), (5, 1, 1));
}

#[test]
fn rotate_retry_not_counted_before_next_at() {
    // Python：rename 持續 EACCES、時鐘不前進，連續 5 次 append → rotate_retry 恰 1（未到 next_at 不嘗試、不計數）。
    let (w, fs, _clock) = writer(ROTATE_200);
    w.set_warn_sink(Arc::new(|_| {}));
    grow_past_rotate(&w);
    fs.fail_next_renames(1000, eacces());
    for _ in 0..5 {
        w.append(req("RX", "uart", b"x"));
    }
    assert_eq!(rotate_counts(&w), (1, 0, 0));
}

#[test]
fn rotate_close_and_sync_dir_transient_errors_count() {
    // Python：輪替 try 區塊內 close(sync=True)／sync_dir 的暫時性 OSError 同樣走 `_schedule_rotate_retry_locked`。
    let (w, fs, clock) = writer(ROTATE_200);
    w.set_warn_sink(Arc::new(|_| {}));
    grow_past_rotate(&w);
    fs.fail_next_handle_syncs(p(WAL), 1, eacces());
    w.append(req("RX", "uart", b"x"));
    assert_eq!(health_int(&w, "rotate_retry"), 1, "close(sync) EACCES 應計數");
    clock.advance(Duration::from_millis(11));
    fs.fail_next_sync_dirs(1, eacces());
    w.append(req("RX", "uart", b"x"));
    assert_eq!(health_int(&w, "rotate_retry"), 2, "sync_dir EACCES 應計數");
    assert!(has_archive(&fs, WAL, SUFFIX_1), "rename 已完成");
}

#[test]
fn rotate_non_transient_error_clears_schedule() {
    // Python：非暫時性錯誤（EIO）→ pop pending、不計 rotate_retry；下一次 append 立即重試。
    let (w, fs, _clock) = writer(ROTATE_200);
    w.set_warn_sink(Arc::new(|_| {}));
    grow_past_rotate(&w);
    fs.fail_next_renames(1, eacces());
    w.append(req("RX", "uart", b"x"));
    fs.fail_next_renames(1, eio());
    // 未到 next_at（10 ms）：不嘗試，EIO 留在佇列。
    w.append(req("RX", "uart", b"x"));
    assert_eq!(health_int(&w, "rotate_retry"), 1);
}

#[test]
fn rotate_schedule_cancelled_when_file_shrinks_or_vanishes() {
    // #88：檔案已低於門檻（外部截短）或已不存在 → 先前排程的輪替不再需要（pending 移除）。
    let (w, fs, clock) = writer(ROTATE_200);
    let warnings = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let warnings = warnings.clone();
        w.set_warn_sink(Arc::new(move |m| warnings.lock().unwrap().push(m.to_string())));
    }
    grow_past_rotate(&w);
    fs.fail_next_renames(4, eacces());
    clock.advance(Duration::from_millis(300));
    for backoff_ms in [11u64, 51, 201, 0] {
        w.append(req("RX", "uart", b"x"));
        clock.advance(Duration::from_millis(backoff_ms));
    }
    assert_eq!(rotate_counts(&w), (4, 1, 1));
    // 截短（identity 不變）→ 低於門檻 → pending 移除，延遲中的數量歸零（累計鍵不倒退）。
    fs.external_truncate(p(WAL), 0);
    w.append(req("RX", "uart", b"x"));
    assert_eq!(rotate_counts(&w), (4, 1, 0));
    // 移除後重新超過門檻並再失敗：重新從第 1 段退避計起（failures 歸零），不直接進延遲。
    grow_past_rotate(&w);
    fs.fail_next_renames(1, eacces());
    w.append(req("RX", "uart", b"x"));
    assert_eq!(rotate_counts(&w), (5, 1, 0));
    let n = warnings.lock().unwrap().iter().filter(|m| m.contains("WAL 輪替失敗")).count();
    // 告警：首次失敗、轉入延遲各一筆；pending 移除後再失敗屬新的首次失敗。
    assert_eq!(n, 3, "{:?}", warnings.lock().unwrap());
}

#[test]
fn rotate_deferred_warning_rate_limited_and_tick_completes() {
    // Python：延遲中每 60 s 最多一筆告警；tick() 在無新寫入時完成延後輪替，並於新現行檔寫
    // `WAL_ROTATED_AFTER_DEFERRAL` META（archived_through_seq = 輪替前最後 seq）。
    let (w, fs, clock) = writer(ROTATE_200);
    let maintenance = w.subscribe_maintenance();
    assert!(!w.has_maintenance());
    let warnings = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let warnings = warnings.clone();
        w.set_warn_sink(Arc::new(move |m| warnings.lock().unwrap().push(m.to_string())));
    }
    grow_past_rotate(&w);
    fs.fail_next_renames(6, eacces());
    clock.advance(Duration::from_millis(300));
    for backoff_ms in [11u64, 51, 201, 1001, 1001] {
        w.append(req("RX", "uart", b"x"));
        clock.advance(Duration::from_millis(backoff_ms));
    }
    // 第 1 次與轉入延遲（第 4 次）告警；第 5 次在 60 s 內不告警。
    let count = |ws: &Arc<Mutex<Vec<String>>>| {
        ws.lock().unwrap().iter().filter(|m| m.contains("WAL 輪替失敗")).count()
    };
    assert_eq!(count(&warnings), 2);
    assert!(w.has_maintenance());
    assert!(maintenance.try_recv().is_ok(), "J11：新增待輪替工作必須喚醒 watcher");
    clock.advance(Duration::from_secs(61));
    assert!(w.tick(), "第 6 次（tick 驅動）仍失敗");
    assert_eq!(count(&warnings), 3, "延遲中滿 60 s 再告警一筆");
    let last_seq = w.current_seq();
    clock.advance(Duration::from_millis(1001));
    assert!(!w.tick(), "rename 不再失敗：tick 完成輪替");
    assert!(!w.has_maintenance());
    assert!(maintenance.try_recv().is_ok(), "J11：完成待輪替工作後移除期限");
    assert_eq!(rotate_counts(&w), (6, 1, 0));
    let text = read_text(&fs, WAL);
    let rows = dict_lines(&text);
    assert_eq!(rows.len(), 1, "新現行檔只有連續性 META：{text}");
    let meta = meta_of(&rows[0]);
    assert_eq!(str_of(meta, "event"), Some("WAL_ROTATED_AFTER_DEFERRAL"));
    assert_eq!(meta.get("archived_through_seq").and_then(PyValue::as_i64), Some(last_seq as i64));
    assert_eq!(seq_of(&rows[0]), Some(last_seq as i64 + 1));
    // 無 pending 時 tick 為 no-op。
    assert!(!w.tick());
    assert_eq!(w.current_seq(), last_seq + 1);
}

// ---------------------------------------------------------------------------
// BC-22 h2（列 146～150）：command_prompt_decision META 契約、輪替分頁與失敗證據
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_command_prompt_decision_meta(
    method: &str,
    heuristic: bool,
    boundary_proven: bool,
    reasons: &[&str],
    epoch: u64,
    prompt_revision: u64,
    snapshot_revision: u64,
    rx_from: u64,
    rx_through: u64,
    wal_after_seq: u64,
    wal_through_seq: u64,
    candidate_start: u64,
    candidate_end: u64,
    cut_start: Option<u64>,
    partial: bool,
) -> PyDict {
    let mut meta = PyDict::new();
    meta.insert("event", PyValue::from("command_prompt_decision"));
    meta.insert("version", PyValue::Int(PyInt::Small(1)));
    meta.insert("method", PyValue::from(method));
    meta.insert("heuristic", PyValue::Bool(heuristic));
    meta.insert("boundary_proven", PyValue::Bool(boundary_proven));
    meta.insert(
        "reasons",
        PyValue::List(reasons.iter().map(|r| PyValue::from(*r)).collect()),
    );
    meta.insert("epoch", PyValue::Int(PyInt::Small(i128::from(epoch))));
    meta.insert(
        "prompt_revision",
        PyValue::Int(PyInt::Small(i128::from(prompt_revision))),
    );
    meta.insert(
        "snapshot_revision",
        PyValue::Int(PyInt::Small(i128::from(snapshot_revision))),
    );
    meta.insert("rx_from", PyValue::Int(PyInt::Small(i128::from(rx_from))));
    meta.insert(
        "rx_through",
        PyValue::Int(PyInt::Small(i128::from(rx_through))),
    );
    meta.insert(
        "wal_after_seq",
        PyValue::Int(PyInt::Small(i128::from(wal_after_seq))),
    );
    meta.insert(
        "wal_through_seq",
        PyValue::Int(PyInt::Small(i128::from(wal_through_seq))),
    );
    meta.insert(
        "candidate_start",
        PyValue::Int(PyInt::Small(i128::from(candidate_start))),
    );
    meta.insert(
        "candidate_end",
        PyValue::Int(PyInt::Small(i128::from(candidate_end))),
    );
    meta.insert(
        "cut_start",
        cut_start
            .map(|v| PyValue::Int(PyInt::Small(i128::from(v))))
            .unwrap_or(PyValue::Null),
    );
    meta.insert("partial", PyValue::Bool(partial));
    meta
}

fn assert_command_prompt_decision_matches_contract_schema(rec: &PyDict) {
    let schema_text = std::fs::read_to_string(repo_path("contracts/wal_meta_events.schema.json"))
        .expect("契約 wal_meta_events.schema.json 應存在");
    let schema = loads(&schema_text).expect("schema 應為合法 JSON");
    let catalog_rev = pv_dict(&schema)
        .get("x-catalog-revision")
        .and_then(PyValue::as_i64)
        .expect("x-catalog-revision 應為整數");
    assert!(
        catalog_rev >= 11,
        "新增 line 靜置／中間候選觀測後 x-catalog-revision 應前進至 >= 11，實際 {catalog_rev}"
    );
    let entries = pv_dict(&schema)
        .get("oneOf")
        .and_then(PyValue::as_array)
        .expect("oneOf 應為陣列");
    let entry = entries
        .iter()
        .find(|e| {
            e.get("title").and_then(PyValue::as_str) == Some("command_prompt_decision")
        })
        .expect("wal_meta_events.schema.json 必須含 command_prompt_decision 分支");
    let entry = pv_dict(entry);

    // 外層紀錄規則（x-outer-record）
    let outer = pv_dict(entry.get("x-outer-record").expect("x-outer-record"));
    assert_eq!(str_of(rec, "dir"), outer.get("dir").and_then(PyValue::as_str));
    assert_eq!(
        str_of(rec, "source"),
        outer.get("source").and_then(PyValue::as_str)
    );
    assert_eq!(rec.get("payload_b64"), Some(&PyValue::from("")));
    assert_eq!(rec.get("len"), Some(&PyValue::from(0)));
    assert_eq!(rec.get("crc32"), Some(&PyValue::from("00000000")));
    assert_eq!(rec.get("loss_flag"), Some(&PyValue::Bool(false)));
    assert!(
        str_of(rec, "cmd_id").is_some_and(|id| !id.is_empty()),
        "外層 cmd_id 必須為非空字串"
    );

    // 內層 required 與 additionalProperties: false
    let props = pv_dict(entry.get("properties").expect("properties"));
    let meta = meta_of(rec);
    let required = entry
        .get("required")
        .and_then(PyValue::as_array)
        .expect("required");
    assert_eq!(
        required.len(),
        17,
        "舊 background 事件仍由 17 個 base required 維持相容"
    );
    for key in [
        "observation_mode",
        "quiet_required_ns",
        "quiet_anchor_mono_ns",
        "decision_mono_ns",
        "rx_activity_generation",
        "candidate_position",
        "decision_kind",
    ] {
        assert!(
            props.get(key).is_some(),
            "line 靜置 META 應定義 {key}"
        );
    }
    for k in required.iter().filter_map(PyValue::as_str) {
        assert!(meta.get(k).is_some(), "缺 required 鍵 {k}");
    }
    assert_eq!(
        entry.get("additionalProperties"),
        Some(&PyValue::Bool(false))
    );
    for k in meta.0.keys() {
        assert!(
            props.get(k).is_some(),
            "額外鍵 {k} 違反 additionalProperties:false"
        );
    }

    assert_eq!(
        meta.get("event"),
        props.get("event").and_then(|x| x.get("const"))
    );
    assert_eq!(
        meta.get("version"),
        props.get("version").and_then(|x| x.get("const"))
    );

    let method_enum = props
        .get("method")
        .and_then(|x| x.get("enum"))
        .and_then(PyValue::as_array)
        .expect("method enum");
    let method = str_of(meta, "method").expect("method 應為字串");
    assert!(
        method_enum.iter().any(|v| v.as_str() == Some(method)),
        "method {method} 不在契約列舉"
    );
    let reason_enum = props
        .get("reasons")
        .and_then(|x| x.get("items"))
        .and_then(|x| x.get("enum"))
        .and_then(PyValue::as_array)
        .expect("reasons items enum");
    let reasons = meta
        .get("reasons")
        .and_then(PyValue::as_array)
        .expect("reasons 應為陣列");
    for r in reasons {
        let s = r.as_str().expect("reason 項應為字串");
        assert!(
            reason_enum.iter().any(|v| v.as_str() == Some(s)),
            "reason {s} 不在契約列舉"
        );
    }
    let has_tx_assumed = reasons
        .iter()
        .any(|v| v.as_str() == Some("tx_boundary_echo_assumed"));
    let has_unknown_origin = reasons
        .iter()
        .any(|v| v.as_str() == Some("unknown_origin"));
    let heuristic = meta
        .get("heuristic")
        .and_then(PyValue::as_bool)
        .expect("heuristic 應為 bool");
    assert_eq!(
        heuristic,
        method == "regex_tail" || has_tx_assumed,
        "heuristic 應在 method=regex_tail 或含 tx_boundary_echo_assumed 時為 true：{meta:?}"
    );
    if has_tx_assumed {
        assert_ne!(
            method, "mutual_echo",
            "tx_boundary_echo_assumed 不得與 mutual_echo 並存：{meta:?}"
        );
        assert!(
            !has_unknown_origin,
            "tx_boundary_echo_assumed 不得與 unknown_origin 並存：{meta:?}"
        );
    }
    let boundary_proven = meta
        .get("boundary_proven")
        .and_then(PyValue::as_bool)
        .expect("boundary_proven 應為 bool");
    if heuristic {
        assert!(!boundary_proven, "heuristic=true 時 boundary_proven 必須為 false");
    }
    if boundary_proven {
        assert!(
            reasons.is_empty(),
            "boundary_proven=true 時 reasons 必須為空"
        );
    } else {
        assert!(
            !reasons.is_empty(),
            "boundary_proven=false 時 reasons 不得為空"
        );
    }
    // 跨欄位座標不變式
    let rx_from = meta.get("rx_from").and_then(PyValue::as_i64).expect("rx_from");
    let rx_through = meta.get("rx_through").and_then(PyValue::as_i64).expect("rx_through");
    let wal_after = meta.get("wal_after_seq").and_then(PyValue::as_i64).expect("wal_after_seq");
    let wal_through = meta
        .get("wal_through_seq")
        .and_then(PyValue::as_i64)
        .expect("wal_through_seq");
    let cand_start = meta
        .get("candidate_start")
        .and_then(PyValue::as_i64)
        .expect("candidate_start");
    let cand_end = meta
        .get("candidate_end")
        .and_then(PyValue::as_i64)
        .expect("candidate_end");
    assert!(rx_from <= rx_through);
    assert!(wal_after <= wal_through);
    assert!(cand_start <= cand_end);
    if let Some(cut) = meta.get("cut_start").and_then(PyValue::as_i64) {
        assert_eq!(cut, cand_start, "cut_start 非 null 時必須等於 candidate_start");
    }
}

#[test]
fn command_prompt_decision_meta_matches_contract_schema() {
    let (w, fs, _clock) = writer(DEFAULT_ROTATE);
    let rx = w.append(req("RX", "device", b"cd /new\r\nroot@t:/new# "));
    assert!(rx.ok);

    let cases = [
        (
            "cmd-exact",
            "exact_literal",
            false,
            true,
            &[][..],
            Some(9u64),
            false,
        ),
        (
            "cmd-mutual",
            "mutual_echo",
            false,
            true,
            &[][..],
            Some(9u64),
            false,
        ),
        (
            "cmd-heuristic-cut",
            "regex_tail",
            true,
            false,
            &["prompt_changed"][..],
            Some(9u64),
            false,
        ),
        (
            "cmd-heuristic-retain",
            "regex_tail",
            true,
            false,
            &["symbol_suffix"][..],
            None,
            true,
        ),
        (
            "cmd-exact-tx-assumed",
            "exact_literal",
            true,
            false,
            &["tx_boundary_echo_assumed"][..],
            Some(9u64),
            false,
        ),
        (
            "cmd-regex-tx-assumed",
            "regex_tail",
            true,
            false,
            &["regex_only", "tx_boundary_echo_assumed"][..],
            Some(9u64),
            false,
        ),
    ];

    for (cmd_id, method, heuristic, boundary_proven, reasons, cut_start, partial) in cases {
        let meta = build_command_prompt_decision_meta(
            method,
            heuristic,
            boundary_proven,
            reasons,
            1,
            2,
            3,
            10,
            31,
            0,
            rx.seq,
            9,
            21,
            cut_start,
            partial,
        );
        let appended = w.append(WalAppendReq {
            com: "COM0",
            dir: "META",
            source: "system",
            payload: b"",
            cmd_id: Some(cmd_id),
            loss_flag: false,
            meta: Some(meta),
        });
        assert!(appended.ok && !appended.loss_flag);
    }

    let rows = dict_lines(&read_text(&fs, WAL));
    let decision_rows: Vec<&PyDict> = rows
        .iter()
        .filter(|r| {
            str_of(r, "dir") == Some("META")
                && str_of(meta_of(r), "event") == Some("command_prompt_decision")
        })
        .collect();
    assert_eq!(decision_rows.len(), 6);
    for rec in decision_rows {
        assert_command_prompt_decision_matches_contract_schema(rec);
    }

    let mirror = read_text(&fs, MIRROR);
    assert!(
        !mirror.contains("command_prompt_decision"),
        "空 payload META 不得寫入 raw.mirror.log：{mirror:?}"
    );
}

/// BC-30（issue 363）：WAL 寫出前的檢查接受 `quiet_starved`，只限 `completed`、早於靜置期限，且不與
/// `quiet_settled`／`quiet_not_reached` 並存；沒有 `quiet_starved` 的 `completed` 仍不得早於靜置期限。
#[test]
fn i363_quiet_starved_meta_is_accepted_only_before_quiet_due() {
    let middle = |quiet: &[&'static str]| -> Vec<&'static str> {
        quiet.iter().copied().chain(["middle_prompt", "post_prompt_lines"]).collect()
    };
    // (說明, reasons, candidate_position, decision_kind, decision_mono_ns, 是否接受)；anchor=100、Q=55。
    let cases = [
        ("中間候選以上限採用", middle(&["quiet_starved"]), "middle", "completed", 154, true),
        ("尾端候選以上限採用", vec!["quiet_starved"], "tail", "completed", 154, true),
        ("滿 Q 採用", middle(&["quiet_settled"]), "middle", "completed", 155, true),
        ("未滿 Q 而沒有 quiet_starved", middle(&["quiet_settled"]), "middle", "completed", 154, false),
        ("已滿 Q 卻記 quiet_starved", middle(&["quiet_starved"]), "middle", "completed", 155, false),
        ("期限結算記 quiet_starved", middle(&["quiet_starved"]), "middle", "deadline", 154, false),
        ("與 quiet_settled 並存", middle(&["quiet_settled", "quiet_starved"]), "middle", "completed", 154, false),
        ("與 quiet_not_reached 並存", vec!["quiet_not_reached", "quiet_starved"], "tail", "deadline", 154, false),
    ];
    for (what, reasons, position, kind, decided_at, accepted) in cases {
        let (w, _fs, _clock) = writer(DEFAULT_ROTATE);
        let is_middle = position == "middle";
        let mut meta = build_command_prompt_decision_meta(
            "exact_literal", is_middle, true, &reasons, 1, 2, 3, 0, 20, 0, 1, 9, 19, Some(9), is_middle,
        );
        meta.insert("observation_mode", PyValue::from("line_quiet"));
        for (key, value) in [
            ("quiet_required_ns", 55),
            ("quiet_anchor_mono_ns", 100),
            ("decision_mono_ns", decided_at),
            ("rx_activity_generation", 7),
        ] {
            meta.insert(key, PyValue::Int(PyInt::Small(value)));
        }
        meta.insert("candidate_position", PyValue::from(position));
        meta.insert("decision_kind", PyValue::from(kind));
        let appended = w.append(WalAppendReq {
            com: "COM0",
            dir: "META",
            source: "system",
            payload: b"",
            cmd_id: Some("cmd-starved"),
            loss_flag: false,
            meta: Some(meta),
        });
        assert_eq!(appended.ok, accepted, "{what}：{appended:?} error={:?}", w.health().last_write_error);
    }
}

#[test]
fn command_prompt_decision_meta_cross_rotation_and_paged_range() {
    let (w, fs, clock) = writer(400);
    let after_seq = w.current_seq();
    let rx1 = b"cd /new\r\nAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\r\n";
    let r1 = w.append(req("RX", "device", rx1));
    assert!(r1.ok);
    clock.advance(Duration::from_secs(1));

    let rx2 = b"PART2\r\n";
    let r2 = w.append(req("RX", "device", rx2));
    assert!(r2.ok);
    clock.advance(Duration::from_secs(1));

    let rx3 = b"root@t:/new# ";
    let r3 = w.append(req("RX", "device", rx3));
    assert!(r3.ok);

    let meta = build_command_prompt_decision_meta(
        "regex_tail",
        true,
        false,
        &["prompt_changed"],
        1,
        1,
        4,
        0,
        (rx1.len() + rx2.len() + rx3.len()) as u64,
        after_seq,
        r3.seq,
        80,
        93,
        Some(80),
        false,
    );
    let m = w.append(WalAppendReq {
        com: "COM0",
        dir: "META",
        source: "system",
        payload: b"",
        cmd_id: Some("cmd-rot-150"),
        loss_flag: false,
        meta: Some(meta),
    });
    assert!(m.ok);

    let archives: Vec<PathBuf> = fs
        .list_dir(p(DIR))
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("raw.wal.ndjson."))
        })
        .collect();
    assert!(!archives.is_empty(), "應產生至少一份歸檔");

    let mut all_rows: Vec<PyDict> = Vec::new();
    for arch in &archives {
        let content = fs.contents(arch).unwrap_or_default();
        all_rows.extend(dict_lines(&String::from_utf8_lossy(&content)));
    }

    // 現行檔以 limit=1 分頁讀取，確認遇到 truncated=true 並續讀到結尾。
    let mut cursor: i128 = 0;
    let mut saw_truncated = false;
    let mut pages = 0usize;
    loop {
        let (page, truncated) = w
            .tail_raw_with_meta(Some(cursor), Some("COM0"), 1)
            .expect("分頁 tail 應成功");
        pages += 1;
        if truncated {
            saw_truncated = true;
        }
        if let Some(last) = page.last() {
            cursor = i128::from(seq_of(last).expect("seq"));
        }
        all_rows.extend(page);
        if !truncated {
            break;
        }
        assert!(pages < 100);
    }
    assert!(saw_truncated && pages >= 2, "應觀測到多頁且 truncated=true");

    let meta_row = all_rows
        .iter()
        .find(|r| {
            str_of(r, "dir") == Some("META")
                && str_of(r, "cmd_id") == Some("cmd-rot-150")
                && str_of(meta_of(r), "event") == Some("command_prompt_decision")
        })
        .expect("應在歸檔或現行檔找到 command_prompt_decision META");
    assert_command_prompt_decision_matches_contract_schema(meta_row);

    let wal_after = meta_of(meta_row)
        .get("wal_after_seq")
        .and_then(PyValue::as_i64)
        .unwrap();
    let wal_through = meta_of(meta_row)
        .get("wal_through_seq")
        .and_then(PyValue::as_i64)
        .unwrap();
    let available = w.available_from_seq().expect("現行檔應非空");
    assert!(
        i128::from(wal_after) + 1 < available,
        "起點已輪替出現行檔（rotated_out=true）"
    );

    let mut rx_rows: Vec<(i64, &PyDict)> = all_rows
        .iter()
        .filter_map(|r| {
            if str_of(r, "dir") != Some("RX") || str_of(r, "com") != Some("COM0") {
                return None;
            }
            let seq = seq_of(r)?;
            (seq > wal_after && seq <= wal_through).then_some((seq, r))
        })
        .collect();
    rx_rows.sort_by_key(|(s, _)| *s);
    rx_rows.dedup_by_key(|(s, _)| *s);
    let mut reconstructed = Vec::new();
    for (_, row) in rx_rows {
        let payload_b64 = str_of(row, "payload_b64").unwrap_or("");
        reconstructed.extend(
            sw_proto::pycompat::a2b_base64_lenient(payload_b64.as_bytes()).expect("base64"),
        );
    }
    let mut expected = Vec::new();
    expected.extend_from_slice(rx1);
    expected.extend_from_slice(rx2);
    expected.extend_from_slice(rx3);
    assert_eq!(reconstructed, expected);
}

#[test]
fn command_prompt_decision_meta_write_failure_surfaces_health_and_loss() {
    // 1. WAL 寫失敗：ok=false, loss_flag=true, healthy=false, unhealthy_reason=write_failed
    let (w, fs, _clock) = writer(DEFAULT_ROTATE);
    let ok_rx = w.append(req("RX", "device", b"cd /new\r\nroot@t:/new# "));
    assert!(ok_rx.ok);
    // 先對正常寫入驗一次契約，確保測試本身綁定契約分支。
    let valid_meta = build_command_prompt_decision_meta(
        "regex_tail",
        true,
        false,
        &["prompt_changed"],
        1,
        1,
        2,
        0,
        22,
        0,
        ok_rx.seq,
        9,
        22,
        Some(9),
        false,
    );
    let ok_meta = w.append(WalAppendReq {
        com: "COM0",
        dir: "META",
        source: "system",
        payload: b"",
        cmd_id: Some("cmd-ok"),
        loss_flag: false,
        meta: Some(valid_meta.clone()),
    });
    assert!(ok_meta.ok);
    let rows = dict_lines(&read_text(&fs, WAL));
    assert_command_prompt_decision_matches_contract_schema(rows.last().unwrap());

    fs.fail_next_writes(p(WAL), 4, PalError::io(28, ENOSPC_MSG));
    let failed_meta = w.append(WalAppendReq {
        com: "COM0",
        dir: "META",
        source: "system",
        payload: b"",
        cmd_id: Some("cmd-fail-wal"),
        loss_flag: false,
        meta: Some(valid_meta.clone()),
    });
    assert!(!failed_meta.ok);
    assert!(failed_meta.loss_flag);
    let h = w.health();
    assert!(!h.healthy);
    assert_eq!(h.unhealthy_reason, Some("write_failed"));
    assert!(h.write_failures >= 1);
    assert!(h.last_write_error.as_deref().unwrap_or("").contains("No space left"));

    // 2. mirror 寫失敗（RX 時失敗）：write_failures 遞增且 last_write_error 保留錯誤
    let (w2, fs2, _clock2) = writer(DEFAULT_ROTATE);
    fs2.fail_next_writes(p(MIRROR), 4, PalError::io(28, ENOSPC_MSG));
    let rx_mirror_fail = w2.append(req("RX", "device", b"cd /new\r\nroot@t:/new# "));
    assert!(!rx_mirror_fail.ok, "mirror 寫失敗時 WalAppend.ok 應為 false");
    assert!(!rx_mirror_fail.loss_flag, "WAL 主檔已成功寫入，loss_flag 為 false");
    let h2 = w2.health();
    assert!(h2.write_failures >= 1);
    assert!(h2.last_write_error.as_deref().unwrap_or("").contains("No space left"));
}

#[test]
fn command_prompt_decision_meta_rejects_invalid_cross_field_coordinates() {
    let invalid_cases = [
        (
            "cut_start_mismatch",
            build_command_prompt_decision_meta(
                "regex_tail",
                true,
                false,
                &["prompt_changed"],
                1,
                1,
                2,
                100,
                150,
                20,
                23,
                30,
                50,
                Some(31),
                false,
            ),
            "cut_start",
        ),
        (
            "candidate_inverted",
            build_command_prompt_decision_meta(
                "regex_tail",
                true,
                false,
                &["prompt_changed"],
                1,
                1,
                2,
                100,
                150,
                20,
                23,
                51,
                50,
                Some(51),
                false,
            ),
            "candidate_start",
        ),
        (
            "rx_inverted",
            build_command_prompt_decision_meta(
                "exact_literal",
                false,
                true,
                &[],
                1,
                1,
                2,
                151,
                150,
                20,
                23,
                30,
                50,
                Some(30),
                false,
            ),
            "rx_from",
        ),
        (
            "wal_seq_inverted",
            build_command_prompt_decision_meta(
                "exact_literal",
                false,
                true,
                &[],
                1,
                1,
                2,
                100,
                150,
                24,
                23,
                30,
                50,
                Some(30),
                false,
            ),
            "wal_after_seq",
        ),
        (
            "mutual_echo_with_tx_assumed",
            build_command_prompt_decision_meta(
                "mutual_echo",
                true,
                false,
                &["tx_boundary_echo_assumed"],
                1,
                1,
                2,
                100,
                150,
                20,
                23,
                30,
                50,
                Some(30),
                false,
            ),
            "tx_boundary_echo_assumed",
        ),
    ];

    for (label, bad_meta, expected_err_substr) in invalid_cases {
        let (w, fs, _clock) = writer(DEFAULT_ROTATE);
        let ok_rx = w.append(req("RX", "device", b"cd /new\r\nroot@t:/new# "));
        assert!(ok_rx.ok);
        let seq_before = w.current_seq();

        let res = w.append(WalAppendReq {
            com: "COM0",
            dir: "META",
            source: "system",
            payload: b"",
            cmd_id: Some(label),
            loss_flag: false,
            meta: Some(bad_meta),
        });
        assert!(
            !res.ok && res.loss_flag,
            "{label}: 違規 META 必須拒絕寫入並回報 ok=false, loss_flag=true：{res:?}"
        );
        assert_eq!(
            w.current_seq(),
            seq_before,
            "{label}: 拒絕違規 META 不得推進 seq"
        );
        let rows = dict_lines(&read_text(&fs, WAL));
        let leaked = rows
            .iter()
            .filter(|r| {
                str_of(r, "dir") == Some("META")
                    && str_of(meta_of(r), "event") == Some("command_prompt_decision")
            })
            .count();
        assert_eq!(leaked, 0, "{label}: 違規 META 不得寫入 WAL");

        let health = w.health();
        assert!(!health.healthy, "{label}: 拒絕違規 META 後健康狀態必須轉為 unhealthy");
        assert_eq!(
            health.unhealthy_reason,
            Some("write_failed"),
            "{label}: unhealthy_reason 應為 write_failed"
        );
        assert_eq!(health.write_failures, 1, "{label}: write_failures 應遞增");
        assert!(
            health
                .last_write_error
                .as_deref()
                .unwrap_or("")
                .contains(expected_err_substr),
            "{label}: last_write_error 應含 {expected_err_substr}，實際 {:?}",
            health.last_write_error
        );
    }
}

/// 蒐集 `paths` 內所有列：回傳依檔案順序的 `(dir, seq, event, payload)`（META 列的 `event` 有值、payload 為空；RX 列相反）。
/// 檔案必須存在、為合法 UTF-8、以換行結尾，且每個實體行都是 JSON object：殘行或壞行一律失敗，不得略過。
fn collect_wal_rows_from(fs: &FakeWalFs, paths: &[PathBuf]) -> Vec<(String, i64, String, Vec<u8>)> {
    let mut rows = Vec::new();
    for path in paths {
        let bytes = fs.contents(path).unwrap_or_else(|| panic!("{} 應存在", path.display()));
        let text = String::from_utf8(bytes).expect("WAL 檔案應為 UTF-8（payload 已 base64）");
        assert!(text.is_empty() || text.ends_with('\n'), "{} 尾端有殘行", path.display());
        for row in text.lines().map(parse_dict) {
            let seq = seq_of(&row).expect("每列都有 seq");
            let dir = str_of(&row, "dir").unwrap_or("").to_string();
            let event = if dir == "META" {
                str_of(meta_of(&row), "event").unwrap_or("").to_string()
            } else {
                String::new()
            };
            let payload = if dir == "RX" {
                sw_proto::pycompat::a2b_base64_lenient(
                    str_of(&row, "payload_b64").unwrap_or("").as_bytes(),
                )
                .expect("payload_b64 應為合法 base64")
            } else {
                Vec::new()
            };
            rows.push((dir, seq, event, payload));
        }
    }
    rows
}

/// 目前 WAL 歸檔＋現行檔的路徑（歸檔名依字典序排在現行檔之前或之後皆可，呼叫端以 seq 排序比對）。
fn all_wal_paths(fs: &FakeWalFs) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs
        .list_dir(p(DIR))
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("raw.wal.ndjson"))
        })
        .collect();
    paths.sort();
    paths
}

/// issue 444 V2：收緊 WAL／mirror 權限失敗不得停止記錄；整個 writer 生命週期（含輪替重開、外部刪檔重建）只告警一次。
/// 外部刪檔重建後，現行檔必須含重建 META 與重建後的 RX。
#[test]
fn tighten_failure_keeps_recording_and_warns_once() {
    let (w, fs, clock) = writer(ROTATE_200);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let warning_sink = warnings.clone();
    w.set_warn_sink(Arc::new(move |line| {
        warning_sink.lock().unwrap().push(line.to_string());
    }));
    // 每次開檔（WAL、mirror、輪替後重開、外部刪檔重建）都回報收緊失敗。
    fs.fail_next_tightens(100, PalError::io(1, "[Errno 1] Operation not permitted"));
    let mut expected: Vec<(i64, Vec<u8>)> = Vec::new();
    for payload in [b"r1".as_slice(), b"r2", b"r3"] {
        let res = w.append(req("RX", "uart", payload));
        assert!(res.ok, "收緊失敗不得讓記錄失敗");
        expected.push((res.seq as i64, payload.to_vec()));
    }
    // 外部刪檔前：歸檔＋現行檔的 RX 必須逐筆（seq、payload）與寫入的一致，不漏、不重。
    let mut before: Vec<(i64, Vec<u8>)> = collect_wal_rows_from(&fs, &all_wal_paths(&fs))
        .into_iter()
        .filter(|(dir, ..)| dir == "RX")
        .map(|(_, seq, _, payload)| (seq, payload))
        .collect();
    before.sort_by_key(|(seq, _)| *seq);
    assert_eq!(before, expected, "刪檔前每一筆都必須已寫入且不重複");
    fs.external_unlink(p(WAL));
    clock.advance(MS_60);
    let res = w.append(req("RX", "uart", b"y-after-recreate"));
    assert!(res.ok);
    // 外部刪檔重建後：只看現行檔，依序恰為「重建 META、後續 RX」，含序號與 payload。
    let after = collect_wal_rows_from(&fs, &[p(WAL).to_path_buf()]);
    assert_eq!(after.len(), 2, "現行檔應只有重建 META 與後續 RX：{after:?}");
    let last = expected.last().unwrap().0;
    assert_eq!(
        (after[0].0.as_str(), after[0].1, after[0].2.as_str()),
        ("META", last + 1, "WAL_RECREATED_AFTER_EXTERNAL_UNLINK"),
        "重建 META 的序號接在刪檔前最後一筆之後"
    );
    assert_eq!(res.seq as i64, last + 2);
    assert_eq!(
        (after[1].0.as_str(), after[1].1, after[1].3.as_slice()),
        ("RX", last + 2, b"y-after-recreate".as_slice())
    );

    let health = w.health();
    assert!(health.healthy, "{:?}", health.last_write_error);
    assert_eq!(health.write_failures, 0);
    assert!(fs.open_calls(p(WAL)) >= 3, "輪替與重建都應重開檔案");
    let tighten_warnings: Vec<String> = warnings
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains("收緊"))
        .cloned()
        .collect();
    assert_eq!(tighten_warnings.len(), 1, "{tighten_warnings:?}");
    assert!(tighten_warnings[0].contains("Operation not permitted"));
}

/// issue 444 V2：收緊成功時不產生任何收緊告警。
#[test]
fn no_tighten_warning_when_tighten_succeeds() {
    let (w, _fs, _) = writer(DEFAULT_ROTATE);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let warning_sink = warnings.clone();
    w.set_warn_sink(Arc::new(move |line| {
        warning_sink.lock().unwrap().push(line.to_string());
    }));
    assert!(w.append(req("RX", "uart", b"x")).ok);
    assert!(warnings.lock().unwrap().is_empty());
}

/// 覆蓋 `validate_command_prompt_decision_meta_dict` 的欄位結構、型別、原因枚舉與靜置觀測不變式。
#[test]
fn command_prompt_decision_meta_rejects_schema_and_rule_violations() {
    let base_plain = || {
        build_command_prompt_decision_meta(
            "exact_literal",
            false,
            true,
            &[],
            1,
            1,
            2,
            100,
            150,
            20,
            23,
            30,
            50,
            Some(30),
            false,
        )
    };
    let base_obs = |reasons: &[&str], heuristic: bool, pos: &str, kind: &str, decided_at: i128| {
        let mut meta = build_command_prompt_decision_meta(
            "exact_literal",
            heuristic,
            true,
            reasons,
            1,
            1,
            2,
            100,
            150,
            20,
            23,
            30,
            50,
            Some(30),
            false,
        );
        meta.insert("observation_mode", PyValue::from("line_quiet"));
        meta.insert("quiet_required_ns", PyValue::Int(PyInt::Small(55)));
        meta.insert("quiet_anchor_mono_ns", PyValue::Int(PyInt::Small(100)));
        meta.insert("decision_mono_ns", PyValue::Int(PyInt::Small(decided_at)));
        meta.insert("rx_activity_generation", PyValue::Int(PyInt::Small(7)));
        meta.insert("candidate_position", PyValue::from(pos));
        meta.insert("decision_kind", PyValue::from(kind));
        meta
    };

    let mut invalid_cases: Vec<(&str, PyDict, &str)> = Vec::new();
    let mut partial_obs = base_plain();
    partial_obs.insert("observation_mode", PyValue::from("line_quiet"));
    invalid_cases.push(("partial_obs_fields", partial_obs, "全缺或成套"));

    let mut extra_field = base_plain();
    extra_field.insert("unexpected_key", PyValue::Int(PyInt::Small(1)));
    invalid_cases.push(("extra_field_count", extra_field, "欄位數必須為 17"));

    let mut bad_version = base_plain();
    bad_version.insert("version", PyValue::Int(PyInt::Small(2)));
    invalid_cases.push(("bad_version", bad_version, "version 必須為 1"));

    let mut bad_method = base_plain();
    bad_method.insert("method", PyValue::from("bogus"));
    invalid_cases.push(("bad_method", bad_method, "非法 method"));

    let mut bad_heuristic = base_plain();
    bad_heuristic.insert("heuristic", PyValue::from("yes"));
    invalid_cases.push(("bad_heuristic_type", bad_heuristic, "heuristic 須為布林"));

    let mut bad_boundary = base_plain();
    bad_boundary.insert("boundary_proven", PyValue::Int(PyInt::Small(1)));
    invalid_cases.push(("bad_boundary_type", bad_boundary, "boundary_proven 須為布林"));

    let mut bad_partial = base_plain();
    bad_partial.insert("partial", PyValue::Null);
    invalid_cases.push(("bad_partial_type", bad_partial, "partial 須為布林"));

    let mut bad_reasons_type = base_plain();
    bad_reasons_type.insert("reasons", PyValue::from("not-list"));
    invalid_cases.push(("bad_reasons_type", bad_reasons_type, "reasons 須為陣列"));

    let mut bad_reason_item = base_plain();
    bad_reason_item.insert("reasons", PyValue::List(vec![PyValue::Int(PyInt::Small(1))]));
    invalid_cases.push(("bad_reason_item", bad_reason_item, "reason 須為字串"));

    let mut unknown_reason = base_plain();
    unknown_reason.insert("reasons", PyValue::List(vec![PyValue::from("made_up")]));
    invalid_cases.push(("unknown_reason", unknown_reason, "非法 reason"));

    let mut dup_reason = build_command_prompt_decision_meta(
        "regex_tail",
        true,
        false,
        &["regex_only", "regex_only"],
        1, 1, 2, 100, 150, 20, 23, 30, 50, Some(30), false,
    );
    let _ = &mut dup_reason;
    invalid_cases.push(("dup_reason", dup_reason, "重複 reason"));

    let mut bad_cut_start = base_plain();
    bad_cut_start.insert("cut_start", PyValue::from("thirty"));
    invalid_cases.push(("bad_cut_start_type", bad_cut_start, "cut_start 須為非負整數或 null"));

    invalid_cases.push((
        "tx_assumed_with_unknown_origin",
        build_command_prompt_decision_meta(
            "exact_literal",
            true,
            false,
            &["tx_boundary_echo_assumed", "unknown_origin"],
            1, 1, 2, 100, 150, 20, 23, 30, 50, Some(30), false,
        ),
        "unknown_origin",
    ));
    invalid_cases.push((
        "tx_assumed_needs_heuristic_and_unproven",
        build_command_prompt_decision_meta(
            "exact_literal",
            false,
            true,
            &["tx_boundary_echo_assumed"],
            1, 1, 2, 100, 150, 20, 23, 30, 50, Some(30), false,
        ),
        "heuristic=true",
    ));
    invalid_cases.push((
        "regex_tail_not_heuristic",
        build_command_prompt_decision_meta(
            "regex_tail",
            false,
            false,
            &["regex_only"],
            1, 1, 2, 100, 150, 20, 23, 30, 50, Some(30), false,
        ),
        "regex_tail 必須",
    ));
    invalid_cases.push((
        "mutual_echo_heuristic_true",
        build_command_prompt_decision_meta(
            "mutual_echo",
            true,
            true,
            &[],
            1, 1, 2, 100, 150, 20, 23, 30, 50, Some(30), false,
        ),
        "mutual_echo 的 heuristic 必須為 false",
    ));
    invalid_cases.push((
        "exact_literal_heuristic_without_reason",
        build_command_prompt_decision_meta(
            "exact_literal",
            true,
            false,
            &["regex_only"],
            1, 1, 2, 100, 150, 20, 23, 30, 50, Some(30), false,
        ),
        "exact_literal 的 heuristic 必須為 false",
    ));
    invalid_cases.push((
        "boundary_proven_with_uncertainty_reason",
        build_command_prompt_decision_meta(
            "exact_literal",
            false,
            true,
            &["rx_trimmed"],
            1, 1, 2, 100, 150, 20, 23, 30, 50, Some(30), false,
        ),
        "boundary_proven=true 只允許靜置原因",
    ));
    invalid_cases.push((
        "boundary_unproven_empty_reasons",
        build_command_prompt_decision_meta(
            "exact_literal",
            false,
            false,
            &[],
            1, 1, 2, 100, 150, 20, 23, 30, 50, Some(30), false,
        ),
        "boundary_proven=false 時 reasons 不得為空",
    ));
    invalid_cases.push((
        "middle_prompt_without_post_prompt_lines",
        base_obs(&["middle_prompt", "quiet_settled"], true, "middle", "completed", 160),
        "middle_prompt 與 post_prompt_lines 必須同時出現",
    ));
    invalid_cases.push((
        "quiet_settled_with_quiet_not_reached",
        base_obs(&["quiet_settled", "quiet_not_reached"], false, "tail", "deadline", 160),
        "quiet_settled 與 quiet_not_reached 不得並存",
    ));
    invalid_cases.push((
        "obs_reason_without_obs_fields",
        build_command_prompt_decision_meta(
            "exact_literal",
            false,
            true,
            &["quiet_settled"],
            1, 1, 2, 100, 150, 20, 23, 30, 50, Some(30), false,
        ),
        "缺少 line 決策觀測",
    ));

    let mut bad_obs_mode = base_obs(&["quiet_settled"], false, "tail", "completed", 160);
    bad_obs_mode.insert("observation_mode", PyValue::from("other"));
    invalid_cases.push(("bad_obs_mode", bad_obs_mode, "observation_mode 必須為 line_quiet"));

    let mut bad_pos = base_obs(&["quiet_settled"], false, "head", "completed", 160);
    let _ = &mut bad_pos;
    invalid_cases.push(("bad_candidate_position", bad_pos, "非法 candidate_position"));

    let mut bad_kind = base_obs(&["quiet_settled"], false, "tail", "timeout", 160);
    let _ = &mut bad_kind;
    invalid_cases.push(("bad_decision_kind", bad_kind, "非法 decision_kind"));

    invalid_cases.push((
        "pos_middle_without_middle_reason",
        base_obs(&["quiet_settled"], false, "middle", "completed", 160),
        "candidate_position=middle 必須與 middle_prompt 一致",
    ));
    invalid_cases.push((
        "middle_prompt_heuristic_false",
        base_obs(&["middle_prompt", "post_prompt_lines", "quiet_settled"], false, "middle", "completed", 160),
        "middle_prompt 必須為 heuristic=true",
    ));
    invalid_cases.push((
        "deadline_without_quiet_not_reached",
        base_obs(&["quiet_settled"], false, "tail", "deadline", 160),
        "deadline 必須含 quiet_not_reached",
    ));
    invalid_cases.push((
        "completed_with_quiet_not_reached",
        base_obs(&["quiet_not_reached"], false, "tail", "completed", 160),
        "completed 不得含 quiet_not_reached",
    ));
    invalid_cases.push((
        "middle_completed_without_quiet_reason",
        base_obs(&["middle_prompt", "post_prompt_lines"], true, "middle", "completed", 160),
        "middle 候選必須符合結算點的靜置原因",
    ));

    for (label, bad_meta, expected_err_substr) in invalid_cases {
        let (w, fs, _clock) = writer(DEFAULT_ROTATE);
        let res = w.append(WalAppendReq {
            com: "COM0",
            dir: "META",
            source: "system",
            payload: b"",
            cmd_id: Some(label),
            loss_flag: false,
            meta: Some(bad_meta),
        });
        assert!(!res.ok && res.loss_flag, "{label} 必須拒收：{res:?}");
        assert_eq!(w.current_seq(), 0, "{label} 不得推進 seq");
        assert!(fs.contents(p(WAL)).unwrap_or_default().is_empty(), "{label} 不得寫入 WAL");
        let health = w.health();
        assert!(!health.healthy && health.unhealthy_reason == Some("write_failed"), "{label}");
        assert_eq!(health.write_failures, 1, "{label}");
        assert!(
            health.last_write_error.as_deref().unwrap_or("").contains(expected_err_substr),
            "{label}: 預期含 {expected_err_substr:?}，實際 {:?}",
            health.last_write_error
        );
    }
}

/// 覆蓋 `WalWriter::reset` 與啟動重載失敗路徑（關閉後 reset、sync／size／rename 失敗、啟動讀失敗後重試仍失敗）。
#[test]
fn wal_reset_and_startup_reload_error_paths() {
    let expect_reset_err = |res: Result<_, PalError>, msg: &str| match res {
        Err(err) => err,
        Ok(_) => panic!("{msg}"),
    };

    // 1. writer 關閉後 reset 必回 WalClosed
    let (w, _fs, _clock) = writer(DEFAULT_ROTATE);
    w.shutdown().expect("shutdown");
    let err = expect_reset_err(w.reset(), "已關閉的 writer 不得 reset");
    assert!(err.py_message.contains("WalClosed"), "{}", err.py_message);

    // 2. reset 時 handle sync 失敗 → 回錯誤且重新開回 handle，後續 append 仍可寫入
    let (w, fs, _clock) = writer(DEFAULT_ROTATE);
    assert!(w.append(req("RX", "device", b"before-sync-fail")).ok);
    fs.fail_next_handle_syncs(p(WAL), 1, PalError::io(5, "[Errno 5] sync fail"));
    let err = expect_reset_err(w.reset(), "sync 失敗時 reset 應回錯誤");
    assert!(err.py_message.contains("sync fail"), "{}", err.py_message);
    assert!(w.append(req("RX", "device", b"after-sync-fail")).ok);

    // 3. reset 時 rename 失敗 → 回錯誤，舊檔保留
    let (w, fs, _clock) = writer(DEFAULT_ROTATE);
    assert!(w.append(req("RX", "device", b"before-rename-fail")).ok);
    fs.fail_next_renames(1, PalError::io(13, "[Errno 13] rename denied"));
    let err = expect_reset_err(w.reset(), "rename 失敗時 reset 應回錯誤");
    assert!(err.py_message.contains("rename denied"), "{}", err.py_message);
    assert!(read_text(&fs, WAL).contains("YmVmb3JlLXJlbmFtZS1mYWls"));

    // 4. 啟動讀失敗後，append 時重新載入仍失敗 → ok=false、loss_flag=true、write_failures 遞增
    struct ConfigurableFailFs {
        inner: Arc<FakeWalFs>,
        fail_read: AtomicUsize,
        fail_size: AtomicUsize,
    }
    impl WalFs for ConfigurableFailFs {
        fn open_append(&self, path: &Path) -> sw_pal::PalResult<Box<dyn sw_pal::WalFile>> {
            self.inner.open_append(path)
        }
        fn path_identity(&self, path: &Path) -> sw_pal::PalResult<Option<FileIdentity>> {
            self.inner.path_identity(path)
        }
        fn size(&self, path: &Path) -> sw_pal::PalResult<Option<u64>> {
            if self.fail_size.load(Ordering::SeqCst) > 0 {
                return Err(PalError::io(5, "[Errno 5] size fail"));
            }
            self.inner.size(path)
        }
        fn tail_needs_termination(&self, path: &Path) -> sw_pal::PalResult<bool> {
            Ok(self.inner.tail_needs_termination(path))
        }
        fn read_all(&self, path: &Path) -> sw_pal::PalResult<Option<Vec<u8>>> {
            if self.fail_read.load(Ordering::SeqCst) > 0 {
                return Err(PalError::io(5, "[Errno 5] read fail"));
            }
            self.inner.read_all(path)
        }
        fn open_read(&self, path: &Path) -> sw_pal::PalResult<Option<Box<dyn sw_pal::WalReadFile>>> {
            if self.fail_read.load(Ordering::SeqCst) > 0 {
                return Err(PalError::io(5, "[Errno 5] open_read fail"));
            }
            self.inner.open_read(path)
        }
        fn rename_noreplace_or_suffix(&self, from: &Path, base_to: &Path) -> sw_pal::PalResult<PathBuf> {
            self.inner.rename_noreplace_or_suffix(from, base_to)
        }
        fn sync_dir(&self, dir: &Path) -> sw_pal::PalResult<()> {
            self.inner.sync_dir(dir)
        }
        fn ensure_dir(&self, dir: &Path) -> sw_pal::PalResult<()> {
            self.inner.ensure_dir(dir)
        }
        fn dir_writable(&self, dir: &Path) -> bool {
            self.inner.dir_writable(dir)
        }
    }
    let inner = FakeWalFs::new();
    inner.seed(p(WAL), b"{\"seq\":1}\n");
    let failing = Arc::new(ConfigurableFailFs {
        inner: inner.clone(),
        fail_read: AtomicUsize::new(1),
        fail_size: AtomicUsize::new(0),
    });
    let w_fail = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        failing.clone(),
        FakeClock::at(MONO_1, WALL_1),
    );
    let r = w_fail.append(req("RX", "device", b"x"));
    assert!(!r.ok && r.loss_flag, "啟動讀失敗且重載失敗時應拒絕寫入：{r:?}");
    let h = w_fail.health();
    assert_eq!(h.unhealthy_reason, Some("write_failed"));
    assert_eq!(h.write_failures, 1);
    assert!(h.last_write_error.as_deref().unwrap_or("").contains("open_read fail"));

    // 5. reset 時 fs.size 失敗 → 回錯誤且重新開回 handle
    let inner2 = FakeWalFs::new();
    let failing2 = Arc::new(ConfigurableFailFs {
        inner: inner2.clone(),
        fail_read: AtomicUsize::new(0),
        fail_size: AtomicUsize::new(0),
    });
    let w2 = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(DIR),
            rotate_bytes: DEFAULT_ROTATE,
        },
        failing2.clone(),
        FakeClock::at(MONO_1, WALL_1),
    );
    assert!(w2.append(req("RX", "device", b"ok")).ok);
    failing2.fail_size.store(1, Ordering::SeqCst);
    let err = expect_reset_err(w2.reset(), "size 查詢失敗時 reset 應回錯誤");
    assert!(err.py_message.contains("size fail"), "{}", err.py_message);
}
