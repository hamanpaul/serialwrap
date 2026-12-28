//! 計畫 C2（裁決 v053「正規表示式只編譯一次」第 1～3 點）的計數證據。
//!
//! 以 sw-proto 編譯入口的計數器（`pyre::compile_stats`，只在 `test-fakes` 建置存在）量「整個量測窗口內所有 pattern 的
//! 編譯增量」，不只看已知的 pattern，才抓得到沒找到的編譯點。裁決第 1 點允許的編譯：固定樣式行程內一次、profile 樣式隨
//! template 一次、`--completion-regex` 每筆命令一次；第 2 點：一筆命令從 submit 到完成、開機靜默期每塊 RX，除此之外
//! 重新編譯 0 次。登入流程的 ready nonce 是每次 probe 才產生的動態樣式，不屬於第 1 點的三類，每次 probe 恰一次。
//!
//! 全部經真 `Service::rpc` 與真 `SessionManager` actor。計數器是行程全域，本檔測試以 [`SERIAL`] 依序執行，且每個測試
//! 在量測前等到 session 穩定、量測後才收掉 rig。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use support::{
    rx_baseline, wait_reply_published, wait_until, RigSpec, ServiceRig, BY_ID_A, REAL_A,
};
use sw_core::file_transfer::templates;
use sw_core::uart_bridge::RxShared;
use sw_pal::fakes::FakeDevice;
use sw_pal::traits::DeviceInfo;
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};
use sw_proto::pyre::compile_stats::{self, CompileCounts};

/// 本檔的測試依序執行：計數器是行程全域。
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|error| error.into_inner())
}

const PROMPT: &str = "root@t:/# ";
const PROMPT_RE: &str = "(?m)^root@t:.*# ";

fn j(d: &PyDict) -> String {
    dumps(&PyValue::Dict(d.clone()), &RPC_WIRE)
}

fn text(d: &PyDict, k: &str) -> String {
    d.get(k).and_then(PyValue::as_str).unwrap_or("").to_string()
}

fn record(r: &ServiceRig, id: &str) -> PyDict {
    match r
        .call("command.get", &format!(r#"{{"cmd_id":"{id}"}}"#))
        .get("command")
    {
        Some(PyValue::Dict(d)) => d.clone(),
        other => panic!("command.get {id}：{other:?}"),
    }
}

fn done(r: &ServiceRig, id: &str) -> bool {
    !matches!(record(r, id).get("done_at"), None | Some(PyValue::Null))
}

/// 送出命令並等到結案，回命令紀錄。
fn run(r: &ServiceRig, params: &str) -> PyDict {
    let submitted = r.call("command.submit", params);
    assert_eq!(
        submitted.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&submitted)
    );
    let id = text(&submitted, "cmd_id");
    wait_until("命令結案", || done(r, &id));
    record(r, &id)
}

/// 板子：`echo <word>` → 回顯＋輸出＋prompt。
fn install_echo(dev: &FakeDevice, prompt: &'static str) {
    dev.on_tx_match(
        r"^echo c2\w+$",
        Box::new(move |line: &[u8]| {
            let line = String::from_utf8_lossy(line).trim_end().to_string();
            let word = line.trim_start_matches("echo ").to_string();
            format!("{line}\r\n{word}\r\n{prompt}").into_bytes()
        }),
    );
}

/// 板子：`echo c2mark<n>` → 回顯＋`C2_DONE_<n>`＋prompt（帶 completion regex 的命令用）。
fn install_mark(dev: &FakeDevice) {
    dev.on_tx_match(
        r"^echo c2mark\d+$",
        Box::new(|line: &[u8]| {
            let line = String::from_utf8_lossy(line).trim_end().to_string();
            let n = line.trim_start_matches("echo c2mark").to_string();
            format!("{line}\r\nC2_DONE_{n}\r\n{PROMPT}").into_bytes()
        }),
    );
}

fn current_rx(r: &ServiceRig, com: &str) -> Arc<RxShared> {
    let sid = r.mgr.resolve(com).expect("session 已建立");
    let (rx, _data, _probe, _epoch) = r.mgr.actor_snapshot_for_test(&sid).expect("session 有 actor");
    rx
}

fn quiet_remaining(r: &ServiceRig) -> PyValue {
    r.session("COM0")
        .and_then(|s| s.get("boot_quiet_remaining_s").cloned())
        .unwrap_or(PyValue::Null)
}

/// RX 送進板子並等 reader 發布。
fn push_rx(r: &ServiceRig, dev: &FakeDevice, bytes: &[u8]) {
    let rx = current_rx(r, "COM0");
    let base = rx_baseline(&rx);
    dev.push_rx(bytes);
    wait_reply_published(&rx, &base, bytes, "RX 發布");
}

/// ready probe 的 nonce（8 個十六進位字元）或包含它的樣式：每次 probe 才產生，不屬於裁決第 1 點的三類。
fn is_ready_nonce(pattern: &str) -> bool {
    let hex = |s: &str| s.len() == 8 && s.chars().all(|c| c.is_ascii_hexdigit());
    hex(pattern)
        || pattern
            .split("__READY__")
            .nth(1)
            .is_some_and(|rest| hex(&rest.chars().take(8).collect::<String>()))
}

fn shown(delta: &CompileCounts) -> String {
    delta
        .iter()
        .map(|((entry, pattern), n)| format!("{entry} {pattern:?} ×{n}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_no_compile(delta: &CompileCounts, what: &str) {
    assert!(
        delta.is_empty(),
        "{what}：除裁決第 1 點之外不得重新編譯，實際增量：\n{}",
        shown(delta)
    );
}

/// 只允許 ready nonce，且每個 nonce 恰一次。
fn assert_only_nonces(delta: &CompileCounts, what: &str) {
    assert!(
        delta
            .iter()
            .all(|((_, pattern), n)| *n == 1 && is_ready_nonce(pattern)),
        "{what}：只允許每次 probe 的 ready nonce 各一次，實際增量：\n{}",
        shown(delta)
    );
}

fn device(by_id: &str, real: &str) -> (String, DeviceInfo) {
    (
        by_id.to_string(),
        DeviceInfo {
            usb: None,
            by_id: by_id.to_string(),
            real_path: real.to_string(),
            aliases: Vec::new(),
        },
    )
}

/// 固定樣式（行程內一次）先在本 binary 內初始化：跑一筆 line 命令。
fn warm_up(r: &ServiceRig) {
    let rec = run(
        r,
        r#"{"selector":"COM0","cmd":"echo c2warm","source":"agent:c2","mode":"line","timeout_s":5}"#,
    );
    assert_eq!(text(&rec, "stdout"), "c2warm", "{}", j(&rec));
}

// ───────────────────────────── 命令 ─────────────────────────────

/// 第 2 點：一筆 line 命令從 submit 到完成，重新編譯 0 次。
#[test]
fn c2_line_command_compiles_nothing() {
    let _serial = serial();
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    install_echo(&dev, PROMPT);
    warm_up(&r);
    let before = compile_stats::snapshot();
    let rec = run(
        &r,
        r#"{"selector":"COM0","cmd":"echo c2line","source":"agent:c2","mode":"line","timeout_s":5}"#,
    );
    let delta = compile_stats::since(&before);
    assert_eq!(text(&rec, "status"), "done", "{}", j(&rec));
    assert_eq!(text(&rec, "stdout"), "c2line", "{}", j(&rec));
    assert_no_compile(&delta, "line 命令");
}

/// 第 2 點：一筆 background 命令從 submit 到完成，重新編譯 0 次。
#[test]
fn c2_background_command_compiles_nothing() {
    let _serial = serial();
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    install_echo(&dev, PROMPT);
    warm_up(&r);
    let before = compile_stats::snapshot();
    let rec = run(
        &r,
        r#"{"selector":"COM0","cmd":"echo c2bg","source":"agent:c2","mode":"background","timeout_s":5}"#,
    );
    let delta = compile_stats::since(&before);
    assert_eq!(text(&rec, "status"), "done", "{}", j(&rec));
    assert_eq!(text(&rec, "execution_mode"), "background", "{}", j(&rec));
    assert_no_compile(&delta, "background 命令");
}

/// 第 1 點：`--completion-regex` 每筆命令恰編一次（RPC 驗證、admission、執行期驗證與等待共用）；兩筆同樣式的命令各一次。
#[test]
fn c2_completion_regex_compiled_once_per_command() {
    let _serial = serial();
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    install_echo(&dev, PROMPT);
    install_mark(&dev);
    warm_up(&r);
    let pattern = r"(?m)^C2_DONE_\d+\r?$";
    let params = |n: u32| {
        format!(
            r#"{{"selector":"COM0","cmd":"echo c2mark{n}","source":"agent:c2","mode":"line","timeout_s":5,"completion_regex":{}}}"#,
            dumps(&PyValue::from(pattern), &RPC_WIRE)
        )
    };
    let before = compile_stats::snapshot();
    let rec = run(&r, &params(1));
    let delta = compile_stats::since(&before);
    assert_eq!(text(&rec, "status"), "done", "{}", j(&rec));
    assert_eq!(text(&rec, "completion_regex"), pattern, "命令紀錄的 completion_regex 原文不變");
    assert_eq!(
        delta,
        CompileCounts::from([((compile_stats::COMPILE, pattern.to_string()), 1)]),
        "一筆帶 completion regex 的命令：該樣式恰一次，其餘 0；實際：\n{}",
        shown(&delta)
    );
    let before = compile_stats::snapshot();
    run(&r, &params(2));
    run(&r, &params(3));
    let delta = compile_stats::since(&before);
    assert_eq!(
        delta,
        CompileCounts::from([((compile_stats::COMPILE, pattern.to_string()), 2)]),
        "兩筆命令各編一次；實際：\n{}",
        shown(&delta)
    );
}

/// 第 3 點：無效的 completion regex 仍在 RPC 回 `INVALID_COMPLETION_REGEX`、零 TX；空字串、能比對空字串者同樣拒絕。
#[test]
fn c2_invalid_completion_regex_errors_unchanged() {
    let _serial = serial();
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    for bad in ["(", "", "a*", "(?a)(?u)x"] {
        let mark = dev.tx_len();
        let reply = r.call(
            "command.submit",
            &format!(
                r#"{{"selector":"COM0","cmd":"echo x","completion_regex":{}}}"#,
                dumps(&PyValue::from(bad), &RPC_WIRE)
            ),
        );
        assert_eq!(text(&reply, "error_code"), "INVALID_COMPLETION_REGEX", "{bad:?}：{}", j(&reply));
        assert_eq!(reply.get("ok"), Some(&PyValue::Bool(false)), "{bad:?}");
        assert!(dev.tx_since(mark).is_empty(), "{bad:?}：零 TX");
    }
}

// ───────────────────────────── 檔案傳輸 ─────────────────────────────

/// 第 1 點：檔案傳輸等的是 profile 的 prompt，用 template 已編好的那一份，每次傳輸重新編譯 0 次；內容照舊正確。
#[test]
fn c2_file_transfer_reuses_profile_prompt() {
    const BODY: &[u8] = b"c2 transfer";
    let _serial = serial();
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    install_echo(&dev, PROMPT);
    warm_up(&r);
    dev.on_tx_match(
        "SW_XFER_",
        Box::new(|line: &[u8]| {
            let cmd = String::from_utf8_lossy(line).trim_end().to_string();
            let output = if cmd == templates::with_status(&templates::encoder_probe_command()) {
                templates::ENCODER_B64_SENTINEL.to_string()
            } else if let Some((_, args)) = cmd.split_once(" printf 'SW_%s=%s=%s\\n%s\\n' ") {
                let [open, close] = templates::checksum_marks(args.split(' ').next().expect("標記的參數"));
                format!("{open}{}{close}\r\n{}", templates::md5_hex(BODY), templates::MD5_SENTINEL)
            } else {
                let body = templates::b64encode(BODY);
                format!("{}\r\n{body}\r\n{}", templates::SENTINEL_BEGIN, templates::SENTINEL_END)
            };
            format!("{output}\r\n{PROMPT}").into_bytes()
        }),
    );
    // 明確指定暫存的 `local_path`：省略時會寫到目前目錄（工作樹）。
    let dir = tempfile::tempdir().expect("暫存目錄");
    let local = dir.path().join("c2.bin");
    let params = format!(
        r#"{{"selector":"COM0","remote_path":"/tmp/c2.bin","local_path":{},"source":"agent:c2"}}"#,
        dumps(&PyValue::from(local.to_string_lossy().into_owned()), &RPC_WIRE)
    );
    let pull = || {
        let reply = r.call("file.pull", &params);
        assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&reply));
        assert_eq!(reply.get("bytes"), Some(&PyValue::from(11)), "{}", j(&reply));
        assert_eq!(std::fs::read(&local).expect("讀取拉回的檔案"), BODY);
    };
    // 第一次傳輸初始化檔案傳輸的固定樣式（行程內一次）。
    pull();
    let before = compile_stats::snapshot();
    pull();
    let delta = compile_stats::since(&before);
    assert_no_compile(&delta, "檔案傳輸");
}

// ───────────────────────────── 登入 ─────────────────────────────

/// 登入流程：profile 樣式（prompt、bootloader、open-ended 版本）重新編譯 0 次；只有每次 probe 的 ready nonce 各一次。
#[test]
fn c2_login_flow_compiles_only_ready_nonce() {
    let _serial = serial();
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    install_echo(&dev, PROMPT);
    warm_up(&r);
    let before = compile_stats::snapshot();
    // 裝置短暫移除再插回：同一個 session 重新開埠、重新登入（ready probe）。
    r.mgr.update_devices(&[]);
    r.wait_state("COM0", "DETACHED");
    // 重新登入的空行 probe 要有 prompt 回應（rig 原本的 `\n` 應答只觸發一次）。
    dev.on_tx_match("^$", Box::new(|_line: &[u8]| PROMPT.as_bytes().to_vec()));
    r.mgr.update_devices(&[device(BY_ID_A, REAL_A)]);
    r.wait_state("COM0", "READY");
    r.settle();
    let delta = compile_stats::since(&before);
    assert_only_nonces(&delta, "重新登入");
    let rec = run(
        &r,
        r#"{"selector":"COM0","cmd":"echo c2after","source":"agent:c2","mode":"line","timeout_s":5}"#,
    );
    assert_eq!(text(&rec, "stdout"), "c2after", "{}", j(&rec));
}

// ───────────────────────────── 開機靜默期 ─────────────────────────────

fn quiet_yaml(extra: &str) -> String {
    format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '{PROMPT_RE}'\n    timeout_s: 2.0\n{extra}targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
    )
}

fn quiet_rig(extra: &str) -> (ServiceRig, FakeDevice) {
    let r = ServiceRig::build(RigSpec {
        yaml: quiet_yaml(extra),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".into()],
    });
    r.settle();
    let dev = r.device(REAL_A).clone();
    (r, dev)
}

/// 開機 banner 讓 quiet 生效，等 session 顯示剩餘秒數。
fn arm_quiet(r: &ServiceRig, dev: &FakeDevice) {
    push_rx(r, dev, b"\r\nU-Boot 2021.04 (c2)\r\n");
    wait_until("boot quiet 生效", || quiet_remaining(r) != PyValue::Null);
}

/// 100 塊不命中任何樣式的 RX。
fn push_noise(r: &ServiceRig, dev: &FakeDevice) {
    for n in 0..100 {
        push_rx(r, dev, format!("c2 noise line {n:03}\r\n").as_bytes());
    }
}

/// 第 2 點：開機靜默期 100 塊 RX（login／prompt／boot_done／bootloader 樣式逐塊比對）重新編譯 0 次；命中
/// `boot_done_regex` 照舊解除 quiet。
#[test]
fn c2_boot_quiet_rx_chunks_compile_nothing() {
    let _serial = serial();
    let (r, dev) = quiet_rig(
        "    boot_done_regex: 'C2-BOOT-DONE'\n    bootloader_prompts: ['^=> $', '^C2LOADER> $']\n",
    );
    arm_quiet(&r, &dev);
    let before = compile_stats::snapshot();
    push_noise(&r, &dev);
    assert_ne!(quiet_remaining(&r), PyValue::Null, "100 塊雜訊後 quiet 仍生效");
    push_rx(&r, &dev, b"C2-BOOT-DONE\r\n");
    wait_until("boot_done_regex 解除 quiet", || quiet_remaining(&r) == PyValue::Null);
    let delta = compile_stats::since(&before);
    // quiet 解除後的 READY 再確認 probe 只會帶 ready nonce。
    assert_only_nonces(&delta, "開機靜默期 100 塊 RX");
}

/// 第 2、3 點：profile 帶無效的 `boot_done_regex` 與 bootloader prompt 時，錯誤也只編一次（不得每塊 RX 重試）；
/// 無效樣式照舊略過，有效的 prompt 照舊解除 quiet。
#[test]
fn c2_boot_quiet_invalid_patterns_not_retried_per_chunk() {
    let _serial = serial();
    let (r, dev) = quiet_rig("    boot_done_regex: '(c2'\n    bootloader_prompts: ['[c2']\n");
    arm_quiet(&r, &dev);
    let before = compile_stats::snapshot();
    push_noise(&r, &dev);
    push_rx(&r, &dev, b"(c2 [c2\r\n");
    assert_ne!(quiet_remaining(&r), PyValue::Null, "無效樣式照舊略過，不解除 quiet");
    push_rx(&r, &dev, PROMPT.as_bytes());
    wait_until("prompt 解除 quiet", || quiet_remaining(&r) == PyValue::Null);
    let delta = compile_stats::since(&before);
    assert_only_nonces(&delta, "無效樣式的 100 塊 RX");
}

// ───────────────────────────── template 建立 ─────────────────────────────

/// 第 1 點：target 覆寫 `prompt_regex` 時，合併後的 template 與 `profiles:` 的 template 內容不同，manager 的模板清單
/// 不會持有它；從載入到第一次 READY，它的 prompt 仍只編一次。覆寫後的樣式照舊用於登入與命令。
#[test]
fn c2_target_override_prompt_compiled_once_until_ready() {
    let _serial = serial();
    const TARGET_RE: &str = "(?m)^root@t:/# ";
    let before = compile_stats::snapshot();
    let r = ServiceRig::build(RigSpec {
        yaml: format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^C2BASE> '\n    timeout_s: 2.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}, prompt_regex: '{TARGET_RE}'}}\n"
        ),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".into()],
    });
    r.settle();
    let delta = compile_stats::since(&before);
    assert_eq!(
        delta.get(&(compile_stats::COMPILE, TARGET_RE.to_string())),
        Some(&1),
        "target 覆寫的 prompt 應只編一次；實際增量：\n{}",
        shown(&delta)
    );
    let dev = r.device(REAL_A).clone();
    install_echo(&dev, PROMPT);
    warm_up(&r);
}

// ───────────────────────────── template 變更 ─────────────────────────────

const PIN_YAML: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n  u:\n    platform: shell\n    prompt_regex: '(?m)^C2U> '\n    timeout_s: 2.0\n";
const U_PROMPT: &str = "C2U> ";

/// 板子改用 template `u` 的 prompt：`\n` 一律回 `C2U> `；ready nonce 與 echo 也以 `C2U> ` 結尾。
fn install_u_replies(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_line: &[u8]| U_PROMPT.as_bytes().to_vec()));
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token: String = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect();
            format!("__READY__{token}\r\n{U_PROMPT}").into_bytes()
        }),
    );
    install_echo(dev, U_PROMPT);
}

/// 動態偵測與登入都在 FakeClock 上等待（偵測 probe 睡 3 秒）：每次檢查推進 50 ms，等到 COM0 以 `profile` READY。
fn wait_profile_ready(r: &ServiceRig, profile: &str) {
    wait_until(&format!("COM0 以 template {profile} READY"), || {
        r.clock.advance(Duration::from_millis(50));
        r.session("COM0")
            .is_some_and(|s| text(&s, "profile") == profile && text(&s, "state") == "READY")
    });
}

/// 第 3 點：pin 換 template 後，命令、登入與 quiet 都用新 template 的樣式（板子只回新 prompt，舊 prompt 不再出現）；
/// 換過程中任何樣式都不得重複編譯。
#[test]
fn c2_pin_switch_uses_new_template_patterns() {
    let _serial = serial();
    let r = ServiceRig::build(RigSpec {
        yaml: PIN_YAML.to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 0,
        allowlist: None,
        wait_ready: Vec::new(),
    });
    let dev = r.device(REAL_A).clone();
    // 動態偵測：板子回 template `t` 的 prompt。受控時鐘下 DeviceWatcher 不自行輪詢，以裝置事件入口讓 session 出現。
    dev.on_tx_match("^$", Box::new(|_line: &[u8]| PROMPT.as_bytes().to_vec()));
    install_echo(&dev, PROMPT);
    r.mgr.update_devices(&[device(BY_ID_A, REAL_A)]);
    wait_profile_ready(&r, "t");
    r.settle();
    warm_up(&r);

    let before = compile_stats::snapshot();
    r.mgr.update_devices(&[]);
    r.wait_state("COM0", "DETACHED");
    let pinned = r.call("session.pin", r#"{"selector":"COM0","profile":"u"}"#);
    assert_eq!(pinned.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&pinned));
    install_u_replies(&dev);
    r.mgr.update_devices(&[device(BY_ID_A, REAL_A)]);
    wait_profile_ready(&r, "u");
    r.settle();
    let rec = run(
        &r,
        r#"{"selector":"COM0","cmd":"echo c2pinned","source":"agent:c2","mode":"line","timeout_s":5}"#,
    );
    let delta = compile_stats::since(&before);
    assert_eq!(text(&rec, "status"), "done", "{}", j(&rec));
    assert_eq!(text(&rec, "stdout"), "c2pinned", "新 template 的 prompt 截斷輸出：{}", j(&rec));
    assert!(
        delta.values().all(|n| *n == 1),
        "換 template 的過程中任何樣式都不得重複編譯：\n{}",
        shown(&delta)
    );
    assert!(
        delta
            .keys()
            .all(|(_, pattern)| is_ready_nonce(pattern) || pattern.contains("C2U")),
        "只允許新 template 的樣式與 ready nonce：\n{}",
        shown(&delta)
    );
    // 新 template 的 quiet 判定：banner 之後 `C2U> ` 解除 quiet（舊 template 的 prompt 不會出現）。
    arm_quiet(&r, &dev);
    push_rx(&r, &dev, U_PROMPT.as_bytes());
    wait_until("新 prompt 解除 quiet", || quiet_remaining(&r) == PyValue::Null);
}
