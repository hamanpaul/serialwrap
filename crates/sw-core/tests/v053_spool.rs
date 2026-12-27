//! 0.5.3 D2（記憶體第二段）：background capture 與大量命令輸出改放磁碟——規則表 P1、P3～P8。
//!
//! P2（讀取回應和修正前逐位元組相同）在 `v053_spool_parity.rs`。這裡每個測試名稱以規則編號開頭，對應情況表的一列：
//!
//! | 規則 | 測試 |
//! |---|---|
//! | P1 位置與權限、記憶體只留索引（搬出的內容還給系統） | `p1_*` |
//! | P3 寫不進磁碟退回記憶體、讀取失敗回明確錯誤 | `p3_*`（另見 parity 檔的 `p3_*` golden 比對） |
//! | P4 慢磁碟不拖住 RX、其他 session 不受影響 | `p4_*` |
//! | P5 只刪自己的檔：淘汰、停止、強制終止後重啟、別人的檔、共用 state 目錄 | `p5_*` |
//! | P6 輸出門檻前後一格、512 筆淘汰刪檔 | `p6_*` |
//! | P7 落地檔不多留敏感內容（和 WAL 相比） | `p7_*` |
//! | P8 Windows 語意（寫入 handle 開著時刪除失敗、刪除重試、檔名不重用） | `p8_*` |
#![cfg(feature = "test-fakes")]

mod support;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use support::*;
use sw_core::arbiter::{CmdOutcome, CommandRegistry, SubmitOrigin, SubmitReq};
use sw_core::capture::{
    BG_CAPTURE_MAX_BYTES, BackgroundCapture, BackgroundIndex, spool_read_failure_message, spool_read_failure_reply,
};
use sw_core::session_core::SessionRequest;
use sw_core::spool::{
    HEAP_TRIM_AFTER_BYTES, HEAP_TRIM_MIN_INTERVAL, OUTPUT_SPOOL_MIN_BYTES, SPOOL_DIR_NAME, Spool, SpoolOptions,
    is_spool_file_name, spool_dir_for,
};
use sw_pal::spool_fs::fault::{FaultPlan, FaultSpoolFs, mode_bits};
use sw_proto::constants::CMD_HISTORY_MAX;
use sw_proto::pyjson::{self, PyDict, PyValue};

// ---------------------------------------------------------------------------
// 共用
// ---------------------------------------------------------------------------

fn wire(d: &PyDict) -> String {
    pyjson::dumps(&PyValue::Dict(d.clone()), &pyjson::RPC_WIRE)
}

fn unique_root(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("sw-v053-d2s-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("建立測試 state 目錄");
    root
}

type Warnings = Arc<Mutex<Vec<String>>>;

fn warn_sink() -> (Warnings, sw_core::spool::Warn) {
    let warnings: Warnings = Arc::new(Mutex::new(Vec::new()));
    let sink = warnings.clone();
    (warnings, Arc::new(move |m: String| sink.lock().unwrap().push(m)))
}

/// 測試專用的 state 目錄（`root`）與其中 `spool/` 的落地檔目錄；native 檔案系統外包一層故障注入。
struct Env {
    root: PathBuf,
    spool: Arc<Spool>,
    plan: Arc<FaultPlan>,
    warnings: Warnings,
}

impl Env {
    fn new(tag: &str) -> Env {
        Self::with(tag, SpoolOptions::default())
    }

    fn with(tag: &str, opts: SpoolOptions) -> Env {
        let root = unique_root(tag);
        let plan = FaultPlan::new();
        let (warnings, warn) = warn_sink();
        let spool = open_spool(&root, &plan, warn, opts).expect("開啟落地檔目錄");
        Env {
            root,
            spool,
            plan,
            warnings,
        }
    }

    fn dir(&self) -> PathBuf {
        spool_dir_for(&self.root)
    }

    fn files(&self) -> Vec<String> {
        spool_files(&self.dir())
    }

    fn warnings(&self) -> Vec<String> {
        self.warnings.lock().unwrap().clone()
    }

    fn idle(&self) {
        assert!(self.spool.wait_idle(Duration::from_secs(30)), "寫入執行緒未在期限內收工");
    }

    fn capture(&self, cmd_id: &str) -> BackgroundCapture {
        mem_capture(cmd_id).spooled(Some(self.spool.clone()))
    }

    fn registry(&self) -> Arc<CommandRegistry> {
        let r = CommandRegistry::new();
        assert!(r.set_spool(self.spool.clone()));
        r
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.plan.open_gate();
        self.spool.shutdown();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn open_spool(root: &Path, plan: &Arc<FaultPlan>, warn: sw_core::spool::Warn, opts: SpoolOptions) -> Option<Arc<Spool>> {
    let fs = FaultSpoolFs::new(sw_pal::spool_fs::native(), plan.clone());
    Spool::open_with(&*fs, &spool_dir_for(root), warn, opts)
}

fn spool_files(dir: &Path) -> Vec<String> {
    // 只算一般檔案（同名的目錄是別人的東西，見 `plant_foreign`）。
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|it| {
            it.map(|e| e.expect("目錄項"))
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| is_spool_file_name(n))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn all_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("列出目錄")
        .map(|e| e.expect("目錄項").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn mem_capture(cmd_id: &str) -> BackgroundCapture {
    BackgroundCapture::new(cmd_id.into(), "p:COM0".into(), 7, 0, 2.0, "2026-12-25T00:00:00+00:00".into(), 0, 1)
}

fn all_chunks(cap: &BackgroundCapture) -> Vec<String> {
    let d = cap.result(0, i128::from(i64::MAX)).expect("讀取 capture");
    match d.get("chunks") {
        Some(PyValue::List(items)) => items.iter().map(|v| v.as_str().expect("chunk 是字串").to_string()).collect(),
        other => panic!("chunks 應為 list：{other:?}"),
    }
}

fn reply_chunks(d: &PyDict) -> Vec<String> {
    match d.get("chunks") {
        Some(PyValue::List(items)) => items.iter().map(|v| v.as_str().expect("chunk 是字串").to_string()).collect(),
        other => panic!("chunks 應為 list：{other:?}（{d:?}）"),
    }
}

fn req(cmd: &str, mode: &str) -> SubmitReq {
    SubmitReq {
        session_id: "p:COM0".into(),
        command: cmd.into(),
        source: "agent".into(),
        mode: mode.into(),
        timeout_s: 10.0,
        priority: 10,
        expected_duration_s: None,
        completion_regex: None,
        expect_reboot: false,
        trusted_human: false,
        secret_tx: None,
        origin: SubmitOrigin::Rpc,
    }
}

/// 在 registry 走完一筆命令並以 `stdout` 完成。
fn complete_with(r: &CommandRegistry, id: &str, stdout: PyValue) {
    r.admit(req("cat x", "line"), true, id.into(), "2026-12-25T00:00:00+00:00")
        .ok()
        .expect("admit");
    r.mark_running(id, "2026-12-25T00:00:01+00:00");
    let mut d = PyDict::new();
    d.insert("ok", PyValue::from(true));
    d.insert("stdout", stdout);
    r.complete(id, CmdOutcome::Result(d), "2026-12-25T00:00:02+00:00");
}

fn stdout_of(r: &CommandRegistry, id: &str) -> PyValue {
    r.get(id).expect("紀錄存在").get("stdout").cloned().expect("有 stdout 欄")
}

fn file_bytes(env: &Env, name: &str) -> Vec<u8> {
    std::fs::read(env.dir().join(name)).expect("讀取落地檔")
}

// ---------------------------------------------------------------------------
// P1：位置與權限；記憶體只留索引、計數與尾段
// ---------------------------------------------------------------------------

/// 結案只收縮淘汰後的空槽；Unicode 內容、cursor 與丟棄計數不得改變。
#[test]
fn finalized_capture_releases_unused_index_slots_without_changing_retained_chunks() {
    for (disk, forced) in [(false, true), (false, false), (true, true), (true, false)] {
        let env = Env::new(if disk { "index-disk" } else { "index-memory" });
        let mut cap = if disk { env.capture("bg-index") } else { mem_capture("bg-index") };
        let keep = 4096;
        let chunk_chars = 64;
        for i in 0..keep * 5 {
            let text = format!("{i:08}中{}", "x".repeat(chunk_chars - 9));
            assert_eq!(text.chars().count(), chunk_chars);
            cap.add_chunk(&text, keep * chunk_chars);
        }
        env.idle();
        assert_eq!(cap.chunks.len(), keep);
        let allocated = cap.chunks.index_capacity_for_test();
        assert!(allocated > keep, "必須先形成環形淘汰後的空槽");
        let before = all_chunks(&cap);
        let dropped = cap.dropped_chunks;
        let total = cap.total_bytes;
        if forced {
            cap.force_finalize();
        } else {
            cap.mark_terminal(0, None, 0);
            cap.maybe_finalize(1_999_999_999);
            assert_eq!(cap.status, "active", "原 quiet window 期限之前不得收縮");
            assert_eq!(cap.chunks.index_capacity_for_test(), allocated);
            cap.maybe_finalize(2_000_000_000);
        }
        assert_eq!(cap.status, "done");
        assert_eq!(all_chunks(&cap), before, "收縮不能重分段或少留內容");
        assert_eq!((cap.dropped_chunks, cap.total_bytes), (dropped, total));
        assert_eq!(cap.chunks.index_capacity_for_test(), keep,
            "結案後索引不應保留已淘汰的空槽，原容量 {allocated}");
        let result = cap.result_checked(dropped as i128 + 7, 3).unwrap().unwrap();
        assert_eq!(result.get("chunks"), Some(&PyValue::List(before[7..10].iter().cloned().map(PyValue::from).collect())));
    }
}

/// 落地檔在 `<state_dir>/spool/`（目錄 0700、檔案 0600）；寫出後 capture 的段只剩索引，內容全在檔案。
#[test]
fn p1_capture_lands_in_state_spool_dir_with_private_perms_and_memory_keeps_only_index() {
    let env = Env::new("p1");
    assert_eq!(SPOOL_DIR_NAME, "spool");
    assert_eq!(env.spool.dir_path(), env.root.join("spool").as_path(), "位置是 state 目錄下的 spool/");
    let mut cap = env.capture("bg-p1");
    let chunk = "x".repeat(3000) + "中文";
    for _ in 0..400 {
        cap.add_chunk(&chunk, BG_CAPTURE_MAX_BYTES);
    }
    env.idle();
    let r = cap.chunks.residency();
    assert_eq!((r.mem, r.disk, r.mem_bytes, r.fallback), (0, 400, 0, false), "寫完後記憶體不留內容：{r:?}");
    let files = env.files();
    assert!(files.len() >= 2, "約 1 MiB 換一個檔：{files:?}");
    assert_eq!(files, {
        let mut f = r.files.clone();
        f.sort();
        f
    });
    let total: u64 = files
        .iter()
        .map(|f| std::fs::metadata(env.dir().join(f)).expect("落地檔").len())
        .sum();
    assert_eq!(total, 400 * chunk.len() as u64, "檔案只有內容本身");
    if let Some(mode) = mode_bits(&env.dir()) {
        assert_eq!(mode, 0o700, "目錄 0700");
        for f in &files {
            assert_eq!(mode_bits(&env.dir().join(f)), Some(0o600), "檔案 0600：{f}");
        }
    }
    let chunks = all_chunks(&cap);
    assert_eq!(chunks.len(), 400);
    assert!(chunks.iter().all(|c| c == &chunk));
}

/// 內容搬到檔案後釋放的記憶體要還給系統（glibc 通常把它留在 arena 內，匿名記憶體不會下降）：寫入執行緒在佇列
/// 清空、且這段期間搬出至少 [`HEAP_TRIM_AFTER_BYTES`] 時整理一次 heap；搬得少時不做，整理之間至少隔
/// [`HEAP_TRIM_MIN_INTERVAL`]（全速 RX 時不會每清空一次就整理）。
#[test]
fn p1_freed_content_memory_is_returned_after_drain() {
    let env = Env::new("p1trim");
    let wait_trims = |want: u64| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while env.spool.heap_trims() < want {
            assert!(Instant::now() < deadline, "等不到第 {want} 次整理：{}", env.spool.heap_trims());
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let chunk = "y".repeat(4000);
    let per_mib = (HEAP_TRIM_AFTER_BYTES as usize).div_ceil(chunk.len());
    let mut cap = env.capture("bg-trim");
    for _ in 0..per_mib / 2 {
        cap.add_chunk(&chunk, BG_CAPTURE_MAX_BYTES);
    }
    env.idle();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(env.spool.heap_trims(), 0, "搬出不到門檻不整理");
    for _ in 0..per_mib {
        cap.add_chunk(&chunk, BG_CAPTURE_MAX_BYTES);
    }
    wait_trims(1);
    let first = Instant::now();
    // 命令輸出同樣計入；第二次整理至少隔 HEAP_TRIM_MIN_INTERVAL。
    let r = env.registry();
    let out = "z".repeat(4096);
    for i in 0..(HEAP_TRIM_AFTER_BYTES as usize).div_ceil(out.len()) + 1 {
        complete_with(&r, &format!("c{i:04}"), PyValue::from(out.as_str()));
    }
    wait_trims(2);
    assert!(
        first.elapsed() >= HEAP_TRIM_MIN_INTERVAL - Duration::from_millis(20),
        "兩次整理間隔 {:?}",
        first.elapsed()
    );
    assert_eq!(cap.chunks.residency().mem, 0, "內容已在檔案");
}

/// `spool` 的位置不是目錄（例如被換成一般檔案）：拒用並記一次 WARNING，全部留記憶體、行為同修正前。
#[test]
fn p1_unusable_spool_path_keeps_everything_in_memory() {
    let root = unique_root("p1bad");
    std::fs::write(root.join("spool"), b"not a dir").unwrap();
    let plan = FaultPlan::new();
    let (warnings, warn) = warn_sink();
    assert!(open_spool(&root, &plan, warn, SpoolOptions::default()).is_none());
    let w = warnings.lock().unwrap().clone();
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("留在記憶體"), "{w:?}");
    assert_eq!(std::fs::read(root.join("spool")).unwrap(), b"not a dir", "不動原本的檔案");
    let mut cap = mem_capture("bg").spooled(None);
    cap.add_chunk("abc", BG_CAPTURE_MAX_BYTES);
    assert_eq!(all_chunks(&cap), ["abc"]);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// P3：寫不進磁碟退回記憶體；讀取失敗回明確錯誤
// ---------------------------------------------------------------------------

/// 寫到一半失敗：之前寫出的段照舊從檔案讀，之後的段留記憶體；只記一次 WARNING；內容與純記憶體相同。
#[test]
fn p3_written_part_stays_readable_after_partial_failure() {
    let env = Env::new("p3p");
    let mut cap = env.capture("bg-p3p");
    let mut mem = mem_capture("bg-p3p");
    for i in 0..10 {
        let c = format!("{i:02}:{}", "a".repeat(1000));
        cap.add_chunk(&c, BG_CAPTURE_MAX_BYTES);
        mem.add_chunk(&c, BG_CAPTURE_MAX_BYTES);
    }
    env.idle();
    *env.plan.append_budget.lock().unwrap() = Some(500);
    for i in 10..15 {
        let c = format!("{i:02}:{}", "b".repeat(1000));
        cap.add_chunk(&c, BG_CAPTURE_MAX_BYTES);
        mem.add_chunk(&c, BG_CAPTURE_MAX_BYTES);
        env.idle();
    }
    let r = cap.chunks.residency();
    assert!(r.fallback, "{r:?}");
    assert_eq!((r.disk, r.mem), (10, 5), "{r:?}");
    assert_eq!(all_chunks(&cap), all_chunks(&mem));
    for (from, limit) in [(0, 3), (8, 4), (9, 1), (10, 1), (12, 100)] {
        assert_eq!(wire(&cap.result(from, limit).unwrap()), wire(&mem.result(from, limit).unwrap()), "{from},{limit}");
    }
    let w = env.warnings();
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("bg-p3p") && w[0].contains("[Errno 28]"), "{w:?}");
}

/// 讀取失敗：capture 與命令輸出都回明確錯誤，不回空內容當成功；恢復後照常讀到。
#[test]
fn p3_read_failure_is_an_explicit_error_not_empty_success() {
    let env = Env::new("p3r");
    let mut cap = env.capture("bg-p3r");
    for i in 0..5 {
        cap.add_chunk(&format!("line {i}\n"), BG_CAPTURE_MAX_BYTES);
    }
    let r = env.registry();
    let big = "o".repeat(5000);
    complete_with(&r, "c1", PyValue::from(big.as_str()));
    env.idle();
    assert!(r.stdout_spool_state("c1").flatten().is_some(), "stdout 已寫出");
    let good = wire(&cap.result(0, 100).unwrap());

    *env.plan.read_error.lock().unwrap() = Some(FaultPlan::eio());
    let err = cap.result_checked(0, 100).expect_err("落地內容讀不到時外層為 Err");
    assert!(err.message.contains("[Errno 5]"), "{}", err.message);
    let py = cap.result(0, 100).expect_err("result() 回 Err，不是 ok:true 加空 chunks");
    assert_eq!(py.message, err.message);
    // limit 0 不讀檔：照常回空清單（修正前同樣是空清單）。
    assert!(cap.result_checked(0, 0).is_ok());
    let reply = spool_read_failure_reply(&err);
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(spool_read_failure_message(&reply).as_deref(), Some(err.message.as_str()));

    let got = r.get_checked("c1").expect_err("command.get 的 stdout 讀不到時回 Err");
    assert!(got.message.contains("[Errno 5]"), "{}", got.message);
    let reads = env.plan.reads.load(Ordering::SeqCst);
    let meta = r.get_meta("c1").expect("內部查詢只看中繼資料");
    assert_eq!(meta.get("status"), Some(&PyValue::from("done")));
    assert_eq!(env.plan.reads.load(Ordering::SeqCst), reads, "get_meta 不讀落地檔");

    *env.plan.read_error.lock().unwrap() = None;
    assert_eq!(wire(&cap.result(0, 100).unwrap()), good);
    assert_eq!(stdout_of(&r, "c1"), PyValue::from(big.as_str()));
}

/// actor 層：`command.result_tail` 讀不到落地內容時，actor 回帶標記的失敗回應（service 轉成 RPC 例外）。
#[test]
fn p3_actor_result_tail_read_failure_reply_is_marked() {
    let env = Env::new("p3a");
    let index = BackgroundIndex::new();
    assert!(index.set_spool(env.spool.clone()));
    let h = ActorRig::new_with_bg_index(SHELL_PROFILE, |_| {}, index).ready();
    h.dev.on_tx_reply(b"dmesg\n", b"dmesg\r\nline1\r\nline2\r\nroot@t:/# ");
    let id = h.submit_with("dmesg", |r| r.mode = "bg".into());
    let _ = h.wait_done(&id);
    env.idle();
    assert!(!env.files().is_empty());
    let tail = |h: &ActorRig| {
        h.request(SessionRequest::ResultTail {
            cmd_id: id.clone(),
            from_chunk: 0,
            limit: 200,
        })
    };
    let ok = tail(&h);
    assert_eq!(ok.get("ok"), Some(&PyValue::Bool(true)), "{ok:?}");
    *env.plan.read_error.lock().unwrap() = Some(FaultPlan::eio());
    let bad = tail(&h);
    assert_eq!(bad.get("ok"), Some(&PyValue::Bool(false)), "{bad:?}");
    assert!(spool_read_failure_message(&bad).is_some_and(|m| m.contains("[Errno 5]")), "{bad:?}");
    *env.plan.read_error.lock().unwrap() = None;
    assert_eq!(wire(&tail(&h)), wire(&ok));
}

/// 寫入執行緒建立失敗：內容留記憶體（讀得到），下一次排工作時再建，之後照常寫出。
#[test]
fn p3_writer_spawn_failure_keeps_content_in_memory_until_next_attempt() {
    let env = Env::new("p3s");
    let mut cap = env.capture("bg-p3s");
    env.spool.fail_next_spawn_for_test();
    cap.add_chunk("first", BG_CAPTURE_MAX_BYTES);
    assert!(!env.spool.writer_running());
    assert_eq!(all_chunks(&cap), ["first"]);
    assert_eq!(cap.chunks.residency().mem, 1);
    let r = env.registry();
    complete_with(&r, "c1", PyValue::from("z".repeat(4000).as_str()));
    env.idle();
    assert_eq!(cap.chunks.residency().disk, 1, "下一次排工作時建立寫入執行緒並寫出");
    assert!(r.stdout_spool_state("c1").flatten().is_some());
    assert_eq!(all_chunks(&cap), ["first"]);
}

// ---------------------------------------------------------------------------
// P4：慢磁碟不拖住 UART 讀取；其他 session 不受影響
// ---------------------------------------------------------------------------

/// 每次寫入停 1 秒：加入 chunk 不等磁碟；來不及寫的留記憶體，仍受原本的環形上限約束；讀取內容完整。
#[test]
fn p4_slow_disk_never_blocks_adding_chunks_and_memory_stays_bounded() {
    let env = Env::new("p4");
    *env.plan.append_delay.lock().unwrap() = Duration::from_secs(1);
    let mut cap = env.capture("bg-p4");
    let mut mem = mem_capture("bg-p4");
    let t0 = Instant::now();
    let mut worst = Duration::ZERO;
    let mut biggest = 0;
    for i in 0..3000 {
        let chunk = format!("{i:05}{}", "中".repeat(1500));
        biggest = biggest.max(chunk.len());
        let t = Instant::now();
        cap.add_chunk(&chunk, BG_CAPTURE_MAX_BYTES);
        worst = worst.max(t.elapsed());
        mem.add_chunk(&chunk, BG_CAPTURE_MAX_BYTES);
    }
    let spent = t0.elapsed();
    assert!(spent < Duration::from_millis(900), "3000 次加入不等磁碟（{spent:?}）");
    assert!(worst < Duration::from_millis(200), "單次加入最久 {worst:?}");
    assert!(env.plan.appends.load(Ordering::SeqCst) <= 1, "寫入執行緒仍卡在第一次寫入");
    assert_eq!((cap.total_bytes, cap.dropped_chunks), (mem.total_bytes, mem.dropped_chunks), "上限同修正前");
    let r = cap.chunks.residency();
    // 環形上限 4 MiB 字元；每字元至多 4 bytes，另加寫入中的一段。
    assert!(r.mem_bytes <= 4 * BG_CAPTURE_MAX_BYTES + biggest, "{r:?}");
    let t = Instant::now();
    assert_eq!(all_chunks(&cap), all_chunks(&mem), "讀取不等磁碟，內容完整");
    assert!(t.elapsed() < Duration::from_millis(900), "讀取不等寫入執行緒");
    *env.plan.append_delay.lock().unwrap() = Duration::ZERO;
    env.idle();
    assert_eq!(all_chunks(&cap), all_chunks(&mem));
}

/// actor 層：每次寫入停 1 秒時，A session 的 background capture 照常收完 RX，B session 的命令（大輸出也排落地）
/// 照常完成，兩者都不等磁碟。
#[test]
fn p4_slow_disk_does_not_stall_rx_or_other_sessions() {
    let env = Env::new("p4a");
    *env.plan.append_delay.lock().unwrap() = Duration::from_secs(1);
    let index = BackgroundIndex::new();
    assert!(index.set_spool(env.spool.clone()));
    let a = ActorRig::new_with_bg_index(SHELL_PROFILE, |_| {}, index.clone()).ready();
    let b = ActorRig::new_with_bg_index(SHELL_PROFILE, |_| {}, index.clone()).ready();
    assert!(a.registry_for_test().set_spool(env.spool.clone()));
    assert!(b.registry_for_test().set_spool(env.spool.clone()));

    let body: String = (0..300).map(|i| format!("line-{i:04} {}\r\n", "z".repeat(60))).collect();
    a.dev.on_tx_reply(b"dmesg\n", format!("dmesg\r\n{body}root@t:/# ").as_bytes());
    let id = a.submit_with("dmesg", |r| r.mode = "bg".into());
    let _ = a.wait_done(&id);

    let big: String = (0..60).map(|i| format!("out-{i:03} {}\r\n", "q".repeat(60))).collect();
    b.dev.on_tx_reply(b"cat big\n", format!("cat big\r\n{big}root@t:/# ").as_bytes());
    let tb = Instant::now();
    let bid = b.submit_with("cat big", |_| {});
    let rec = b.wait_done(&bid);
    let b_spent = tb.elapsed();
    assert!(b_spent < Duration::from_millis(900), "B 的命令不等 A 的落地寫入（{b_spent:?}）");
    let stdout = rec.get("stdout").and_then(PyValue::as_str).expect("stdout").to_string();
    assert!(stdout.len() > OUTPUT_SPOOL_MIN_BYTES && stdout.contains("out-059"), "{stdout}");
    assert!(b.registry_for_test().stdout_spool_state(&bid).is_some(), "B 的大輸出排了落地");

    let ta = Instant::now();
    let reply = a.request(SessionRequest::ResultTail {
        cmd_id: id.clone(),
        from_chunk: 0,
        limit: 100_000,
    });
    assert!(ta.elapsed() < Duration::from_millis(900), "result_tail 不等磁碟");
    let text = reply_chunks(&reply).concat();
    for i in 0..300 {
        assert!(text.contains(&format!("line-{i:04} ")), "RX 不漏：缺 line-{i:04}");
    }
    assert!(env.plan.appends.load(Ordering::SeqCst) <= 2, "此時寫入執行緒仍在慢慢寫");
    *env.plan.append_delay.lock().unwrap() = Duration::ZERO;
    env.idle();
    let again = a.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 100_000,
    });
    assert_eq!(wire(&again), wire(&reply), "寫出後內容不變");
    assert_eq!(stdout_of(&b.registry_for_test(), &bid), PyValue::from(stdout.as_str()));
}

// ---------------------------------------------------------------------------
// P5：清理只碰自己的檔案
// ---------------------------------------------------------------------------

/// 在落地檔目錄放進「別人的」東西：名稱不符、名稱相近、同名的目錄。
fn plant_foreign(dir: &Path) -> Vec<String> {
    let names = [
        "notes.txt",
        "swsp-1-c1.spool.bak",
        "swsp-XYZ-c1.spool",
        "swsp-1-x1.spool",
        "swsp--c1.spool",
        "swsp-1-c.spool",
        "swsp-11111111111111111-c1.spool",
        "SWSP-1-C1.SPOOL",
    ];
    for n in names {
        std::fs::write(dir.join(n), b"foreign").unwrap();
    }
    std::fs::create_dir(dir.join("swsp-1-c2.spool")).unwrap();
    std::fs::write(dir.join("swsp-1-c2.spool").join("inner"), b"foreign").unwrap();
    let mut all: Vec<String> = names.iter().map(|s| s.to_string()).collect();
    all.push("swsp-1-c2.spool".into());
    all.sort();
    all
}

/// 正常停止：本 daemon 的落地檔全部刪除；目錄內別人的檔案原封不動。
#[test]
fn p5_normal_stop_deletes_own_files_only() {
    let env = Env::new("p5stop");
    let foreign = plant_foreign(&env.dir());
    let mut cap = env.capture("bg");
    for i in 0..50 {
        cap.add_chunk(&format!("{i} {}", "s".repeat(500)), BG_CAPTURE_MAX_BYTES);
    }
    let r = env.registry();
    complete_with(&r, "c1", PyValue::from("o".repeat(3000).as_str()));
    env.idle();
    assert!(env.files().len() >= 2, "{:?}", env.files());
    env.spool.shutdown();
    assert!(env.spool.is_closed());
    assert!(env.files().is_empty(), "停止時刪除：{:?}", env.files());
    let mut left = all_names(&env.dir());
    left.retain(|n| n != "lock");
    assert_eq!(left, foreign, "別人的檔案不動");
    assert_eq!(std::fs::read(env.dir().join("swsp-1-c2.spool").join("inner")).unwrap(), b"foreign");
    // 停止後不再寫（之後加入的段留記憶體；停止後 RPC 已關閉，不再有讀取）。
    let creates = env.plan.creates.load(Ordering::SeqCst);
    cap.add_chunk("after-stop", BG_CAPTURE_MAX_BYTES);
    assert_eq!(cap.chunks.residency().mem, 1);
    assert_eq!(env.plan.creates.load(Ordering::SeqCst), creates);
    assert!(env.files().is_empty());
}

/// 啟動：取得目錄鎖後清掉前一次沒清完的落地檔（符合命名規則的一般檔案），別人的檔案不動。
#[test]
fn p5_startup_sweeps_previous_leftovers_only() {
    let root = unique_root("p5start");
    let dir = spool_dir_for(&root);
    std::fs::create_dir_all(&dir).unwrap();
    let foreign = plant_foreign(&dir);
    for n in ["swsp-abc-c1.spool", "swsp-abc-o2.spool", "swsp-ffffffffffffffff-cffffffffffffffff.spool"] {
        std::fs::write(dir.join(n), b"leftover").unwrap();
    }
    let plan = FaultPlan::new();
    let (warnings, warn) = warn_sink();
    let spool = open_spool(&root, &plan, warn, SpoolOptions::default()).expect("開啟");
    assert!(spool_files(&dir).is_empty(), "{:?}", spool_files(&dir));
    let mut left = all_names(&dir);
    left.retain(|n| n != "lock");
    assert_eq!(left, foreign);
    assert!(warnings.lock().unwrap().is_empty());
    spool.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

const CHILD_ENV: &str = "SW_V053_D2_CHILD_ROOT";
const CHILD_READY: &str = "SW_V053_D2_CHILD_READY";

/// 被強制終止（kill）後重啟：殘留的落地檔由下一次啟動清掉。子行程是本測試執行檔自己（只跑這一個測試）。
#[test]
fn p5_killed_process_leftovers_are_removed_on_next_start() {
    if let Some(root) = std::env::var_os(CHILD_ENV) {
        // 子行程：寫出 capture 與命令輸出後回報，等著被 kill。
        let root = PathBuf::from(root);
        let plan = FaultPlan::new();
        let (_w, warn) = warn_sink();
        let spool = open_spool(&root, &plan, warn, SpoolOptions::default()).expect("子行程開啟");
        let mut cap = mem_capture("bg-child").spooled(Some(spool.clone()));
        for i in 0..20 {
            cap.add_chunk(&format!("{i} {}", "k".repeat(800)), BG_CAPTURE_MAX_BYTES);
        }
        let r = CommandRegistry::new();
        assert!(r.set_spool(spool.clone()));
        complete_with(&r, "c1", PyValue::from("o".repeat(4000).as_str()));
        assert!(spool.wait_idle(Duration::from_secs(30)));
        println!("{CHILD_READY}");
        use std::io::Write as _;
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(120));
        unreachable!("子行程應已被 kill");
    }
    let root = unique_root("p5kill");
    let exe = std::env::current_exe().expect("測試執行檔路徑");
    let mut child = std::process::Command::new(exe)
        .args([
            "--exact",
            "p5_killed_process_leftovers_are_removed_on_next_start",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, &root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("啟動子行程");
    {
        use std::io::BufRead as _;
        let out = child.stdout.take().unwrap();
        let mut ready = false;
        for line in std::io::BufReader::new(out).lines() {
            if line.expect("讀子行程輸出").contains(CHILD_READY) {
                ready = true;
                break;
            }
        }
        assert!(ready, "子行程未回報就緒");
    }
    child.kill().expect("kill 子行程");
    let _ = child.wait();
    let dir = spool_dir_for(&root);
    let left = spool_files(&dir);
    assert!(
        left.iter().any(|n| n.contains("-c")) && left.iter().any(|n| n.contains("-o")),
        "強制終止後留下 capture 與輸出的落地檔：{left:?}"
    );
    let plan = FaultPlan::new();
    let (warnings, warn) = warn_sink();
    let spool = open_spool(&root, &plan, warn, SpoolOptions::default()).expect("重啟後開啟（前一個行程的鎖已隨行程結束釋放）");
    assert!(spool_files(&dir).is_empty(), "重啟時清掉殘留：{:?}", spool_files(&dir));
    assert!(warnings.lock().unwrap().is_empty());
    spool.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// 兩個 daemon 共用 state 目錄：沒搶到目錄鎖的一方不碰目錄（不清、不寫），全部留記憶體；持鎖方的檔案不受影響。
#[test]
fn p5_second_daemon_sharing_state_dir_never_touches_files() {
    let env = Env::new("p5two");
    let mut cap = env.capture("bg-a");
    for i in 0..30 {
        cap.add_chunk(&format!("{i} {}", "a".repeat(700)), BG_CAPTURE_MAX_BYTES);
    }
    env.idle();
    let before = env.files();
    assert!(!before.is_empty());
    let snapshot: Vec<Vec<u8>> = before.iter().map(|f| file_bytes(&env, f)).collect();

    let plan_b = FaultPlan::new();
    let (warnings_b, warn_b) = warn_sink();
    let b = open_spool(&env.root, &plan_b, warn_b, SpoolOptions::default());
    assert!(b.is_none(), "沒搶到鎖的一方不使用目錄");
    let w = warnings_b.lock().unwrap().clone();
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("另一個 daemon"), "{w:?}");
    assert_eq!(plan_b.removes.load(Ordering::SeqCst), 0, "沒搶到鎖的一方不刪任何檔");
    assert_eq!(plan_b.creates.load(Ordering::SeqCst), 0);
    assert_eq!(env.files(), before);
    let after: Vec<Vec<u8>> = before.iter().map(|f| file_bytes(&env, f)).collect();
    assert_eq!(after, snapshot);
    let mut b_cap = mem_capture("bg-b").spooled(b);
    b_cap.add_chunk("b-only", BG_CAPTURE_MAX_BYTES);
    assert_eq!(all_chunks(&b_cap), ["b-only"]);
    assert_eq!(all_chunks(&cap).len(), 30, "A 照常讀取");
}

/// 淘汰：capture 的環形上限丟掉整個檔的段後刪該檔；capture 消失（全域淘汰、session 結束）後刪全部。
#[test]
fn p5_eviction_and_capture_drop_delete_files() {
    let env = Env::with(
        "p5ev",
        SpoolOptions {
            segment_bytes: 4 << 10,
            ..SpoolOptions::default()
        },
    );
    let mut cap = env.capture("bg-ev");
    let max = 20_000;
    for i in 0..400 {
        cap.add_chunk(&format!("{i:04}{}", "e".repeat(996)), max);
        if i % 50 == 49 {
            env.idle();
        }
    }
    env.idle();
    let files = env.files();
    // 保留約 20 段 × 1000 bytes ≈ 20 KB → 至多 6～7 個 4 KiB 檔。
    assert!(files.len() <= 8, "被丟掉的段所在的檔已刪：{files:?}");
    assert_eq!(cap.chunks.len(), 20);
    let creates = env.plan.creates.load(Ordering::SeqCst);
    let removes = env.plan.removes.load(Ordering::SeqCst);
    assert!(removes >= 20, "環形上限丟掉的段所在的檔已刪：creates={creates} removes={removes}");
    assert_eq!(creates - removes, files.len(), "建過的檔除了保留中的都已刪");
    drop(cap);
    env.idle();
    assert!(env.files().is_empty(), "capture 消失後全部刪除：{:?}", env.files());
    assert_eq!(env.plan.removes.load(Ordering::SeqCst), creates);
}

// ---------------------------------------------------------------------------
// P6：完成命令的輸出超過門檻才落地；512 筆淘汰時檔案跟著刪
// ---------------------------------------------------------------------------

/// 門檻前後一格：UTF-8 bytes 數等於門檻者留記憶體，多 1 byte 者落地（3 bytes 字元同樣以 bytes 計）。
#[test]
fn p6_output_threshold_boundary() {
    assert_eq!(OUTPUT_SPOOL_MIN_BYTES, 1024);
    let env = Env::new("p6");
    let r = env.registry();
    let cases: Vec<(&str, PyValue, bool)> = vec![
        ("a1023", PyValue::from("a".repeat(1023).as_str()), false),
        ("a1024", PyValue::from("a".repeat(1024).as_str()), false),
        ("a1025", PyValue::from("a".repeat(1025).as_str()), true),
        ("cjk1023", PyValue::from("中".repeat(341).as_str()), false),
        ("cjk1026", PyValue::from("中".repeat(342).as_str()), true),
        ("int", PyValue::from(123_456_i64), false),
        ("null", PyValue::Null, false),
    ];
    for (id, v, _) in &cases {
        complete_with(&r, id, v.clone());
    }
    env.idle();
    let mut spooled = Vec::new();
    for (id, v, expect) in &cases {
        let state = r.stdout_spool_state(id);
        assert_eq!(state.is_some(), *expect, "{id}");
        if let Some(name) = state.flatten() {
            assert_eq!(file_bytes(&env, &name), v.as_str().unwrap().as_bytes(), "{id}：檔案只有 stdout 本身");
            spooled.push(name);
        }
        assert_eq!(&stdout_of(&r, id), v, "{id}：command.get 的 stdout 不變");
    }
    spooled.sort();
    assert_eq!(env.files(), spooled);
}

/// 512 筆淘汰：被淘汰紀錄的落地檔刪除，保留的紀錄照常讀到。
#[test]
fn p6_eviction_of_512_records_deletes_their_files() {
    let env = Env::new("p6ev");
    let r = env.registry();
    let n = CMD_HISTORY_MAX + 88;
    for i in 0..n {
        complete_with(&r, &format!("c{i:04}"), PyValue::from(format!("{i:04}{}", "x".repeat(4092)).as_str()));
        if i % 100 == 99 {
            env.idle();
        }
    }
    env.idle();
    assert_eq!(r.len(), CMD_HISTORY_MAX);
    assert_eq!(env.files().len(), CMD_HISTORY_MAX, "只留保留中紀錄的落地檔");
    assert!(r.get("c0000").is_none());
    let last = format!("c{:04}", n - 1);
    assert_eq!(stdout_of(&r, &last), PyValue::from(format!("{:04}{}", n - 1, "x".repeat(4092)).as_str()));
    drop(r);
    env.idle();
    assert!(env.files().is_empty(), "{:?}", env.files());
}

// ---------------------------------------------------------------------------
// P7：敏感程度不增加
// ---------------------------------------------------------------------------

/// 落地檔只有 capture 的段與 stdout 本身（記憶體裡原本就有的內容），沒有中繼資料或其他來源。
#[test]
fn p7_spool_files_hold_exactly_the_in_memory_content() {
    let env = Env::new("p7s");
    let mut cap = env.capture("bg-p7");
    let mut expected = String::new();
    for i in 0..40 {
        let c = format!("{i}: ****** \u{1b}[0m 中\r\n");
        expected.push_str(&c);
        cap.add_chunk(&c, BG_CAPTURE_MAX_BYTES);
    }
    env.idle();
    let mut cap_files: Vec<String> = env.files().into_iter().filter(|n| n.contains("-c")).collect();
    cap_files.sort_by_key(|n| u64::from_str_radix(n.rsplit_once("-c").unwrap().1.trim_end_matches(".spool"), 16).unwrap());
    let on_disk: Vec<u8> = cap_files.iter().flat_map(|f| file_bytes(&env, f)).collect();
    assert_eq!(on_disk, expected.as_bytes());
}

/// 帳密登入（DUT 回顯密碼）並重新登入過的 session：落地檔（capture 與大輸出）與 WAL 一樣不含密碼，且每一行都在
/// WAL RX 裡。recover 會先收尾 capture，登入的 RX 不會進 capture（修正前相同）；此列驗證落地不多出 WAL 以外的內容。
#[test]
fn p7_password_login_session_spools_nothing_beyond_wal() {
    const PW: &str = "Pw-d2-7f3a91";
    let env = Env::new("p7l");
    let index = BackgroundIndex::new();
    assert!(index.set_spool(env.spool.clone()));
    let h = ActorRig::new_with_bg_index(CRED_PROFILE, |_| {}, index).attach();
    h.wait_state("ATTACHED");
    h.set_env("SW_T_U", "root");
    h.set_env("SW_T_P", PW);
    h.set_env_file("/nonexistent/s21.env", &format!("SW_T_U=root\nSW_T_P={PW}\n"));
    let login = |h: &ActorRig| {
        let _ = h.dev.take_tx();
        h.dev.on_tx_reply(b"\n", b"\r\nlogin: ");
        h.dev.on_tx_reply(b"root", b"root\r\nPassword: ");
        // DUT 回顯密碼（遮蔽要處理的情況）。
        h.dev.on_tx_reply(PW.as_bytes(), format!("{PW}\r\nroot@t:/# ").as_bytes());
    };
    answer_ready_nonce(&h.dev);
    login(&h);
    let _ = h.request(SessionRequest::SessionAttach);
    h.wait_state("READY");
    assert!(h.registry_for_test().set_spool(env.spool.clone()));

    h.dev.on_tx_reply(b"dmesg\n", b"dmesg\r\nboot line\r\nroot@t:/# ");
    let id = h.submit_with("dmesg", |r| r.mode = "bg".into());
    let _ = h.wait_done(&id);
    login(&h);
    let pending = h.request_async(SessionRequest::Recover {
        timeout_s: 5.0,
        force: false,
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while pending.try_recv().is_err() {
        assert!(Instant::now() < deadline, "recover 未回覆");
        h.advance(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(5));
    }
    h.wait_state("READY");
    let big: String = (0..40).map(|i| format!("out-{i:03} {}\r\n", "p".repeat(40))).collect();
    h.dev.on_tx_reply(b"cat big\n", format!("cat big\r\n{big}root@t:/# ").as_bytes());
    let fg = h.submit_with("cat big", |_| {});
    let _ = h.wait_done(&fg);
    env.idle();

    let wal_text = wal_rx_text(&h);
    assert!(wal_text.contains("Password"), "前提：WAL 有兩次登入的 RX");
    assert!(!wal_text.contains(PW), "前提：WAL 已遮蔽密碼回顯");
    let files = env.files();
    assert!(files.iter().any(|n| n.contains("-c")), "capture 已落地：{files:?}");
    assert!(files.iter().any(|n| n.contains("-o")), "大輸出已落地：{files:?}");
    assert_spool_within_wal(&env, &wal_text, PW);
}

/// console 在 `Password:` 之後由 human 輸入密碼、DUT 回顯，而 background capture 仍在收 RX（命令已結束、尚未收尾）：
/// capture 收到的是遮蔽後的內容；落地檔與 WAL 一樣不含密碼，且每一行都在 WAL RX 裡。
#[test]
fn p7_capture_during_console_password_entry_never_lands_the_secret() {
    const SECRET: &str = "S3CR3T-d2-console";
    let env = Env::new("p7c");
    let index = BackgroundIndex::new();
    assert!(index.set_spool(env.spool.clone()));
    let profile = SHELL_PROFILE.replace("timeout_s: 2.0", "password_regex: 'Password: ?$'\n    timeout_s: 2.0");
    let h = ActorRig::new_with_hub_and_bg_index(&profile, index).ready();
    assert!(h.registry_for_test().set_spool(env.spool.clone()));
    h.dev.on_tx_reply(b"dmesg\n", b"dmesg\r\nboot line\r\nroot@t:/# ");
    let id = h.submit_with("dmesg", |r| r.mode = "bg".into());
    let _ = h.wait_done(&id);

    let console = h.attach_pty_console("d2-p7-secret");
    h.inject_rx_reader_processed(b"\r\nPassword: ");
    console.push_input(format!("{SECRET}\n").as_bytes());
    h.wait_for("secret_tx META 已寫入 WAL", |rig| {
        rig.wal_meta_events()
            .iter()
            .any(|m| m.get("event") == Some(&PyValue::from("secret_tx")))
    });
    h.inject_rx_reader_processed(format!("{SECRET}\r\nroot@t:/# ").as_bytes());
    h.wait_for("human secret prompt 結案", |rig| !rig.rx.human_tx_state().pending_human);
    let _ = h.get_state();
    env.idle();

    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 100_000,
    });
    let chunks = reply_chunks(&tail);
    let joined = chunks.concat();
    assert!(joined.contains("Password"), "前提：capture 仍在收、收到密碼提示：{chunks:?}");
    assert!(!joined.contains(SECRET), "capture 不含密碼：{chunks:?}");
    let wal_text = wal_rx_text(&h);
    assert!(!wal_text.contains(SECRET), "前提：WAL 已遮蔽");
    // capture 的段是 RX 經 `clean_text`（CRLF 收成 LF）的結果。
    let normalized = wal_text.replace("\r\n", "\n");
    for c in &chunks {
        assert!(normalized.contains(c.as_str()), "capture 的每一段都來自 WAL RX：{c:?}");
    }
    assert!(env.files().iter().any(|n| n.contains("-c")), "capture 已落地：{:?}", env.files());
    assert_spool_within_wal(&env, &wal_text, SECRET);
}

/// console unlock（`console_unlock_env`）解鎖、DUT 回顯解鎖密碼，並在 background capture 之後重開機、由 recovery
/// 重新解鎖過的 session：落地檔（capture 與大輸出）與 WAL 一樣不含解鎖密碼，且每一行都在 WAL RX 裡（審查 V053-aba4d8d-9；同
/// `p7_password_login_*`，換成 console unlock）。
#[test]
fn p7_console_unlock_session_spools_nothing_beyond_wal() {
    const SECRET: &str = "Unl0ck-d2-5c1e";
    const PROFILE: &str = "profiles:\n  cu:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    console_unlock_env: SW_T_UNLOCK\n    console_unlock_idle_s: 0.05\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: cu, act_no: 1, alias: cu+1, device_by_id: /s/by-id/usb-A}\n";
    let env = Env::new("p7u");
    let index = BackgroundIndex::new();
    assert!(index.set_spool(env.spool.clone()));
    let h = ActorRig::new_with_bg_index(PROFILE, |_| {}, index);
    h.set_env("SW_T_UNLOCK", SECRET);
    // 板子對空行不回 prompt，只在收到解鎖密碼時回顯密碼（遮蔽要處理的情況）再回 prompt。
    h.dev.on_tx_match(SECRET, Box::new(|_| format!("{SECRET}\r\nroot@t:/# ").into_bytes()));
    answer_ready_nonce(&h.dev);
    let h = h.attach();
    let wait_ready = |h: &ActorRig, what: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while h.get_state().get("state").and_then(PyValue::as_str) != Some("READY") {
            assert!(Instant::now() < deadline, "{what}：未進 READY：{:?}", h.get_state());
            h.advance(Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    wait_ready(&h, "第一次解鎖");
    assert!(h.registry_for_test().set_spool(env.spool.clone()));

    h.dev.on_tx_reply(b"dmesg\n", b"dmesg\r\nboot line\r\nroot@t:/# ");
    let id = h.submit_with("dmesg", |r| r.mode = "bg".into());
    let _ = h.wait_done(&id);
    // 重開機：板子靜默，recovery 重新走解鎖流程（再送一次密碼、DUT 再回顯一次），background capture 已有內容。
    let reboot = h.submit_with("reboot", |_| {});
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.get_state().get("state").and_then(PyValue::as_str) != Some("RECOVERING") {
        assert!(Instant::now() < deadline, "reboot 後未進 RECOVERING：{:?}", h.get_state());
        h.advance(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(5));
    }
    wait_ready(&h, "reboot 後重新解鎖");
    let _ = h.wait_done(&reboot);
    let big: String = (0..40).map(|i| format!("out-{i:03} {}\r\n", "u".repeat(40))).collect();
    h.dev.on_tx_reply(b"cat big\n", format!("cat big\r\n{big}root@t:/# ").as_bytes());
    let fg = h.submit_with("cat big", |_| {});
    let _ = h.wait_done(&fg);
    env.idle();

    let tx = String::from_utf8_lossy(&h.dev.take_tx()).into_owned();
    assert_eq!(tx.matches(SECRET).count(), 2, "前提：attach 與重開機後的 recovery 各送一次解鎖密碼：{tx:?}");
    let wal_text = wal_rx_text(&h);
    assert!(!wal_text.contains(SECRET), "前提：WAL 已遮蔽解鎖密碼的回顯");
    let files = env.files();
    assert!(files.iter().any(|n| n.contains("-c")), "capture 已落地：{files:?}");
    assert!(files.iter().any(|n| n.contains("-o")), "大輸出已落地：{files:?}");
    assert_spool_within_wal(&env, &wal_text, SECRET);
    let tail = h.request(SessionRequest::ResultTail {
        cmd_id: id,
        from_chunk: 0,
        limit: 100_000,
    });
    assert!(!reply_chunks(&tail).concat().contains(SECRET), "capture 不含解鎖密碼");
}

/// WAL 全部 RX payload 依序串起來（lossy UTF-8）。
fn wal_rx_text(h: &ActorRig) -> String {
    h.wal_rows()
        .into_iter()
        .filter(|r| r.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .map(|r| String::from_utf8_lossy(&b64(r.get("payload_b64").and_then(PyValue::as_str).unwrap_or(""))).into_owned())
        .collect::<Vec<_>>()
        .concat()
}

/// 每個落地檔：不含 `secret`，且每一行（以 CR／LF 切開）都出現在 WAL RX 裡。
fn assert_spool_within_wal(env: &Env, wal_text: &str, secret: &str) {
    let normalized = wal_text.replace("\r\n", "\n");
    for f in env.files() {
        let text = String::from_utf8(file_bytes(env, &f)).expect("落地檔是 UTF-8");
        assert!(!text.contains(secret), "落地檔不含密碼：{f}");
        for line in text.split(['\r', '\n']).filter(|l| !l.is_empty()) {
            assert!(
                wal_text.contains(line) || normalized.contains(line),
                "落地檔內容都在 WAL 裡：{f}：{line:?}"
            );
        }
    }
}

fn answer_ready_nonce(dev: &sw_pal::fakes::serial::FakeDevice) {
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text.split("__READY__").nth(1).unwrap_or("").trim().to_string();
            format!("__READY__{token}\r\nroot@t:/# ").into_bytes()
        }),
    );
}

/// 標準 base64 解碼（測試用；不引入相依套件）。
fn b64(s: &str) -> Vec<u8> {
    let val = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("非 base64 字元 {c}"),
        }
    };
    let bytes: Vec<u8> = s.bytes().filter(|&c| c != b'=').collect();
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= val(c) << (18 - 6 * i);
        }
        let take = chunk.len().saturating_sub(1);
        for i in 0..take {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// P8：Windows 語意（替身）
// ---------------------------------------------------------------------------

/// 模擬 Windows「寫入 handle 開著時刪除失敗」：寫入執行緒一律先關 handle 再刪，從不在開著時刪除；檔案全部清掉。
#[test]
fn p8_writer_closes_handle_before_delete() {
    let env = Env::with(
        "p8w",
        SpoolOptions {
            segment_bytes: 2 << 10,
            ..SpoolOptions::default()
        },
    );
    env.plan.windows_semantics.store(true, Ordering::SeqCst);
    let mut cap = env.capture("bg-p8");
    for i in 0..200 {
        cap.add_chunk(&format!("{i:04}{}", "w".repeat(500)), 8_000);
    }
    let r = env.registry();
    for i in 0..CMD_HISTORY_MAX + 10 {
        complete_with(&r, &format!("c{i}"), PyValue::from("y".repeat(2000).as_str()));
    }
    env.idle();
    drop(cap);
    drop(r);
    env.idle();
    assert_eq!(env.plan.removes_while_open.load(Ordering::SeqCst), 0, "刪除時沒有開著的寫入 handle");
    assert!(env.files().is_empty(), "{:?}", env.files());
    assert!(env.warnings().is_empty(), "{:?}", env.warnings());
}

/// 刪除暫時失敗（例如防毒或其他程式開著檔案）：寫入執行緒閒置時重試；仍刪不掉者停止時與下次啟動再清。
#[test]
fn p8_failed_deletes_are_retried_then_swept() {
    let root = unique_root("p8r");
    let plan = FaultPlan::new();
    let (warnings, warn) = warn_sink();
    let spool = open_spool(&root, &plan, warn, SpoolOptions::default()).expect("開啟");
    let dir = spool_dir_for(&root);
    let idle = |s: &Spool| assert!(s.wait_idle(Duration::from_secs(30)));

    let mut cap = mem_capture("bg-r1").spooled(Some(spool.clone()));
    cap.add_chunk("one", BG_CAPTURE_MAX_BYTES);
    idle(&spool);
    plan.remove_failures.store(1, Ordering::SeqCst);
    drop(cap);
    idle(&spool);
    assert!(spool_files(&dir).is_empty(), "第一次失敗、閒置重試成功：{:?}", spool_files(&dir));
    assert!(warnings.lock().unwrap().is_empty());

    let mut cap = mem_capture("bg-r2").spooled(Some(spool.clone()));
    cap.add_chunk("two", BG_CAPTURE_MAX_BYTES);
    idle(&spool);
    plan.remove_failures.store(1_000, Ordering::SeqCst);
    drop(cap);
    idle(&spool);
    assert_eq!(spool_files(&dir).len(), 1, "一直刪不掉：留著");
    assert!(warnings.lock().unwrap().iter().any(|w| w.contains("刪不掉")));
    spool.shutdown();
    assert_eq!(spool_files(&dir).len(), 1, "停止時仍刪不掉");
    drop(spool);
    plan.remove_failures.store(0, Ordering::SeqCst);
    let again = reopen(&root);
    assert!(spool_files(&dir).is_empty(), "下次啟動清掉：{:?}", spool_files(&dir));
    again.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

/// 前一個實例停止後重新開啟（寫入執行緒放掉最後一個參考後鎖才釋放，短暫重試）。
fn reopen(root: &Path) -> Arc<Spool> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let plan = FaultPlan::new();
        let (warnings, warn) = warn_sink();
        if let Some(s) = open_spool(root, &plan, warn, SpoolOptions::default()) {
            return s;
        }
        assert!(
            warnings.lock().unwrap().iter().all(|w| w.contains("另一個 daemon")),
            "{:?}",
            warnings.lock().unwrap()
        );
        assert!(Instant::now() < deadline, "前一個實例的鎖未釋放");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 檔名不重用：同一目錄先後兩個實例、各自的落地檔名稱都不同（Windows 上刪除中的檔名不會被新檔撞到）。
#[test]
fn p8_file_names_are_never_reused() {
    let root = unique_root("p8n");
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let spool = reopen(&root);
        let r = CommandRegistry::new();
        assert!(r.set_spool(spool.clone()));
        for i in 0..20 {
            complete_with(&r, &format!("c{i}"), PyValue::from("n".repeat(2000).as_str()));
        }
        assert!(spool.wait_idle(Duration::from_secs(30)));
        for n in spool_files(&spool_dir_for(&root)) {
            assert!(seen.insert(n.clone()), "檔名重複：{n}");
        }
        drop(r);
        spool.shutdown();
    }
    assert_eq!(seen.len(), 60);
    let _ = std::fs::remove_dir_all(&root);
}

/// 寫入執行緒閒置後收回並關閉所有 handle；之後有工作再建立。
#[test]
fn p8_idle_writer_exits_and_closes_handles() {
    let env = Env::with(
        "p8i",
        SpoolOptions {
            writer_idle: Duration::from_millis(50),
            ..SpoolOptions::default()
        },
    );
    let mut cap = env.capture("bg-i");
    cap.add_chunk("first", BG_CAPTURE_MAX_BYTES);
    env.idle();
    let deadline = Instant::now() + Duration::from_secs(10);
    while env.spool.writer_running() {
        assert!(Instant::now() < deadline, "閒置後應收回寫入執行緒");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(env.plan.open_writer_count(), 0, "收回時關閉 handle");
    // 收工前把這段期間釋放的記憶體還給系統一次（有搬出內容時；見 p1_freed_content_memory_is_returned_after_drain）。
    assert_eq!(env.spool.heap_trims(), 1, "閒置收工時整理一次 heap");
    cap.add_chunk("second", BG_CAPTURE_MAX_BYTES);
    env.idle();
    assert_eq!(env.spool.writer_spawn_count(), 2);
    assert_eq!(cap.chunks.residency().disk, 2);
    assert_eq!(all_chunks(&cap), ["first", "second"]);
}
