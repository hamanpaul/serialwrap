#![cfg(feature = "test-fakes")]
//! issue 441（BC-46 P7）：pull 的記憶體上限不因傳輸時間變長而增加。
//!
//! 以自訂 `#[global_allocator]` 量測一次 `pull_file` 的堆配置峰值增量（比照 `wal_f5_mem.rs`；本檔只有這一支測試，
//! 量測期間沒有其他測試執行緒配置記憶體）。同一個 1 MiB、115200 速率（虛擬時間約 124 s）的傳輸，以「無進展」時限
//! N＝30 s 與 600 s（舊的總時限也收得完）各跑一次，兩次的整段峰值與接收階段峰值（至 pull 本體命中 prompt）都
//! 不得超過修正前釘住的基準：時限只決定何時放棄，不得多保留任何隨傳輸時間成長的資料。
//!
//! 替身產生 pull 輸出（base64 全文與逐字元切行）的配置在量測之前完成（`FakeShell::prerender`），送出時整段搬進
//! 待釋出緩衝；量測區間內替身只剩與 RX 視窗相當的配置，峰值反映引擎自己的保留量（審查 V053-39a5ea6-2）。
mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use support::fake_shell::{FakeShell, FixedIds, MemFiles, ShellCaps};
use sw_core::file_transfer::templates::{md5_hex, pull_command};
use sw_core::file_transfer::{pull_file, EchoPaced, PullParams, TransferAbort, TransferPort};
use sw_proto::pyjson::{dumps, DumpOpts, PyValue, Sep};
use sw_proto::pypath::PathFlavor;
use sw_proto::pyre::PyRegex;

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

/// 包住替身的 port：pull 本體（cmd_id 以 `-b64` 結尾）的等待第一次命中 prompt 時，記下當下的配置峰值（絕對值）。
/// 接收階段結束之後的解碼、md5 與寫檔會配置與檔案等長的記憶體，整段峰值會蓋過接收階段多保留的資料；這個快照
/// 只涵蓋自量測起點到接收結束，接收階段多保留任何隨傳輸時間成長的資料都會反映在這裡。
struct ReceivePeak<'a> {
    sh: &'a mut FakeShell,
    in_pull: bool,
    at_prompt: Option<usize>,
}

impl TransferPort for ReceivePeak<'_> {
    fn send_command(&mut self, cmd: &str, source: &str, cmd_id: Option<&str>) -> Result<(), TransferAbort> {
        self.in_pull = cmd_id.is_some_and(|id| id.ends_with("-b64"));
        self.sh.send_command(cmd, source, cmd_id)
    }
    fn supports_echo_paced(&self) -> bool {
        self.sh.supports_echo_paced()
    }
    fn send_command_echo_paced(
        &mut self,
        cmd: &str,
        source: &str,
        cmd_id: Option<&str>,
        slice_size: usize,
        echo_timeout: Duration,
    ) -> Result<EchoPaced, TransferAbort> {
        self.in_pull = false;
        self.sh.send_command_echo_paced(cmd, source, cmd_id, slice_size, echo_timeout)
    }
    fn cancel_input_line(&mut self, source: &str) -> Result<(), TransferAbort> {
        self.sh.cancel_input_line(source)
    }
    fn mono_ns(&self) -> u64 {
        self.sh.mono_ns()
    }
    fn rx_snapshot_len(&self) -> u64 {
        self.sh.rx_snapshot_len()
    }
    fn rx_text_from(&self, from_offset: u64) -> String {
        self.sh.rx_text_from(from_offset)
    }
    fn wait_for_regex_from(&mut self, re: &PyRegex, from_offset: u64, timeout: Duration) -> Result<bool, TransferAbort> {
        let hit = self.sh.wait_for_regex_from(re, from_offset, timeout)?;
        if hit && self.in_pull && self.at_prompt.is_none() {
            self.at_prompt = Some(PEAK_BYTES.load(Ordering::SeqCst));
        }
        Ok(hit)
    }
}

/// 115200 8N1 每秒最多 11520 字元。
const CPS_115200: u64 = 11_520;

/// 釘住的基準（bytes）：修正前的引擎（e38a45a5 的 `crates/sw-core/src/file_transfer.rs`，配本檔與替身的預先產生
/// 輸出）以 timeout 600 s 收完同一個 1 MiB 時，`pull_file` 整段與接收階段（至 pull 本體命中 prompt）的配置峰值
/// 增量，2026-12-26 實測。
const PEAK_BASELINE_E38A45A5: usize = 7_012_710;
const RECEIVE_PEAK_BASELINE_E38A45A5: usize = 1_772_818;
/// 容許工具鏈（`String` 成長策略等）造成的小差異；遠小於多保留一份 1 MiB 的 base64 全文（約 1.4 MB）。
const PEAK_MARGIN: usize = 64 * 1024;

/// 一次 1 MiB pull 的量測結果。
struct Measured {
    json: String,
    /// `pull_file` 整段的配置峰值增量。
    peak: usize,
    /// 量測起點到 pull 本體命中 prompt 的配置峰值增量。
    receive_peak: usize,
}

/// 以 115200 的速度 pull 1 MiB。
fn pull_1m_at_115200(timeout: Duration, data: &[u8]) -> Measured {
    let mut caps = ShellCaps::busybox_base64();
    caps.rx_max_chars = Some(131_072);
    caps.chars_per_s = Some(CPS_115200);
    caps.release_only_suffix = Some("-b64");
    let files = MemFiles::empty();
    let mut sh = FakeShell::new(caps);
    sh.put_file("/etc/blob.bin", data);
    let p = PullParams {
        remote_path: "/etc/blob.bin".into(),
        local_path: None,
        timeout,
        prompt_regex: r"(?m)^# $".into(),
        source: "agent".into(),
        max_console_line_chars: None,
        path_flavor: PathFlavor::Posix,
    };
    let mut ids = FixedIds::new(&["eeeeeeee"]);
    // 替身的 pull 輸出在量測之前產生（busybox base64、傳輸 id `ft-eeeeeeee`）。
    let cmd = pull_command("/etc/blob.bin", "base64").expect("固定 encoder");
    sh.prerender(&cmd, "ft-eeeeeeee-b64");
    let mut port = ReceivePeak { sh: &mut sh, in_pull: false, at_prompt: None };
    let base = LIVE_BYTES.load(Ordering::SeqCst);
    PEAK_BYTES.store(base, Ordering::SeqCst);
    let r = pull_file(&mut port, &files, &mut ids, &p);
    let peak = PEAK_BYTES.load(Ordering::SeqCst).saturating_sub(base);
    let at_prompt = port.at_prompt;
    assert!(!sh.prerendered_unused(), "預先產生的 pull 輸出必須被這次 pull 取用，否則量到的是替身自己的配置");
    let json = dumps(
        &PyValue::Dict(r.expect("pull 不應中止")),
        &DumpOpts { sep: Sep::Compact, ensure_ascii: false, sort_keys: false, allow_nan: true },
    );
    // 逾時的那次沒有命中 prompt：接收階段峰值以整段峰值代替（只用於印出；斷言前會先比對結果 JSON）。
    let receive_peak = at_prompt.map_or(peak, |v| v.saturating_sub(base));
    Measured { json, peak, receive_peak }
}

#[test]
fn bc46_p7_pull_1m_peak_independent_of_transfer_time() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let data: Vec<u8> = (0u8..=255).cycle().take(1024 * 1024).collect();
    let ok = format!(
        r#"{{"ok":true,"bytes":{},"md5":"{}","local_path":"blob.bin"}}"#,
        data.len(),
        md5_hex(&data)
    );
    let long = pull_1m_at_115200(Duration::from_secs(600), &data);
    let idle = pull_1m_at_115200(Duration::from_secs(30), &data);
    eprintln!(
        "BC46-P7 1MiB@115200 peak: timeout600={} timeout30={} receive: timeout600={} timeout30={}",
        long.peak, idle.peak, long.receive_peak, idle.receive_peak
    );
    assert_eq!(long.json, ok, "600 s：舊的總時限也收得完");
    assert_eq!(idle.json, ok, "N=30 s：傳輸約 124 s，只要持續有進展就不逾時");
    for (label, m) in [("timeout600", &long), ("timeout30", &idle)] {
        assert!(
            m.peak <= PEAK_BASELINE_E38A45A5 + PEAK_MARGIN,
            "{label}：整段配置峰值 {} 超過修正前的基準 {PEAK_BASELINE_E38A45A5}＋{PEAK_MARGIN}",
            m.peak
        );
        assert!(
            m.receive_peak <= RECEIVE_PEAK_BASELINE_E38A45A5 + PEAK_MARGIN,
            "{label}：接收階段配置峰值 {} 超過修正前的基準 {RECEIVE_PEAK_BASELINE_E38A45A5}＋{PEAK_MARGIN}",
            m.receive_peak
        );
    }
    assert!(
        idle.peak <= long.peak && idle.receive_peak <= long.receive_peak,
        "時限長短不得改變配置峰值：timeout30=({}, {}) > timeout600=({}, {})",
        idle.peak,
        idle.receive_peak,
        long.peak,
        long.receive_peak
    );
}
