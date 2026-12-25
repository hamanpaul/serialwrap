//! 0.5.3 D1（記憶體第一段）M3：命令紀錄改為固定欄位結構，只在回應時組成字典。
//!
//! 規則：所有回應逐位元組相同（鍵的順序、缺省值、null 與缺鍵的差別、數字格式）。
//!
//! 逐位元組比對的做法：`scenarios()` 以公開 API 走過每一種命令狀態與模式（line、background、interactive、
//! 取消、逾時、沖刷、error_detail、partial、human gate、孤兒丟棄、撤回、淘汰），每一步把 `get()` 的副本以
//! RPC 線上格式（`pyjson::RPC_WIRE`，即 `command.get` 實際送出的序列化）寫成一行，另附 `Debug` 表示的
//! FNV-1a 雜湊（可分辨 JSON 看不出的型別差異，例如 `PyInt::Small` 與 `PyInt::Big`）。`cancel()` 回應、
//! `error_codes()`、`records_for_test()` 的 cmd_id 順序、`len()`、`pending()`、`is_outstanding()`、
//! `is_terminal()` 也逐步記下。golden（`v053_mem_command_record.golden`）由修正前的程式（main dded13da 的
//! arbiter）產生後提交，修正後不得改動；超長輸出（1 MiB stdout）只記長度與雜湊。
//!
//! 重產 golden（只限修正前的程式）：`SW_V053_M3_WRITE_GOLDEN=<路徑> cargo test ... m3_record_outputs`。
#![cfg(feature = "test-fakes")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use sw_core::arbiter::{
    AbortClass, CmdOutcome, CommandRegistry, RunDecision, SubmitOrigin, SubmitReq,
};
use sw_proto::constants::CMD_HISTORY_MAX;
use sw_proto::pyjson::{self, PyDict, PyInt, PyValue};
use sw_proto::pyre::SharedRegex;

/// 只計本執行緒的存活 bytes（配置加、釋放減）。
struct Counting;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = LIVE.try_with(|c| c.set(c.get() + layout.size() as isize));
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let _ = LIVE.try_with(|c| c.set(c.get() + layout.size() as isize));
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = LIVE.try_with(|c| c.set(c.get() - layout.size() as isize));
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = LIVE.try_with(|c| c.set(c.get() + new_size as isize - layout.size() as isize));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn live() -> isize {
    LIVE.with(|c| c.get())
}

const SID: &str = "p:COM0";
const SID_B: &str = "p:COM1";

fn t(n: usize) -> String {
    format!("2026-12-25T10:{:02}:{:02}.{:06}+00:00", n / 60 % 60, n % 60, n)
}

fn req(cmd: &str) -> SubmitReq {
    SubmitReq {
        session_id: SID.into(),
        command: cmd.into(),
        source: "agent".into(),
        mode: "line".into(),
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

fn dict(pairs: Vec<(&str, PyValue)>) -> PyDict {
    let mut d = PyDict::new();
    for (k, v) in pairs {
        d.insert(k, v);
    }
    d
}

fn wire(v: &PyValue) -> String {
    pyjson::dumps(v, &pyjson::RPC_WIRE)
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 逐步記錄觀察結果；每行 `label<TAB>內容`。
struct Out {
    lines: Vec<String>,
    step: usize,
}

impl Out {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            step: 0,
        }
    }
    fn now(&mut self) -> String {
        self.step += 1;
        t(self.step)
    }
    fn line(&mut self, label: &str, body: String) {
        assert!(!body.contains('\n'), "{label}：內容不得含換行");
        self.lines.push(format!("{label}\t{body}"));
    }
    /// `get()` 的 RPC 線上格式＋Debug 雜湊。
    fn rec(&mut self, label: &str, r: &CommandRegistry, id: &str) {
        let body = match r.get(id) {
            Some(d) => {
                let debug = format!("{d:?}");
                format!("{}\tdbg={:016x}", wire(&PyValue::Dict(d)), fnv(debug.as_bytes()))
            }
            None => "<none>".into(),
        };
        self.line(label, body);
    }
    /// 超長紀錄只記長度與雜湊。
    fn rec_hashed(&mut self, label: &str, r: &CommandRegistry, id: &str) {
        let d = r.get(id).expect("紀錄存在");
        let w = wire(&PyValue::Dict(d.clone()));
        let debug = format!("{d:?}");
        self.line(
            label,
            format!(
                "len={} wire={:016x} dbg={:016x}",
                w.len(),
                fnv(w.as_bytes()),
                fnv(debug.as_bytes())
            ),
        );
    }
    fn dict(&mut self, label: &str, d: &PyDict) {
        self.line(label, wire(&PyValue::Dict(d.clone())));
    }
    /// 整個登錄表的查詢面：len、error_codes、records 順序、各 cmd_id 的 pending／outstanding／terminal。
    fn registry(&mut self, label: &str, r: &CommandRegistry, ids: &[&str], sessions: &[&str]) {
        let codes: Vec<String> = r
            .error_codes()
            .into_iter()
            .map(|(id, code)| format!("{id}={}", code.unwrap_or_else(|| "~".into())))
            .collect();
        let order: Vec<String> = r
            .records_for_test()
            .iter()
            .map(|d| d.get("cmd_id").and_then(PyValue::as_str).unwrap_or("?").to_string())
            .collect();
        let flags: Vec<String> = ids
            .iter()
            .map(|id| {
                format!(
                    "{id}:o{}t{}",
                    u8::from(r.is_outstanding(id)),
                    u8::from(r.is_terminal(id))
                )
            })
            .collect();
        let pending: Vec<String> = sessions
            .iter()
            .map(|s| format!("{s}={}", r.pending(s)))
            .collect();
        self.line(
            label,
            format!(
                "len={} codes=[{}] order=[{}] flags=[{}] pending=[{}]",
                r.len(),
                codes.join(","),
                order.join(","),
                flags.join(","),
                pending.join(",")
            ),
        );
    }
}

fn admit(o: &mut Out, r: &CommandRegistry, id: &str, rq: SubmitReq) {
    let now = o.now();
    match r.admit(rq, true, id.into(), &now) {
        Ok(a) => {
            o.dict(&format!("{id}.admit.response"), &a.response);
        }
        Err(e) => o.dict(&format!("{id}.admit.rejected"), &e),
    }
    o.rec(&format!("{id}.accepted"), r, id);
}

fn run(o: &mut Out, r: &CommandRegistry, id: &str) {
    let now = o.now();
    let d = match r.mark_running(id, &now) {
        RunDecision::Run => "run",
        RunDecision::Skip => "skip",
    };
    o.line(&format!("{id}.mark_running"), d.into());
    o.rec(&format!("{id}.running"), r, id);
}

fn complete(o: &mut Out, r: &CommandRegistry, id: &str, tag: &str, outcome: CmdOutcome) {
    let now = o.now();
    r.complete(id, outcome, &now);
    o.rec(&format!("{id}.complete.{tag}"), r, id);
}

fn s(v: impl Into<PyValue>) -> PyValue {
    v.into()
}

fn result(pairs: Vec<(&str, PyValue)>) -> CmdOutcome {
    CmdOutcome::Result(dict(pairs))
}

fn scenarios() -> Vec<String> {
    let mut o = Out::new();
    let r = CommandRegistry::new();

    // line：一般成功。
    admit(&mut o, &r, "line1", req("ls -la"));
    run(&mut o, &r, "line1");
    complete(
        &mut o,
        &r,
        "line1",
        "ok",
        result(vec![("ok", s(true)), ("stdout", s("total 0\n")), ("partial", s(false))]),
    );

    // fg 原始 mode、所有選填欄位、負 priority、浮點格式；逾時（ok=false、partial=true）。
    let mut rq = req("cat /proc/meminfo");
    rq.mode = "fg".into();
    rq.expected_duration_s = Some(1.5);
    rq.completion_regex = Some(SharedRegex::new(r"\$ $"));
    rq.expect_reboot = true;
    rq.priority = -5;
    rq.timeout_s = 0.1;
    admit(&mut o, &r, "fg1", rq);
    run(&mut o, &r, "fg1");
    complete(
        &mut o,
        &r,
        "fg1",
        "timeout",
        result(vec![
            ("ok", s(false)),
            ("error_code", s("COMMAND_TIMEOUT")),
            ("stdout", s("MemTotal:")),
            ("partial", s(true)),
            ("recovery_action", s("ctrl_c")),
        ]),
    );

    // background：bg → execution_mode background；capture id 由 result 帶入。
    let mut rq = req("dmesg -w");
    rq.mode = "bg".into();
    rq.expected_duration_s = Some(0.0);
    admit(&mut o, &r, "bg1", rq);
    run(&mut o, &r, "bg1");
    complete(
        &mut o,
        &r,
        "bg1",
        "ok",
        result(vec![
            ("ok", s(true)),
            ("status", s("accepted")),
            ("background_capture_id", s("bg1")),
            ("execution_mode", s("background")),
            ("stdout", s("")),
        ]),
    );

    // interactive：status interactive、interactive_session_id。
    let mut rq = req("top");
    rq.mode = "interactive".into();
    admit(&mut o, &r, "int1", rq);
    run(&mut o, &r, "int1");
    complete(
        &mut o,
        &r,
        "int1",
        "interactive",
        result(vec![
            ("ok", s(true)),
            ("status", s("interactive")),
            ("interactive_session_id", s("lease-1")),
        ]),
    );

    // 未知 mode 原樣保留於 mode 與 execution_mode。
    let mut rq = req("x");
    rq.mode = "weird-mode".into();
    admit(&mut o, &r, "mode1", rq);

    // ok=false 的各種 error_code：空字串、缺鍵、null、整數、truthy 字串；ok 為非 bool。
    for (id, pairs) in [
        ("err_empty", vec![("ok", s(false)), ("error_code", s(""))]),
        ("err_missing", vec![("ok", s(false))]),
        ("err_null", vec![("ok", s(false)), ("error_code", PyValue::Null)]),
        (
            "err_int",
            vec![("ok", s(false)), ("error_code", PyValue::Int(PyInt::Small(7)))],
        ),
        ("err_zero_ok", vec![("ok", PyValue::Int(PyInt::Small(0)))]),
        ("ok_str", vec![("ok", s("yes")), ("stdout", s("y"))]),
        ("ok_absent", vec![("stdout", s("no ok key"))]),
        (
            "err_detail",
            vec![
                ("ok", s(false)),
                ("error_code", s("SEND_FAILED")),
                ("error_detail", s("write EIO")),
                ("detail", PyValue::Dict(dict(vec![("x", s(1i64))]))),
            ],
        ),
    ] {
        admit(&mut o, &r, id, req(id));
        run(&mut o, &r, id);
        complete(&mut o, &r, id, "result", result(pairs));
    }

    // result 欄位為非常見型別：stdout null、partial 整數、recovery_action 字典、execution_mode 清單、浮點。
    admit(&mut o, &r, "odd1", req("odd"));
    run(&mut o, &r, "odd1");
    complete(
        &mut o,
        &r,
        "odd1",
        "odd",
        result(vec![
            ("ok", s(true)),
            ("stdout", PyValue::Null),
            ("partial", PyValue::Int(PyInt::Small(1))),
            (
                "recovery_action",
                PyValue::Dict(dict(vec![("keys", PyValue::List(vec![s("\u{3}"), s(2.5)]))])),
            ),
            ("execution_mode", PyValue::List(vec![s("a"), PyValue::Null])),
            ("background_capture_id", PyValue::Float(1e16)),
            ("interactive_session_id", PyValue::Int(PyInt::Big("123456789012345678901234567890123456789012".into()))),
            ("unrelated", s("ignored")),
        ]),
    );

    // SendFailed 與三種 Aborted。
    for (id, tag, outcome) in [
        ("sf1", "send_failed", CmdOutcome::SendFailed),
        ("ab_in", "aborted_in_flight", CmdOutcome::Aborted(AbortClass::InFlight)),
        ("ab_ns", "aborted_not_submitted", CmdOutcome::Aborted(AbortClass::NotSubmitted)),
        ("ab_un", "aborted_unknown", CmdOutcome::Aborted(AbortClass::Unknown)),
    ] {
        admit(&mut o, &r, id, req(id));
        run(&mut o, &r, id);
        complete(&mut o, &r, id, tag, outcome);
    }

    // 取消：accepted、running（之後 complete 不覆寫）、done、error、不存在；取消後 mark_running 略過。
    admit(&mut o, &r, "can_acc", req("sleep 1"));
    let now = o.now();
    let resp = r.cancel("can_acc", &now);
    o.dict("can_acc.cancel", &resp);
    o.rec("can_acc.canceled", &r, "can_acc");
    run(&mut o, &r, "can_acc");
    admit(&mut o, &r, "can_run", req("sleep 2"));
    run(&mut o, &r, "can_run");
    o.registry("can_run.registry_before_cancel", &r, &["can_run"], &[SID]);
    let now = o.now();
    let resp = r.cancel("can_run", &now);
    o.dict("can_run.cancel", &resp);
    o.registry("can_run.registry_after_cancel", &r, &["can_run"], &[SID]);
    complete(&mut o, &r, "can_run", "after_cancel", result(vec![("ok", s(true)), ("stdout", s("late"))]));
    o.registry("can_run.registry_after_complete", &r, &["can_run"], &[SID]);
    for id in ["line1", "sf1", "nope"] {
        let now = o.now();
        let resp = r.cancel(id, &now);
        o.dict(&format!("{id}.cancel"), &resp);
    }

    // 沖刷：同 session 的 accepted 改 error；running 與他 session 不動。
    admit(&mut o, &r, "fl_a1", req("a1"));
    admit(&mut o, &r, "fl_a2", req("a2"));
    admit(&mut o, &r, "fl_run", req("r"));
    run(&mut o, &r, "fl_run");
    let mut rq = req("b1");
    rq.session_id = SID_B.into();
    admit(&mut o, &r, "fl_b1", rq);
    o.registry("flush.before", &r, &["fl_a1", "fl_a2", "fl_run", "fl_b1"], &[SID, SID_B]);
    let now = o.now();
    let flushed = r.flush_session(SID, "FLUSHED_BY_RECOVERY", &now);
    o.line("flush.ids", flushed.join(","));
    for id in ["fl_a1", "fl_a2", "fl_run", "fl_b1"] {
        o.rec(&format!("{id}.after_flush"), &r, id);
    }
    o.registry("flush.after", &r, &["fl_a1", "fl_a2", "fl_run", "fl_b1"], &[SID, SID_B]);

    // human gate 到期：附 detail（巢狀、非 ASCII、整數與浮點）；再呼叫一次不改寫。
    let detail = dict(vec![
        ("reason", s("human_line_in_flight")),
        ("中文", s("值 ✓ \u{1F600}")),
        ("n", s(3i64)),
        ("f", s(2.25)),
        ("nested", PyValue::Dict(dict(vec![("a", PyValue::Null), ("b", s(false))]))),
    ]);
    admit(&mut o, &r, "hg1", req("hg"));
    let now = o.now();
    let changed = r.expire_human_gate("hg1", detail.clone(), &now);
    o.line("hg1.expire", changed.to_string());
    o.rec("hg1.expired", &r, "hg1");
    let now = o.now();
    let changed = r.expire_human_gate("hg1", detail.clone(), &now);
    o.line("hg1.expire_again", changed.to_string());
    o.rec("hg1.expired_again", &r, "hg1");

    // pending_human：附 detail；不可取消。
    admit(&mut o, &r, "ph1", req("ph"));
    let now = o.now();
    let changed = r.finish_pending_human("ph1", detail.clone(), &now);
    o.line("ph1.finish", changed.to_string());
    o.rec("ph1.pending_human", &r, "ph1");
    let now = o.now();
    let resp = r.cancel("ph1", &now);
    o.dict("ph1.cancel", &resp);
    run(&mut o, &r, "ph1");
    o.registry("ph1.registry", &r, &["hg1", "ph1"], &[SID]);

    // 孤兒丟棄：accepted、running（started_at 回 null）、已結束（不改寫）。
    admit(&mut o, &r, "un_acc", req("u1"));
    let now = o.now();
    r.finish_unstarted("un_acc", "ORPHAN_LINE_DROPPED", &now);
    o.rec("un_acc.finished", &r, "un_acc");
    admit(&mut o, &r, "un_run", req("u2"));
    run(&mut o, &r, "un_run");
    let now = o.now();
    r.finish_unstarted("un_run", "ORPHAN_LINE_DROPPED", &now);
    o.rec("un_run.finished", &r, "un_run");
    let now = o.now();
    r.finish_unstarted("line1", "ORPHAN_LINE_DROPPED", &now);
    o.rec("line1.finish_unstarted_after_done", &r, "line1");

    // 撤回 mark_running：running → accepted（started_at null），再取件。
    admit(&mut o, &r, "rv1", req("rv"));
    run(&mut o, &r, "rv1");
    o.line("rv1.revert", r.revert_running_to_accepted("rv1").to_string());
    o.rec("rv1.reverted", &r, "rv1");
    o.line("rv1.revert_again", r.revert_running_to_accepted("rv1").to_string());
    run(&mut o, &r, "rv1");

    // 非 ASCII、控制字元與長命令（> 4 KB 警告）、非 ASCII source。
    let mut rq = req("echo '中文 ✓ \u{1F600}' \u{7}\t\"q\" \\ end");
    rq.source = "human:操作員".into();
    admit(&mut o, &r, "uni1", rq);
    let long = "x".repeat(5000);
    admit(&mut o, &r, "long1", req(&long));
    o.rec_hashed("long1.accepted_hashed", &r, "long1");

    // 超長輸出：1 MiB stdout（含控制字元與非 ASCII）。
    admit(&mut o, &r, "big1", req("cat big"));
    run(&mut o, &r, "big1");
    let mut big = String::with_capacity(1 << 20);
    while big.len() < (1 << 20) {
        big.push_str("line \u{1b}[31m紅\u{1b}[0m \u{0} tab\t\r\n");
    }
    let now = o.now();
    r.complete(
        "big1",
        result(vec![("ok", s(true)), ("stdout", s(big.as_str())), ("partial", s(true))]),
        &now,
    );
    o.rec_hashed("big1.done_hashed", &r, "big1");

    // 浮點與整數邊界：timeout_s、expected_duration_s、priority。
    for (id, timeout, expected, priority) in [
        ("num1", 30.0, Some(1e-7), 0i128),
        ("num2", 1e16, Some(123_456_789.125), i128::MAX),
        ("num3", 0.0, Some(-0.0), i128::MIN),
        ("num4", f64::INFINITY, None, 1),
        ("num5", 3.0000000000000004, Some(f64::NAN), -1),
    ] {
        let mut rq = req(id);
        rq.timeout_s = timeout;
        rq.expected_duration_s = expected;
        rq.priority = priority;
        admit(&mut o, &r, id, rq);
    }

    // 以空字串時間結束：done_at 非 null 但為假值（truthy 與非 null 兩種判定的差別）。
    admit(&mut o, &r, "empty_ts", req("e"));
    run(&mut o, &r, "empty_ts");
    r.complete("empty_ts", result(vec![("ok", s(true))]), "");
    o.rec("empty_ts.done", &r, "empty_ts");
    o.registry("empty_ts.registry", &r, &["empty_ts"], &[SID]);
    let now = o.now();
    o.line("empty_ts.flush", r.flush_session(SID, "FLUSHED_BY_SHUTDOWN", &now).join(","));
    run(&mut o, &r, "empty_ts");

    // test-fakes：改寫 session_id。
    r.set_session_id_for_test("num1", "old:COM0");
    o.rec("num1.session_rewritten", &r, "num1");

    o.registry(
        "all.registry",
        &r,
        &["line1", "fg1", "bg1", "int1", "can_acc", "can_run", "hg1", "ph1", "big1", "num1"],
        &[SID, SID_B, "old:COM0"],
    );

    // 淘汰：再加滿到超過 CMD_HISTORY_MAX，done_at 依序遞增；在途與未結束者保留。
    let base = r.len();
    let mut ids = Vec::new();
    for i in 0..(CMD_HISTORY_MAX + 8 - base) {
        let id = format!("ev{i:03}");
        let now = o.now();
        r.admit(req("ev"), true, id.clone(), &now).ok().unwrap();
        if i % 7 != 0 {
            let now = o.now();
            r.mark_running(&id, &now);
            let now = o.now();
            r.complete(&id, result(vec![("ok", s(true)), ("stdout", s(i as i64))]), &now);
        }
        ids.push(id);
    }
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    o.registry("evict.registry", &r, &id_refs, &[SID, SID_B, "old:COM0"]);
    for id in ["line1", "fg1", "can_run", "empty_ts", "ev000", "ev001", "ev519"] {
        o.rec(&format!("{id}.after_evict"), &r, id);
    }

    o.lines
}

const GOLDEN: &str = include_str!("v053_mem_command_record.golden");

/// M3：每一種狀態與模式的命令紀錄輸出與修正前逐位元組相同。
#[test]
fn m3_record_outputs_match_pre_change_golden() {
    let lines = scenarios();
    let text = lines.join("\n") + "\n";
    if let Some(path) = std::env::var_os("SW_V053_M3_WRITE_GOLDEN") {
        std::fs::write(path, &text).unwrap();
        panic!("已寫出 golden；移除 SW_V053_M3_WRITE_GOLDEN 後重跑才算比對過");
    }
    let golden: Vec<&str> = GOLDEN.lines().collect();
    for (i, (got, want)) in lines.iter().zip(golden.iter()).enumerate() {
        assert_eq!(got, want, "第 {} 行不同", i + 1);
    }
    assert_eq!(lines.len(), golden.len(), "行數不同");
}

/// M3：保留中的歷史紀錄每筆平均存活配置 ≤1 KiB（修正前每筆是 22 欄通用字典，約 4.4 KB）。
/// 量法：本執行緒淨增的存活 bytes，涵蓋登錄表本身（含 IndexMap 成長後的容量）、紀錄與其字串；
/// 1,000 筆一般命令（admit → running → done，stdout 6 bytes）後保留 `CMD_HISTORY_MAX` 筆。
#[test]
fn m3_history_record_memory_per_record() {
    let r = CommandRegistry::new();
    let before = live();
    for i in 0..1000usize {
        let id = format!("cmd-{i:08x}");
        let now = t(i);
        let admitted = r.admit(req("echo hello"), true, id.clone(), &now).ok().unwrap();
        drop(admitted);
        r.mark_running(&id, &now);
        let mut res = PyDict::new();
        res.insert("ok", PyValue::from(true));
        res.insert("stdout", PyValue::from("hello\n"));
        res.insert("partial", PyValue::from(false));
        r.complete(&id, CmdOutcome::Result(res), &now);
    }
    let net = live() - before;
    assert_eq!(r.len(), CMD_HISTORY_MAX);
    let per = net / CMD_HISTORY_MAX as isize;
    eprintln!("M3：保留 {} 筆，存活 {net} bytes，每筆 {per} bytes", r.len());
    assert!(per <= 1024, "每筆命令紀錄存活 {per} bytes，超過 1 KiB");
}
