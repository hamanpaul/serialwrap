//! F5（FR-io-05）：WAL 啟動掃描與反向讀取的記憶體上限與超長／損壞列回歸測試。
//!
//! 使用自訂 `#[global_allocator]` 量測單次操作的堆配置峰值增量，並以串流產生的虛擬檔案提供 64 MiB 尾列
//! （測試夾具本身不佔 64 MiB 記憶體，執行快速且跨平台決定性）。

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sw_core::wal::{WalConfig, WalWriter};
use sw_pal::{
    Clock, FileIdentity, PalError, PalErrorKind, PalResult, WalFile, WalFs, WalReadFile,
    WalWriteError,
};
use sw_proto::pycompat::b2a_base64;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::wal_types::{crc32_hex, WalRecord};

struct TrackingAlloc;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn record_peak(v: usize) {
    let mut cur = PEAK_BYTES.load(Ordering::Relaxed);
    while v > cur {
        match PEAK_BYTES.compare_exchange_weak(cur, v, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(next) => cur = next,
        }
    }
}

unsafe impl GlobalAlloc for TrackingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let live = LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            record_peak(live);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            let live = LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            record_peak(live);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old_size = layout.size();
        let live_now = LIVE_BYTES.load(Ordering::Relaxed);
        if new_size > old_size {
            record_peak(live_now.saturating_add(new_size - old_size));
        }
        let out = unsafe { System.realloc(ptr, layout, new_size) };
        if !out.is_null() {
            if new_size >= old_size {
                let live =
                    LIVE_BYTES.fetch_add(new_size - old_size, Ordering::Relaxed) + (new_size - old_size);
                record_peak(live);
            } else {
                LIVE_BYTES.fetch_sub(old_size - new_size, Ordering::Relaxed);
            }
        }
        out
    }
}

#[global_allocator]
static ALLOC: TrackingAlloc = TrackingAlloc;

static SERIAL: Mutex<()> = Mutex::new(());

/// 量測 `f` 執行期間相對於起點的堆配置峰值增量（bytes）與耗時。
fn measure_peak<R>(f: impl FnOnce() -> R) -> (R, usize, Duration) {
    let base = LIVE_BYTES.load(Ordering::SeqCst);
    PEAK_BYTES.store(base, Ordering::SeqCst);
    let t0 = Instant::now();
    let res = f();
    let elapsed = t0.elapsed();
    let peak = PEAK_BYTES.load(Ordering::SeqCst).saturating_sub(base);
    (res, peak, elapsed)
}

struct StubClock;

impl Clock for StubClock {
    fn subscribe_changes(&self) -> sw_pal::clock::ClockChanges {
        sw_pal::clock::never_changes()
    }

    fn mono_ns(&self) -> u64 {
        1_000_000_000
    }
    fn sleep(&self, _d: Duration) {}
    fn wall_unix_us(&self) -> i64 {
        1_766_534_400_000_000
    }
    fn local_utc_offset_s(&self) -> i32 {
        0
    }
}

/// 分段虛擬內容：以極小記憶體表示數十 MiB 的 WAL 檔案。
#[derive(Clone)]
enum Segment {
    Bytes(Arc<Vec<u8>>),
    Repeat { byte: u8, len: u64 },
}

impl Segment {
    fn len(&self) -> u64 {
        match self {
            Segment::Bytes(b) => b.len() as u64,
            Segment::Repeat { len, .. } => *len,
        }
    }
}

struct VirtualWalFs {
    wal_path: PathBuf,
    segments: Vec<Segment>,
    total_len: u64,
    read_bytes: AtomicU64,
    max_request: AtomicU64,
}

impl VirtualWalFs {
    fn new(wal_path: PathBuf, segments: Vec<Segment>) -> Arc<Self> {
        let total_len = segments.iter().map(Segment::len).sum();
        Arc::new(Self {
            wal_path,
            segments,
            total_len,
            read_bytes: AtomicU64::new(0),
            max_request: AtomicU64::new(0),
        })
    }

    fn read_slice(&self, offset: u64, buf: &mut [u8]) -> usize {
        if offset >= self.total_len || buf.is_empty() {
            return 0;
        }
        let max_req = buf.len() as u64;
        self.max_request.fetch_max(max_req, Ordering::Relaxed);
        let mut remaining = buf;
        let mut cursor = offset;
        let mut seg_start = 0u64;
        let mut copied = 0usize;
        for seg in &self.segments {
            let seg_len = seg.len();
            let seg_end = seg_start + seg_len;
            if cursor >= seg_end {
                seg_start = seg_end;
                continue;
            }
            let in_seg = (cursor - seg_start) as usize;
            let avail = (seg_end - cursor) as usize;
            let take = remaining.len().min(avail);
            match seg {
                Segment::Bytes(bytes) => {
                    remaining[..take].copy_from_slice(&bytes[in_seg..in_seg + take]);
                }
                Segment::Repeat { byte, .. } => {
                    remaining[..take].fill(*byte);
                }
            }
            copied += take;
            cursor += take as u64;
            remaining = &mut remaining[take..];
            seg_start = seg_end;
            if remaining.is_empty() {
                break;
            }
        }
        self.read_bytes.fetch_add(copied as u64, Ordering::Relaxed);
        copied
    }
}

struct VirtualReadFile(Arc<VirtualWalFs>);

impl WalReadFile for VirtualReadFile {
    fn identity(&self) -> PalResult<FileIdentity> {
        Ok(FileIdentity(1, 1))
    }
    fn len(&self) -> PalResult<u64> {
        Ok(self.0.total_len)
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> PalResult<usize> {
        Ok(self.0.read_slice(offset, buf))
    }
}

struct NoopWalFile;

impl WalFile for NoopWalFile {
    fn write_all_flush(&mut self, _bytes: &[u8]) -> Result<(), WalWriteError> {
        Err(WalWriteError {
            sent: 0,
            error: PalError::plain(PalErrorKind::Unsupported, "readonly virtual fs"),
        })
    }
    fn sync(&mut self) -> PalResult<()> {
        Ok(())
    }
    fn identity(&self) -> PalResult<FileIdentity> {
        Ok(FileIdentity(1, 1))
    }
    fn unlinked(&self) -> PalResult<bool> {
        Ok(false)
    }
    fn close(self: Box<Self>) -> PalResult<()> {
        Ok(())
    }
}

impl WalFs for VirtualWalFs {
    fn open_append(&self, _path: &Path) -> PalResult<Box<dyn WalFile>> {
        Ok(Box::new(NoopWalFile))
    }
    fn path_identity(&self, path: &Path) -> PalResult<Option<FileIdentity>> {
        if path == self.wal_path {
            Ok(Some(FileIdentity(1, 1)))
        } else {
            Ok(None)
        }
    }
    fn size(&self, path: &Path) -> PalResult<Option<u64>> {
        if path == self.wal_path {
            Ok(Some(self.total_len))
        } else {
            Ok(None)
        }
    }
    fn tail_needs_termination(&self, _path: &Path) -> PalResult<bool> {
        Ok(false)
    }
    fn read_all(&self, _path: &Path) -> PalResult<Option<Vec<u8>>> {
        panic!("F5 測試不得退回 read_all 整檔讀入")
    }
    fn open_read(&self, path: &Path) -> PalResult<Option<Box<dyn WalReadFile>>> {
        if path == self.wal_path {
            Ok(Some(Box::new(VirtualReadFile(Arc::new(Self {
                wal_path: self.wal_path.clone(),
                segments: self.segments.clone(),
                total_len: self.total_len,
                read_bytes: AtomicU64::new(0),
                max_request: AtomicU64::new(0),
            })))))
        } else {
            Ok(None)
        }
    }
    fn rename_noreplace_or_suffix(&self, _from: &Path, _base_to: &Path) -> PalResult<PathBuf> {
        Err(PalError::plain(PalErrorKind::Unsupported, "readonly"))
    }
    fn sync_dir(&self, _dir: &Path) -> PalResult<()> {
        Ok(())
    }
    fn ensure_dir(&self, _dir: &Path) -> PalResult<()> {
        Ok(())
    }
    fn dir_writable(&self, _dir: &Path) -> bool {
        true
    }
}

fn wal_line(seq: u64, com: &str, payload: &[u8]) -> Vec<u8> {
    let mut line = WalRecord {
        seq,
        mono_ts_ns: seq * 1_000_000,
        wall_ts: "2026-12-25T00:00:00.000000+00:00".into(),
        com: Some(com.to_string()),
        dir: "RX".into(),
        source: "device".into(),
        cmd_id: None,
        len: payload.len() as u64,
        crc32_hex: crc32_hex(payload),
        payload_b64: b2a_base64(payload),
        loss_flag: false,
        meta: PyDict::new(),
        rotation_failed: None,
    }
    .to_line()
    .into_bytes();
    line.push(b'\n');
    line
}

fn seq_of(row: &PyDict) -> i128 {
    match row.get("seq") {
        Some(PyValue::Int(PyInt::Small(v))) => *v,
        other => panic!("預期小整數 seq，實際 {other:?}"),
    }
}

const SIXTY_FOUR_MIB: u64 = 64 * 1024 * 1024;
/// 固定緩衝上限：64 MiB 尾列下的堆配置峰值必須遠低於 2 MiB（實際僅為數個 64 KiB 緩衝）。
const PEAK_CEILING: usize = 2 * 1024 * 1024;

/// F5(a)：64 MiB 沒有換行的損壞尾列——啟動掃描的配置峰值有固定上限。
#[test]
fn f5_a_startup_scan_64mib_no_lf_tail_has_bounded_peak_memory() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let wal_dir = PathBuf::from("/virtual-wal");
    let wal_path = wal_dir.join("raw.wal.ndjson");

    for (label, tail_prefix) in [
        ("純損壞尾列", b"corrupt-tail-no-brace-".as_slice()),
        (
            "截斷 JSON 物件尾列",
            b"{\"seq\":999,\"com\":\"COM0\",\"payload_b64\":\"".as_slice(),
        ),
    ] {
        let mut head = Vec::new();
        head.extend_from_slice(&wal_line(1, "COM0", b"first-valid"));
        head.extend_from_slice(&wal_line(2, "COM0", b"second-valid"));
        let fs = VirtualWalFs::new(
            wal_path.clone(),
            vec![
                Segment::Bytes(Arc::new(head)),
                Segment::Bytes(Arc::new(tail_prefix.to_vec())),
                Segment::Repeat {
                    byte: b'A',
                    len: SIXTY_FOUR_MIB,
                },
            ],
        );

        let (writer, startup_peak, startup_dt) = measure_peak(|| {
            WalWriter::open(
                WalConfig {
                    dir: wal_dir.clone(),
                    rotate_bytes: u64::MAX,
                },
                fs.clone(),
                Arc::new(StubClock),
            )
        });
        eprintln!(
            "F5a_METRIC case={label} startup_peak_bytes={startup_peak} elapsed_ms={:.2}",
            startup_dt.as_secs_f64() * 1000.0
        );
        assert_eq!(writer.current_seq(), 2, "{label}：啟動掃描應看到前兩筆有效列");
        assert!(
            startup_peak < PEAK_CEILING,
            "F5(a) {label}：64 MiB 無換行尾列的啟動掃描配置峰值 {startup_peak} B 超過上限 {PEAK_CEILING} B"
        );
    }
}

/// F5(b)：同一 64 MiB 無換行損壞尾列檔案的 latest 反向查詢配置峰值同樣有固定上限。
#[test]
fn f5_b_tail_latest_64mib_no_lf_tail_has_bounded_peak_memory() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let wal_dir = PathBuf::from("/virtual-wal");
    let wal_path = wal_dir.join("raw.wal.ndjson");

    for (label, tail_prefix) in [
        ("純損壞尾列", b"corrupt-tail-no-brace-".as_slice()),
        (
            "截斷 JSON 物件尾列",
            b"{\"seq\":999,\"com\":\"COM0\",\"payload_b64\":\"".as_slice(),
        ),
    ] {
        let mut head = Vec::new();
        head.extend_from_slice(&wal_line(1, "COM0", b"first-valid"));
        head.extend_from_slice(&wal_line(2, "COM0", b"second-valid"));
        let fs = VirtualWalFs::new(
            wal_path.clone(),
            vec![
                Segment::Bytes(Arc::new(head)),
                Segment::Bytes(Arc::new(tail_prefix.to_vec())),
                Segment::Repeat {
                    byte: b'A',
                    len: SIXTY_FOUR_MIB,
                },
            ],
        );
        let writer = WalWriter::open(
            WalConfig {
                dir: wal_dir.clone(),
                rotate_bytes: u64::MAX,
            },
            fs.clone(),
            Arc::new(StubClock),
        );

        let ((rows, truncated), latest_peak, latest_dt) =
            measure_peak(|| writer.tail_raw_with_meta(None, Some("COM0"), 5).unwrap());
        eprintln!(
            "F5b_METRIC case={label} latest_peak_bytes={latest_peak} elapsed_ms={:.2}",
            latest_dt.as_secs_f64() * 1000.0
        );
        assert_eq!(
            rows.iter().map(seq_of).collect::<Vec<_>>(),
            vec![1, 2],
            "{label}：latest 查詢應略過損壞尾列並回傳前兩筆"
        );
        assert!(!truncated);
        assert!(
            latest_peak < PEAK_CEILING,
            "F5(b) {label}：64 MiB 無換行尾列的 latest 查詢配置峰值 {latest_peak} B 超過上限 {PEAK_CEILING} B"
        );
    }

    // 只有 64 MiB 損壞尾列（零有效列）：latest 回空且配置峰值同樣有上限。
    let fs_empty = VirtualWalFs::new(
        wal_path.clone(),
        vec![
            Segment::Bytes(Arc::new(b"{\"seq\":1,\"payload\":\"".to_vec())),
            Segment::Repeat {
                byte: b'B',
                len: SIXTY_FOUR_MIB,
            },
        ],
    );
    let writer = WalWriter::open(
        WalConfig {
            dir: wal_dir.clone(),
            rotate_bytes: u64::MAX,
        },
        fs_empty.clone(),
        Arc::new(StubClock),
    );
    assert_eq!(writer.current_seq(), 0);
    let ((rows, truncated), latest_peak, _) =
        measure_peak(|| writer.tail_raw_with_meta(None, None, 5).unwrap());
    assert!(rows.is_empty());
    assert!(!truncated);
    assert!(latest_peak < PEAK_CEILING, "零有效列 latest 峰值 {latest_peak}");
}

/// F5(c)：1 MiB 的合法列照常可查、內容完整；啟動掃描與不選中它的查詢仍維持固定緩衝上限。
#[test]
fn f5_legal_1mib_row_returned_intact_and_unselected_stays_bounded() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let wal_dir = PathBuf::from("/virtual-wal");
    let wal_path = wal_dir.join("raw.wal.ndjson");

    // 768 KiB payload → base64 為 1,048,576 B（完整 JSON 列 > 1 MiB）。
    let payload: Vec<u8> = (0..(768 * 1024)).map(|i| (i % 251) as u8).collect();
    let expected_b64 = b2a_base64(&payload);
    assert_eq!(expected_b64.len(), 1024 * 1024);

    let line1 = wal_line(1, "COM0", b"before-1mib");
    let line2 = wal_line(2, "COM0", &payload);
    let line3 = wal_line(3, "COM0", b"after-1mib");
    assert!(line2.len() > 1024 * 1024);

    let fs = VirtualWalFs::new(
        wal_path,
        vec![
            Segment::Bytes(Arc::new(line1)),
            Segment::Bytes(Arc::new(line2)),
            Segment::Bytes(Arc::new(line3)),
        ],
    );

    // 啟動掃描：不保留 1 MiB 整列，峰值應遠小於 1 MiB。
    let (writer, startup_peak, _) = measure_peak(|| {
        WalWriter::open(
            WalConfig {
                dir: wal_dir,
                rotate_bytes: u64::MAX,
            },
            fs.clone(),
            Arc::new(StubClock),
        )
    });
    assert_eq!(writer.current_seq(), 3);
    assert!(
        startup_peak < 512 * 1024,
        "1 MiB 合法列的啟動掃描不應保留整列（峰值 {startup_peak} B）"
    );

    // latest 查詢：1 MiB 合法列照常回傳且 payload_b64 逐字元完整。
    let (latest_rows, truncated) = writer.tail_raw_with_meta(None, Some("COM0"), 5).unwrap();
    assert!(!truncated);
    assert_eq!(latest_rows.iter().map(seq_of).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert_eq!(
        latest_rows[1].get("payload_b64").and_then(PyValue::as_str),
        Some(expected_b64.as_str()),
        "latest 回傳的 1 MiB 列內容必須完整"
    );

    // range 查詢：同樣完整回傳。
    let range = writer.tail_range_report(0, Some("COM0"), 5).unwrap();
    assert!(!range.truncated);
    assert_eq!(range.available_from_seq, Some(1));
    assert_eq!(range.rows.iter().map(seq_of).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert_eq!(
        range.rows[1].get("payload_b64").and_then(PyValue::as_str),
        Some(expected_b64.as_str()),
        "range 回傳的 1 MiB 列內容必須完整"
    );

    // 不符合 COM 的查詢：不具體化 1 MiB 列，峰值遠低於 1 MiB。
    let ((other_rows, _), skip_peak, _) =
        measure_peak(|| writer.tail_raw_with_meta(None, Some("COM9"), 5).unwrap());
    assert!(other_rows.is_empty());
    assert!(
        skip_peak < 512 * 1024,
        "不選中的 1 MiB 列不應被具體化（峰值 {skip_peak} B）"
    );
}

/// F5(d)：多種大型損壞列夾在正常列之間，啟動掃描、latest 與 range 皆正確略過且記憶體有上限。
#[test]
fn f5_corrupt_rows_sandwiched_between_valid_rows() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let wal_dir = PathBuf::from("/virtual-wal");
    let wal_path = wal_dir.join("raw.wal.ndjson");
    let four_mib: u64 = 4 * 1024 * 1024;

    let fs = VirtualWalFs::new(
        wal_path,
        vec![
            Segment::Bytes(Arc::new(wal_line(1, "COM0", b"v1"))),
            // 損壞列 1：純雜訊（4 MiB）＋換行
            Segment::Repeat {
                byte: b'x',
                len: four_mib,
            },
            Segment::Bytes(Arc::new(b"\n".to_vec())),
            Segment::Bytes(Arc::new(wal_line(2, "COM0", b"v2"))),
            // 損壞列 2：截斷 JSON 物件（4 MiB）＋換行
            Segment::Bytes(Arc::new(b"{\"seq\":99,\"com\":\"COM0\",\"payload\":\"".to_vec())),
            Segment::Repeat {
                byte: b'y',
                len: four_mib,
            },
            Segment::Bytes(Arc::new(b"\n".to_vec())),
            Segment::Bytes(Arc::new(wal_line(3, "COM0", b"v3"))),
            // 損壞列 3：合法 JSON 但非物件（陣列，4 MiB）＋換行
            Segment::Bytes(Arc::new(b"[\"".to_vec())),
            Segment::Repeat {
                byte: b'z',
                len: four_mib,
            },
            Segment::Bytes(Arc::new(b"\"]\n".to_vec())),
            Segment::Bytes(Arc::new(wal_line(4, "COM0", b"v4"))),
        ],
    );

    let (writer, startup_peak, _) = measure_peak(|| {
        WalWriter::open(
            WalConfig {
                dir: wal_dir,
                rotate_bytes: u64::MAX,
            },
            fs.clone(),
            Arc::new(StubClock),
        )
    });
    assert_eq!(writer.current_seq(), 4);
    assert!(startup_peak < PEAK_CEILING, "夾雜損壞列啟動峰值 {startup_peak}");

    let ((latest_all, trunc_all), latest_peak, _) =
        measure_peak(|| writer.tail_raw_with_meta(None, Some("COM0"), 10).unwrap());
    assert_eq!(latest_all.iter().map(seq_of).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
    assert!(!trunc_all);
    assert!(latest_peak < PEAK_CEILING, "夾雜損壞列 latest 峰值 {latest_peak}");

    let ((latest_two, trunc_two), latest2_peak, _) =
        measure_peak(|| writer.tail_raw_with_meta(None, Some("COM0"), 2).unwrap());
    assert_eq!(latest_two.iter().map(seq_of).collect::<Vec<_>>(), vec![3, 4]);
    assert!(trunc_two);
    assert!(latest2_peak < PEAK_CEILING, "夾雜損壞列 latest(2) 峰值 {latest2_peak}");

    let (range_all, range_peak, _) =
        measure_peak(|| writer.tail_range_report(0, Some("COM0"), 10).unwrap());
    assert_eq!(range_all.rows.iter().map(seq_of).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
    assert_eq!(range_all.available_from_seq, Some(1));
    assert!(!range_all.truncated);
    assert!(range_peak < PEAK_CEILING, "夾雜損壞列 range 峰值 {range_peak}");
}
