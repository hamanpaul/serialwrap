//! 0.5.3 D2（記憶體第二段）P2：background capture 與命令輸出改放磁碟之後，讀取端的回應逐位元組不變。
//!
//! 比對方法（P2 規則表）：
//!
//! - **capture**：`capture_tracks()` 以固定種子的 xorshift 產生操作序列，經 `BackgroundCapture` 的公開 API
//!   （`add_chunk`、`result`、`mark_terminal`、`maybe_finalize`、`force_finalize`、`last_seq`）走過：空字串、
//!   CR／LF 各種組合、2～4 bytes 的 UTF-8 字元與組合字元、單一超過上限的 chunk、上限前後一格（小上限 10／64／1000
//!   與真實上限 4,194,304 字元）、`from_chunk`／`limit` 的負值、0、上限附近與 i64 極值。每次 `result` 以 RPC 線上
//!   格式（`pyjson::RPC_WIRE`，即 `command.result_tail` 實際送出的序列化）記成一行：200 bytes 以內記全文，
//!   其餘記長度與 FNV-1a 雜湊；每次 `add_chunk` 記 `chunks.len()`、`total_bytes`、`dropped_chunks`。
//! - **命令輸出**：`registry_lines()` 以 `CommandRegistry` 走過 0～1 MiB 的 stdout（門檻候選值前後一格；ASCII 與
//!   3 bytes 字元兩種，使 bytes 與字元數各自跨過門檻）、line／background、partial、錯誤結果、非字串 stdout、
//!   `SendFailed`，以及 512 筆淘汰；每步記 `get()` 的線上格式（同 `command.get` 的 `command` 欄）與
//!   `bg_fallback_from_registry` 的回應。
//! - **actor 層**：background 命令結束後，`wal.reset` 與 `session.clear` 之後 `command.result_tail` 的回應不變
//!   （修正前的行為；改放磁碟後仍須相同）。
//!
//! golden（`v053_spool_parity.golden`）由修正前的程式（0602d2b8 的 capture.rs／arbiter.rs）產生後提交，修正後不得改動。
//! 重產（只限修正前的程式）：`SW_V053_D2_WRITE_GOLDEN=<路徑> cargo test -p sw-core --features test-fakes
//! --test v053_spool_parity p2_outputs_match_pre_change_golden`。
#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_core::arbiter::{CmdOutcome, CommandRegistry, SubmitOrigin, SubmitReq};
use sw_core::capture::{BG_CAPTURE_MAX_BYTES, BackgroundCapture};
use sw_core::session_core::{SessionRequest, bg_fallback_from_registry};
use sw_proto::constants::CMD_HISTORY_MAX;
use sw_proto::pyjson::{self, PyDict, PyValue};

// ---------------------------------------------------------------------------
// 共用：序列化、雜湊、亂數
// ---------------------------------------------------------------------------

fn wire(d: &PyDict) -> String {
    pyjson::dumps(&PyValue::Dict(d.clone()), &pyjson::RPC_WIRE)
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 200 bytes 以內記全文，否則記長度與雜湊（golden 不必收 4 MiB 的回應）。
fn short_or_hash(text: &str) -> String {
    if text.len() <= 200 && !text.contains('\n') {
        text.to_string()
    } else {
        format!("len={} fnv={:016x}", text.len(), fnv(text.as_bytes()))
    }
}

/// xorshift64（不引入相依套件；固定種子即可重現）。
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len() as u64) as usize]
    }
}

/// chunk 的組成元素：ASCII、換行的各種寫法、2～4 bytes 字元、組合字元、控制字元、替代字元。
const ATOMS: &[&str] = &[
    "a", "root@t:/# ", "line", " ", "\n", "\r\n", "\r", "\n\r", "é", "中", "😀", "e\u{301}", "\t",
    "\u{FFFD}", "\x1b", "0123456789", "ü中😀", "\u{0}", "Ω",
];

/// 由 ATOMS 組出至少 `chars` 個字元的字串（`chars == 0` 回空字串）。
fn gen_text(rng: &mut Rng, chars: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    while n < chars {
        let atom = rng.pick(ATOMS);
        out.push_str(atom);
        n += atom.chars().count();
    }
    out
}

// ---------------------------------------------------------------------------
// capture：操作序列
// ---------------------------------------------------------------------------

/// 修正前後共用的 capture 建構方式（落地版本以同一序列另跑）。
pub type CaptureFactory<'a> = &'a dyn Fn(&str) -> BackgroundCapture;

thread_local! {
    /// 每次加入 chunk／完成命令之後呼叫（落地的「每步寫完」版本用來等寫入執行緒；其餘版本不設）。不產生任何輸出行。
    static SETTLE: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
}

fn settle() {
    SETTLE.with(|s| {
        if let Some(f) = &*s.borrow() {
            f();
        }
    });
}

fn mem_capture(cmd_id: &str) -> BackgroundCapture {
    BackgroundCapture::new(cmd_id.into(), "p:COM0".into(), 7, 0, 2.0, "2026-12-25T00:00:00+00:00".into(), 0, 1)
}

struct CapTrack<'a> {
    name: &'a str,
    cap: BackgroundCapture,
    max_chars: usize,
    lines: Vec<String>,
    step: usize,
    now: u64,
}

impl<'a> CapTrack<'a> {
    fn new(name: &'a str, factory: CaptureFactory<'_>, max_chars: usize) -> Self {
        CapTrack {
            name,
            cap: factory(name),
            max_chars,
            lines: Vec::new(),
            step: 0,
            now: 0,
        }
    }

    fn label(&mut self, op: &str) -> String {
        self.step += 1;
        format!("{}.{:04}.{op}", self.name, self.step)
    }

    fn add(&mut self, chunk: &str) {
        self.cap.add_chunk(chunk, self.max_chars);
        settle();
        let label = self.label("add");
        self.lines.push(format!(
            "{label}\tin={} n={} t={} d={}",
            chunk.chars().count(),
            self.cap.chunks.len(),
            self.cap.total_bytes,
            self.cap.dropped_chunks
        ));
    }

    fn query(&mut self, from: i128, limit: i128) {
        let body = match self.cap.result(from, limit) {
            Ok(d) => short_or_hash(&wire(&d)),
            Err(e) => format!("err={}", e.message),
        };
        let label = self.label(&format!("q({from},{limit})"));
        self.lines.push(format!("{label}\t{body}"));
    }

    /// 依目前狀態挑出邊界值附近的 cursor 與 limit。
    fn query_random(&mut self, rng: &mut Rng) {
        let dropped = self.cap.dropped_chunks as i128;
        let len = self.cap.chunks.len() as i128;
        let next = dropped + len;
        let froms = [
            0,
            1,
            dropped - 1,
            dropped,
            dropped + 1,
            next - 1,
            next,
            next + 1,
            next + 5,
            -1,
            -3,
            i128::from(i64::MAX),
            i128::from(i64::MIN),
            rng.below((next + 3) as u64) as i128,
        ];
        let limits = [0, 1, 2, 3, 7, 64, 200, 1000, -1, -2, i128::from(i64::MAX)];
        let from = *rng.pick(&froms);
        let limit = *rng.pick(&limits);
        self.query(from, limit);
    }

    fn status_op(&mut self, rng: &mut Rng) {
        self.now += 500_000_000 * (1 + rng.below(6));
        let op = match rng.below(5) {
            0 => {
                let err = if rng.below(2) == 0 { None } else { Some("PROMPT_TIMEOUT") };
                self.cap.mark_terminal(self.now, err, rng.below(100));
                "mark_terminal"
            }
            1 => {
                self.cap.maybe_finalize(self.now);
                "maybe_finalize"
            }
            2 => {
                self.cap.force_finalize();
                "force_finalize"
            }
            3 => {
                self.cap.last_seq = rng.below(1_000_000);
                "last_seq"
            }
            _ => {
                self.cap.finalize_before_rx(self.now, rng.below(100));
                "finalize_before_rx"
            }
        };
        let label = self.label(op);
        self.lines.push(format!("{label}\tstatus={}", self.cap.status));
    }

    /// 結束時從頭到尾以小 limit 走一遍（跨尾段與落地部分的連續讀取）。
    fn sweep(&mut self) {
        let dropped = self.cap.dropped_chunks as i128;
        let next = dropped + self.cap.chunks.len() as i128;
        let mut from = 0;
        while from <= next {
            self.query(from, 3);
            from += 3;
        }
        self.query(dropped, i128::from(i64::MAX));
    }
}

/// 一般隨機序列：`steps` 步，chunk 長度以 `small`／`large` 字元為主。
fn random_track<'a>(
    name: &'a str,
    factory: CaptureFactory<'_>,
    seed: u64,
    max_chars: usize,
    steps: usize,
    small: usize,
    large: usize,
) -> Vec<String> {
    let mut rng = Rng(seed);
    let mut t = CapTrack::new(name, factory, max_chars);
    for _ in 0..steps {
        match rng.below(20) {
            0..=12 => {
                let chars = match rng.below(10) {
                    0 => 0,
                    1..=6 => 1 + rng.below(small as u64) as usize,
                    7..=8 => large / 2 + rng.below(large as u64) as usize,
                    _ => max_chars + rng.below(3) as usize,
                };
                let chunk = gen_text(&mut rng, chars);
                t.add(&chunk);
            }
            13..=18 => t.query_random(&mut rng),
            _ => t.status_op(&mut rng),
        }
    }
    t.sweep();
    t.lines
}

/// 上限前後一格（`max_chars` 小值與真實值）。
fn boundary_track(name: &str, factory: CaptureFactory<'_>) -> Vec<String> {
    let mut t = CapTrack::new(name, factory, 10);
    t.query(0, 200);
    t.add("abcde");
    t.add("fghij"); // 恰好 10：不丟
    t.query(0, 200);
    t.add("k"); // 11：丟最舊
    t.query(0, 200);
    t.query(1, 200);
    t.add("中中中中中中中中中"); // 9 字元：6+9=15 → 丟到只剩 ≤10 或剩一段
    t.query(0, 200);
    t.add("😀😀😀😀😀😀😀😀😀😀😀"); // 單一 11 字元：超過上限仍保留一段
    t.query(0, 200);
    t.query(3, 1);
    t.add("");
    t.query(0, 0);
    t.add("\r\n");
    t.sweep();
    t.lines
}

/// 真實上限 4,194,304 字元的前後一格。
fn real_limit_track(name: &str, factory: CaptureFactory<'_>) -> Vec<String> {
    let mut t = CapTrack::new(name, factory, BG_CAPTURE_MAX_BYTES);
    let block = "x".repeat(1 << 20);
    for _ in 0..3 {
        t.add(&block);
    }
    let mut rest = "y".repeat((1 << 20) - 1);
    rest.push('中');
    t.add(&rest); // 合計恰好 4,194,304：不丟
    t.query(0, 1);
    t.query(3, 1);
    t.add("z"); // 多 1 字元：丟最舊一段
    t.query(0, 1);
    t.query(1, 2);
    t.query(4, 200);
    let huge = "w".repeat(BG_CAPTURE_MAX_BYTES + 1);
    t.add(&huge); // 單一超過上限：只留這一段
    t.query(0, 200);
    t.add("tail");
    t.sweep();
    t.lines
}

/// 真實上限下的穩態：約 1,300 段、每段 3,500～4,500 字元（灌資料時 reader 每次讀到的大小），持續超過上限、
/// 每 40 段穿插一次查詢，最後以小 limit 從頭走到尾。
fn steady_track(name: &str, factory: CaptureFactory<'_>) -> Vec<String> {
    let mut rng = Rng(0x0123_4567_89ab_cdef);
    let mut t = CapTrack::new(name, factory, BG_CAPTURE_MAX_BYTES);
    for i in 0..1300 {
        let chars = 3500 + rng.below(1001) as usize;
        let chunk = gen_text(&mut rng, chars);
        t.add(&chunk);
        if i % 40 == 39 {
            t.query_random(&mut rng);
            let next = t.cap.dropped_chunks as i128 + t.cap.chunks.len() as i128;
            t.query(next - 2, 200);
        }
    }
    t.sweep();
    t.lines
}

/// 全部 capture 序列（修正前後同一份）。
pub fn capture_tracks(factory: CaptureFactory<'_>) -> Vec<String> {
    let mut lines = Vec::new();
    lines.extend(boundary_track("cb", factory));
    lines.extend(random_track("c64", factory, 0x9e37_79b9_7f4a_7c15, 64, 600, 12, 40));
    lines.extend(random_track("c1k", factory, 0xd1b5_4a32_d192_ed03, 1000, 600, 60, 400));
    lines.extend(random_track("c4m", factory, 0x2545_f491_4f6c_dd1d, BG_CAPTURE_MAX_BYTES, 900, 4000, 9000));
    lines.extend(steady_track("csteady", factory));
    lines.extend(real_limit_track("creal", factory));
    lines
}

// ---------------------------------------------------------------------------
// 命令輸出：CommandRegistry 的 get()
// ---------------------------------------------------------------------------

const SID: &str = "p:COM0";

fn t(n: usize) -> String {
    format!("2026-12-25T11:{:02}:{:02}.{:06}+00:00", n / 60 % 60, n % 60, n)
}

fn req(cmd: &str, mode: &str) -> SubmitReq {
    SubmitReq {
        session_id: SID.into(),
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

fn result(pairs: Vec<(&str, PyValue)>) -> CmdOutcome {
    let mut d = PyDict::new();
    for (k, v) in pairs {
        d.insert(k, v);
    }
    CmdOutcome::Result(d)
}

struct RegOut<'r> {
    r: &'r CommandRegistry,
    lines: Vec<String>,
    step: usize,
}

impl RegOut<'_> {
    fn now(&mut self) -> String {
        self.step += 1;
        t(self.step)
    }

    fn rec(&mut self, label: &str, id: &str) {
        let body = match self.r.get(id) {
            Some(d) => short_or_hash(&wire(&d)),
            None => "<none>".into(),
        };
        self.lines.push(format!("{label}\t{body}"));
        let fb = bg_fallback_from_registry(self.r, id, 3);
        self.lines.push(format!("{label}.fallback\t{}", short_or_hash(&wire(&fb))));
    }

    fn run_to(&mut self, id: &str, mode: &str, outcome: CmdOutcome) {
        let now = self.now();
        self.r.admit(req("cat x", mode), true, id.into(), &now).ok().expect("admit");
        let now = self.now();
        self.r.mark_running(id, &now);
        let now = self.now();
        self.r.complete(id, outcome, &now);
        settle();
    }
}

/// 門檻候選值前後一格的 stdout 長度。
const SIZES: &[usize] = &[
    0, 1, 2, 255, 256, 257, 511, 512, 513, 1023, 1024, 1025, 2047, 2048, 2049, 3071, 3072, 3073,
    4095, 4096, 4097, 8191, 8192, 8193, 16384, 65536, 100_000, 1 << 20,
];

fn ascii_of(len: usize, salt: usize) -> String {
    let mut s = String::with_capacity(len);
    let mut i = salt;
    while s.len() < len {
        s.push((b'a' + (i % 26) as u8) as char);
        if i % 61 == 60 && s.len() < len {
            s.push('\n');
        }
        i += 1;
    }
    s.truncate(len);
    s
}

/// 3 bytes 字元組成、UTF-8 長度恰為 `len` 附近的字串（餘數以 ASCII 補齊）。
fn cjk_of(len: usize) -> String {
    let mut s = "中".repeat(len / 3);
    s.push_str(&"b".repeat(len % 3));
    s
}

pub fn registry_lines(r: &CommandRegistry) -> Vec<String> {
    let mut o = RegOut {
        r,
        lines: Vec::new(),
        step: 0,
    };
    let mut ids = Vec::new();
    for (i, &size) in SIZES.iter().enumerate() {
        for (variant, text) in [("a", ascii_of(size, i)), ("cjk", cjk_of(size))] {
            for mode in ["line", "background"] {
                let id = format!("o{i:02}{variant}{}", &mode[..1]);
                o.run_to(
                    &id,
                    mode,
                    result(vec![
                        ("ok", PyValue::from(true)),
                        ("execution_mode", PyValue::from(if mode == "line" { "line" } else { "background" })),
                        ("stdout", PyValue::from(text.as_str())),
                        ("partial", PyValue::from(size % 2 == 1)),
                    ]),
                );
                o.rec(&format!("{id}.done"), &id);
                ids.push(id);
            }
        }
    }
    // 錯誤結果帶大輸出、非字串 stdout、送出失敗（stdout 維持初值）。
    let big = ascii_of(5000, 3);
    o.run_to(
        "err_big",
        "background",
        result(vec![
            ("ok", PyValue::from(false)),
            ("error_code", PyValue::from("PROMPT_TIMEOUT")),
            ("stdout", PyValue::from(big.as_str())),
            ("partial", PyValue::from(true)),
        ]),
    );
    o.rec("err_big.done", "err_big");
    o.run_to(
        "int_stdout",
        "line",
        result(vec![("ok", PyValue::from(true)), ("stdout", PyValue::from(5000_i64))]),
    );
    o.rec("int_stdout.done", "int_stdout");
    o.run_to(
        "null_stdout",
        "line",
        result(vec![("ok", PyValue::from(true)), ("stdout", PyValue::Null)]),
    );
    o.rec("null_stdout.done", "null_stdout");
    o.run_to("send_failed", "line", CmdOutcome::SendFailed);
    o.rec("send_failed.done", "send_failed");
    // 同一紀錄被完成兩次（第二次覆寫 stdout：大 → 小、小 → 大）。
    o.run_to(
        "twice",
        "line",
        result(vec![("ok", PyValue::from(true)), ("stdout", PyValue::from(big.as_str()))]),
    );
    let now = o.now();
    r.complete("twice", result(vec![("ok", PyValue::from(true)), ("stdout", PyValue::from("small"))]), &now);
    settle();
    o.rec("twice.small", "twice");
    let now = o.now();
    r.complete("twice", result(vec![("ok", PyValue::from(true)), ("stdout", PyValue::from(big.as_str()))]), &now);
    settle();
    o.rec("twice.big", "twice");
    // 取消後完成：canceled 紀錄不被覆寫。
    let now = o.now();
    r.admit(req("cat y", "line"), true, "canceled".into(), &now).ok().expect("admit");
    let now = o.now();
    r.mark_running("canceled", &now);
    let now = o.now();
    let _ = r.cancel("canceled", &now);
    let now = o.now();
    r.complete("canceled", result(vec![("ok", PyValue::from(true)), ("stdout", PyValue::from(big.as_str()))]), &now);
    settle();
    o.rec("canceled.done", "canceled");

    // 512 筆淘汰：每筆 4 KB 輸出；淘汰後早期紀錄查無、晚期紀錄照舊。
    let base = r.len();
    let mut ev = Vec::new();
    for i in 0..(CMD_HISTORY_MAX + 24 - base.min(CMD_HISTORY_MAX)) {
        let id = format!("ev{i:03}");
        o.run_to(
            &id,
            "line",
            result(vec![("ok", PyValue::from(true)), ("stdout", PyValue::from(ascii_of(4096, i).as_str()))]),
        );
        ev.push(id);
    }
    o.lines.push(format!("evict.len\t{}", r.len()));
    for id in ids.iter().take(6).chain(ids.iter().rev().take(3)) {
        o.rec(&format!("{id}.after_evict"), id);
    }
    for id in ["err_big", "twice", "canceled", "ev000", "ev001", "ev100"] {
        o.rec(&format!("{id}.after_evict"), id);
    }
    for id in ev.iter().rev().take(4) {
        o.rec(&format!("{id}.after_evict"), id);
    }
    o.lines
}

// ---------------------------------------------------------------------------
// golden
// ---------------------------------------------------------------------------

const GOLDEN: &str = include_str!("v053_spool_parity.golden");

fn all_lines(factory: CaptureFactory<'_>, registry: &CommandRegistry) -> Vec<String> {
    let mut lines = capture_tracks(factory);
    lines.extend(registry_lines(registry));
    lines
}

/// 逐行比對 golden（第一個不同的行即失敗，訊息帶行號）。
pub fn assert_matches_golden(lines: &[String], what: &str) {
    let golden: Vec<&str> = GOLDEN.lines().collect();
    for (i, (got, want)) in lines.iter().zip(golden.iter()).enumerate() {
        assert_eq!(got, want, "{what}：第 {} 行與修正前不同", i + 1);
    }
    assert_eq!(lines.len(), golden.len(), "{what}：行數與修正前不同");
}

/// P2：capture 與命令輸出的讀取回應和修正前逐位元組相同（純記憶體路徑）。
#[test]
fn p2_outputs_match_pre_change_golden() {
    let registry = CommandRegistry::new();
    let lines = all_lines(&mem_capture, &registry);
    if let Some(path) = std::env::var_os("SW_V053_D2_WRITE_GOLDEN") {
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
        return;
    }
    assert_matches_golden(&lines, "記憶體");
}

// ---------------------------------------------------------------------------
// actor 層：wal.reset 與 session.clear 之後仍讀得到
// ---------------------------------------------------------------------------

/// 等待 reader 在途閘門喚醒 actor 並完成已到期 capture 的收尾（同 command_exec.rs）。
fn settle_pending_capture_finalize(h: &ActorRig) {
    assert!(
        h.rx.wait_for_reader_finalize_for_test(Duration::from_secs(5)),
        "reader 結束在途 read 後應喚醒 actor 收尾"
    );
    let _ = h.get_state();
}

fn tail(h: &ActorRig, id: &str, from: i128, limit: i128) -> String {
    wire(&h.request(SessionRequest::ResultTail {
        cmd_id: id.to_string(),
        from_chunk: from,
        limit,
    }))
}

/// 修正前的行為：background capture 結束後，`wal.reset` 與 `session.clear` 都不影響 `command.result_tail`。
/// 改放磁碟之後，這兩個時點也不得讓回應改變。
#[test]
fn p2_capture_readable_after_wal_reset_and_session_clear() {
    readable_after_wal_reset_and_session_clear(None);
}

fn readable_after_wal_reset_and_session_clear(spool: Option<&SpoolEnv>) {
    let index = sw_core::capture::BackgroundIndex::new();
    if let Some(env) = spool {
        assert!(index.set_spool(env.spool.clone()));
    }
    let h = ActorRig::new_with_bg_index(SHELL_PROFILE, |_| {}, index).ready();
    h.dev.on_tx_reply(b"dmesg\n", b"dmesg\r\nline1\r\n\xe4\xb8\xad\xe6\x96\x87\r\nroot@t:/# ");
    let id = h.submit_with("dmesg", |r| r.mode = "bg".into());
    let _ = h.wait_done(&id);
    h.advance(Duration::from_millis(2_100));
    settle_pending_capture_finalize(&h);
    let before = tail(&h, &id, 0, 200);
    assert!(before.contains("\"status\":\"done\""), "{before}");
    assert!(before.contains("line1"), "{before}");
    let before_partial = tail(&h, &id, 1, 1);
    let files_before = spool.map(|env| {
        assert!(env.spool.wait_idle(Duration::from_secs(10)));
        let files = env.files();
        assert!(!files.is_empty(), "capture 已寫到落地檔");
        assert_eq!(tail(&h, &id, 0, 200), before, "改從落地檔讀取後回應不變");
        files
    });

    h.wal_reset_for_test();
    assert_eq!(tail(&h, &id, 0, 200), before, "wal.reset 之後 result_tail 不變");
    assert_eq!(tail(&h, &id, 1, 1), before_partial);

    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", b"root@t:/# ");
    let cleared = h.request(SessionRequest::Clear);
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    h.wait_state("READY");
    assert_eq!(tail(&h, &id, 0, 200), before, "session.clear 之後 result_tail 不變");
    assert_eq!(tail(&h, &id, 1, 1), before_partial);
    if let (Some(env), Some(files)) = (spool, files_before) {
        // 修正前這兩個時點不清 capture；落地檔留到 capture 被淘汰、session 結束或 daemon 停止（SPEC-GAP，見 changelog）。
        assert!(env.spool.wait_idle(Duration::from_secs(10)));
        let now = env.files();
        for f in &files {
            assert!(now.contains(f), "wal.reset／session.clear 不刪 capture 仍在使用的落地檔：{f}");
        }
        assert!(env.warnings().is_empty(), "{:?}", env.warnings());
    }
}

// ---------------------------------------------------------------------------
// 落地版本：同一序列、同一份 golden（P2 的各種時序與 P3 的各種失敗）
// ---------------------------------------------------------------------------

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use sw_core::spool::{Spool, SpoolOptions, is_spool_file_name};
use sw_pal::spool_fs::fault::{FaultPlan, FaultSpoolFs};

/// 一個測試專用的 state 目錄與其中的落地檔目錄（native 檔案系統外包一層故障注入）。
pub struct SpoolEnv {
    root: PathBuf,
    pub spool: Arc<Spool>,
    pub plan: Arc<FaultPlan>,
    warnings: Arc<Mutex<Vec<String>>>,
}

fn unique_root(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("sw-v053-d2-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&root).expect("建立測試 state 目錄");
    root
}

impl SpoolEnv {
    pub fn new(tag: &str, opts: SpoolOptions) -> SpoolEnv {
        let root = unique_root(tag);
        let plan = FaultPlan::new();
        let fs = FaultSpoolFs::new(sw_pal::spool_fs::native(), plan.clone());
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = warnings.clone();
        let spool = Spool::open_with(
            &*fs,
            &root.join("spool"),
            Arc::new(move |m: String| sink.lock().unwrap().push(m)),
            opts,
        )
        .expect("開啟落地檔目錄");
        SpoolEnv {
            root,
            spool,
            plan,
            warnings,
        }
    }

    /// 落地檔目錄內符合命名規則的檔名（排序）。
    pub fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join("spool"))
            .expect("列出落地檔目錄")
            .map(|e| e.expect("目錄項").file_name().to_string_lossy().into_owned())
            .filter(|n| is_spool_file_name(n))
            .collect();
        names.sort();
        names
    }

    pub fn warnings(&self) -> Vec<String> {
        self.warnings.lock().unwrap().clone()
    }

    fn idle(&self) {
        assert!(self.spool.wait_idle(Duration::from_secs(60)), "寫入執行緒未在期限內收工");
    }
}

impl Drop for SpoolEnv {
    fn drop(&mut self) {
        self.plan.open_gate();
        self.spool.shutdown();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 以落地 capture 與掛上落地檔的 registry 跑完整序列。`each_step`：每次加入 chunk／完成命令後等寫入執行緒收工，
/// 使讀取一定走落地檔；否則寫入與讀取同時進行。
fn spool_lines(env: &SpoolEnv, each_step: bool) -> Vec<String> {
    let spool = env.spool.clone();
    let registry = CommandRegistry::new();
    assert!(registry.set_spool(spool.clone()));
    if each_step {
        let s = spool.clone();
        SETTLE.with(|c| {
            *c.borrow_mut() = Some(Box::new(move || {
                assert!(s.wait_idle(Duration::from_secs(60)), "寫入執行緒未在期限內收工");
            }))
        });
    }
    let factory = |id: &str| mem_capture(id).spooled(Some(spool.clone()));
    let lines = all_lines(&factory, &registry);
    SETTLE.with(|c| *c.borrow_mut() = None);
    lines
}

/// 每一步都寫完才讀：讀取跨記憶體尾段與多個落地檔（小段大小使 capture 跨很多檔）。結束後 capture 全部消失、
/// registry 釋放，落地檔全部刪除。
#[test]
fn p2_spool_each_step_written_matches_golden() {
    let env = SpoolEnv::new(
        "each",
        SpoolOptions {
            segment_bytes: 64 << 10,
            ..SpoolOptions::default()
        },
    );
    let lines = spool_lines(&env, true);
    assert_matches_golden(&lines, "落地（每步寫完）");
    env.idle();
    assert!(env.files().is_empty(), "capture 與命令紀錄都已釋放，落地檔應全部刪除：{:?}", env.files());
    assert!(env.warnings().is_empty(), "{:?}", env.warnings());
    assert!(env.plan.creates.load(std::sync::atomic::Ordering::SeqCst) > 100, "確實寫了落地檔");
}

/// 寫入執行緒與讀取同時進行（沒有等待）：每次讀取時各段可能在記憶體或已在檔案。
#[test]
fn p2_spool_concurrent_writer_matches_golden() {
    for round in 0..2 {
        let env = SpoolEnv::new(
            "conc",
            SpoolOptions {
                segment_bytes: if round == 0 { 1 << 20 } else { 8 << 10 },
                ..SpoolOptions::default()
            },
        );
        let lines = spool_lines(&env, false);
        assert_matches_golden(&lines, &format!("落地（同時寫入，第 {round} 輪）"));
        env.idle();
        assert!(env.files().is_empty(), "{:?}", env.files());
        assert!(env.warnings().is_empty(), "{:?}", env.warnings());
    }
}

/// 慢寫入：每次寫入都延遲，讀取多半碰到「部分已寫、部分仍在記憶體」。
#[test]
fn p2_spool_slow_writer_matches_golden() {
    let env = SpoolEnv::new(
        "slow",
        SpoolOptions {
            segment_bytes: 256 << 10,
            ..SpoolOptions::default()
        },
    );
    *env.plan.append_delay.lock().unwrap() = Duration::from_micros(300);
    let lines = spool_lines(&env, false);
    assert_matches_golden(&lines, "落地（慢寫入）");
    *env.plan.append_delay.lock().unwrap() = Duration::ZERO;
    env.idle();
    assert!(env.files().is_empty(), "{:?}", env.files());
    assert!(env.warnings().is_empty(), "{:?}", env.warnings());
}

/// 寫入完全卡住（磁碟不回應）：全部留在記憶體、上限不變，回應照舊；恢復後清乾淨。
#[test]
fn p2_spool_stalled_writer_matches_golden() {
    let env = SpoolEnv::new("stall", SpoolOptions::default());
    env.plan.close_gate();
    let lines = spool_lines(&env, false);
    assert_matches_golden(&lines, "落地（寫入卡住）");
    env.plan.open_gate();
    env.idle();
    assert!(env.files().is_empty(), "{:?}", env.files());
    assert!(env.warnings().is_empty(), "{:?}", env.warnings());
}

/// 落地版本的 actor 層：`wal.reset` 與 `session.clear` 之後仍讀得到，且回應與記憶體版本相同。
#[test]
fn p2_spool_capture_readable_after_wal_reset_and_session_clear() {
    let env = SpoolEnv::new("actor", SpoolOptions::default());
    readable_after_wal_reset_and_session_clear(Some(&env));
}

/// 依 cmd_id 計算 capture 寫入失敗的 WARNING 數（每份 capture 至多一次）。
fn capture_warning_counts(warnings: &[String]) -> std::collections::BTreeMap<String, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for w in warnings {
        if let Some(rest) = w.strip_prefix("serialwrapd: background capture ") {
            let id = rest.split(' ').next().unwrap_or("").to_string();
            *counts.entry(id).or_insert(0) += 1;
        }
    }
    counts
}

fn output_warning_count(warnings: &[String]) -> usize {
    warnings
        .iter()
        .filter(|w| w.starts_with("serialwrapd: 命令輸出寫不進落地檔"))
        .count()
}

const TRACK_IDS: [&str; 6] = ["cb", "c64", "c1k", "c4m", "csteady", "creal"];

/// P3 磁碟滿（一開始就建不了檔）與目錄不可寫：全部留記憶體，回應同修正前；每份 capture 只記一次 WARNING，
/// 命令輸出連續失敗只記一次。
#[test]
fn p3_create_failure_falls_back_to_memory_with_one_warning_per_capture() {
    for (what, err) in [("磁碟滿", FaultPlan::enospc()), ("目錄不可寫", FaultPlan::eacces())] {
        let env = SpoolEnv::new("cfail", SpoolOptions::default());
        *env.plan.create_error.lock().unwrap() = Some(err);
        let lines = spool_lines(&env, true);
        assert_matches_golden(&lines, what);
        env.idle();
        let warnings = env.warnings();
        let counts = capture_warning_counts(&warnings);
        for id in TRACK_IDS {
            assert_eq!(counts.get(id), Some(&1), "{what}：capture {id} 只記一次 WARNING：{warnings:?}");
        }
        assert_eq!(counts.len(), TRACK_IDS.len(), "{warnings:?}");
        assert_eq!(output_warning_count(&warnings), 1, "{what}：{warnings:?}");
        assert_eq!(warnings.len(), TRACK_IDS.len() + 1, "{what}：{warnings:?}");
        assert!(env.files().is_empty(), "{:?}", env.files());
    }
}

/// P3 寫到一半失敗（剩餘空間用完時寫進一部分再回 ENOSPC）：已寫出的部分照舊從檔案讀，之後留記憶體；
/// 回應同修正前。
#[test]
fn p3_partial_write_failure_keeps_written_part_and_matches_golden() {
    let env = SpoolEnv::new(
        "partial",
        SpoolOptions {
            segment_bytes: 64 << 10,
            ..SpoolOptions::default()
        },
    );
    *env.plan.append_budget.lock().unwrap() = Some(3 << 20);
    let lines = spool_lines(&env, true);
    assert_matches_golden(&lines, "寫到一半失敗");
    env.idle();
    let warnings = env.warnings();
    let counts = capture_warning_counts(&warnings);
    assert!(counts.values().all(|&n| n == 1), "{warnings:?}");
    assert!(counts.contains_key("c4m"), "預算在 c4m 用完：{warnings:?}");
    assert!(!counts.contains_key("cb") && !counts.contains_key("c64"), "預算用完前的 capture 不告警：{warnings:?}");
    assert!(output_warning_count(&warnings) <= 1, "{warnings:?}");
    assert!(env.files().is_empty(), "{:?}", env.files());
}

