//! issue 326（BC-37）U7 改版：停在 bootloader 的鎖定（rulings v053「U7 改版」L1～L10，情況表 T1～T17）。
//!
//! 前置（T16 除外）：首次 attach 停在 bootloader，已收斂為 `ATTACHED`＋`BOOTLOADER_STUCK`（L1 鎖定本連線）。之後依各列
//! 注入 RX、推進假時鐘。「零 TX」以假板實際收到的位元組（`FakeDevice::tx_since`）核對，不以 WAL 或 log 推定；推進 260 秒
//! 後 daemon 不得主動送出任何位元組（L2）。agent lease 的位元組照送（L6）。
//!
//! 一律使用 FakeClock 只由測試推進的 ActorRig；只等明確事件（reader 已發布、actor 的 data lane 屏障、state、last_error），
//! 實時上限只當安全網。`last_error` 的每一次變更由 SessionCore 的觀察者記下（T15：鎖定期間不得變動）。
#![cfg(feature = "test-fakes")]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::*;
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::session_core::SessionRequest;
use sw_pal::fakes::serial::FakeDevice;
use sw_proto::pyjson::{PyDict, PyValue};

const STUCK: &str = "BOOTLOADER_STUCK";

/// 出貨 brcm-template 的 prompt_regex（寬鬆，會命中 `\t #`、`# `、`=> `）、login_regex 與 post_login_cmd。
const BRCM: &str = "profiles:\n  b:\n    platform: bcm\n    prompt_regex: '(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$'\n    login_regex: '(?mi)login:\\s*$'\n    post_login_cmd: sh\n    ready_probe: 'echo __READY__${nonce}'\n    bootloader_prompts: ['^CFE> $', '^=> $', '^U-Boot> $', '^BCM\\d+>> $']\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";

/// 同 [`BRCM`] 再加帳密（T9 的 `login:` 格：解除後登入到 READY）。
const BRCM_CRED: &str = "profiles:\n  b:\n    platform: bcm\n    prompt_regex: '(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$'\n    login_regex: '(?mi)login:\\s*$'\n    password_regex: '(?mi)password:\\s*$'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    post_login_cmd: sh\n    ready_probe: 'echo __READY__${nonce}'\n    bootloader_prompts: ['^CFE> $', '^=> $', '^U-Boot> $', '^BCM\\d+>> $']\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";

/// 出貨 prpl-template 的 prompt、login、boot_done 與 bootloader 清單；沒有帳密。
const PRPL: &str = "profiles:\n  p:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    login_regex: '(?mi)^login:\\s*$'\n    password_regex: '(?mi)^password:\\s*$'\n    ready_probe: 'echo __READY__${nonce}'\n    bootloader_prompts: ['^=> $', '^U-Boot> $', '^CFE> $']\n    boot_done_regex: 'Please press Enter to activate this console'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: p, act_no: 1, alias: p+1, device_by_id: /s/by-id/usb-A}\n";

const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\n";

/// 「零 TX」的觀察長度（情況表：推進 260 秒）。
const ZERO_TX_S: u64 = 260;

fn marker(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let token: String = text
        .split("__READY__")
        .nth(1)
        .unwrap_or("")
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    format!("__READY__{token}")
}

/// 假 U-Boot（`=> `）：空 Enter 回 `=> `；`sh` 是未知命令；`echo` 真的執行。
fn uboot(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\n=> ".to_vec()));
    dev.on_tx_match(
        "^sh$",
        Box::new(|_| b"sh\r\nUnknown command 'sh' - try 'help'\r\n=> ".to_vec()),
    );
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let echo = String::from_utf8_lossy(line).trim_end().to_string();
            format!("{echo}\r\n{}\r\n=> ", marker(line)).into_bytes()
        }),
    );
}

/// 假 U-Boot（`U-Boot> `）：空 Enter 回 `U-Boot> `（本身含開機 banner 字樣 `U-Boot`）。
fn uboot_upper(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\nU-Boot> ".to_vec()));
}

/// 正常 shell（prompt `# `）。
fn shell(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\n# ".to_vec()));
    dev.on_tx_match("^sh$", Box::new(|_| b"sh\r\n# ".to_vec()));
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let echo = String::from_utf8_lossy(line).trim_end().to_string();
            format!("{echo}\r\n{}\r\n# ", marker(line)).into_bytes()
        }),
    );
}

/// 開機到 getty 的板子：空 Enter 回 `login:`、帳號回 `Password:`、密碼後進 shell。
fn login_shell(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\n(none) login: ".to_vec()));
    dev.on_tx_match("^sh$", Box::new(|_| b"sh\r\n# ".to_vec()));
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let echo = String::from_utf8_lossy(line).trim_end().to_string();
            format!("{echo}\r\n{}\r\n# ", marker(line)).into_bytes()
        }),
    );
    dev.on_tx_match("^root$", Box::new(|_| b"root\r\nPassword: ".to_vec()));
    dev.on_tx_match("^s3cret$", Box::new(|_| b"\r\n# ".to_vec()));
}

/// prpl 出貨 prompt 的正常 shell（`root@prplOS:~# `）。
fn prpl_shell(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\nroot@prplOS:~# ".to_vec()));
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let echo = String::from_utf8_lossy(line).trim_end().to_string();
            format!("{echo}\r\n{}\r\nroot@prplOS:~# ", marker(line)).into_bytes()
        }),
    );
}

fn s(d: &PyDict, key: &str) -> Option<String> {
    d.get(key).and_then(PyValue::as_str).map(str::to_string)
}

/// 已停在 bootloader（BOOTLOADER_STUCK）的測試台。
struct Stuck {
    h: ActorRig,
    /// SessionCore 記下的每一次 `last_error` 變更（只記非 null 的新值）。
    errors: Arc<Mutex<Vec<String>>>,
    /// 前置完成時 `errors` 的長度：之後的變更即鎖定期間的變更。
    mark: usize,
    /// 前置完成時假板已收到的位元組數：之後收到的即 daemon（或 agent lease）送出的位元組。
    tx0: usize,
    pattern: &'static str,
}

/// 建立掛有 `last_error` 觀察者的測試台（時鐘從 1 s 起跑：`last_rx_mono == 0` 表示從未收過 RX）。
fn observed_rig(profile: &str) -> (ActorRig, Arc<Mutex<Vec<String>>>) {
    let errors = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&errors);
    let h = ActorRig::new_with_controlled_clock_and(profile, move |core| {
        core.set_last_error_observer(Box::new(move |v: &str| {
            sink.lock().unwrap().push(v.to_string())
        }));
    });
    h.advance(Duration::from_secs(1));
    (h, errors)
}

impl Stuck {
    /// 首次 attach 時板子回 bootloader prompt → `BOOTLOADER_STUCK`（前置）。
    fn new(profile: &str, board: fn(&FakeDevice), pattern: &'static str) -> Stuck {
        let (h, errors) = observed_rig(profile);
        if profile.contains("SW_T_U") {
            h.set_env("SW_T_U", "root");
            h.set_env("SW_T_P", "s3cret");
        }
        board(&h.dev);
        let h = h.attach();
        h.wait_for("首次 probe 已送出", |h| h.dev.tx_len() > 0);
        // prompt_regex 不命中 bootloader prompt 的 profile（prpl 遇 `=> `）要等到 probe 逾時才收斂。
        for _ in 0..10 {
            processed(&h);
            if s(&h.get_state(), "state").as_deref() != Some("ATTACHING") {
                break;
            }
            h.advance(Duration::from_secs(1));
        }
        let mark = errors.lock().unwrap().len();
        let stuck = Stuck {
            mark,
            tx0: h.dev.tx_len(),
            h,
            errors,
            pattern,
        };
        stuck.assert_stuck("前置：首次 attach 停在 bootloader");
        stuck
    }

    /// 注入一塊 RX，等 reader 發布、actor 處理完這塊（data lane 屏障）。
    fn inject(&self, bytes: &[u8]) {
        self.h.inject_rx_reader_processed(bytes);
        self.processed();
    }

    /// 等 actor 處理完目前已排入 data lane 的 RX（測試決定性：先靜止，再以 data lane 屏障固定順序）。
    fn processed(&self) {
        processed(&self.h);
    }

    fn state(&self) -> PyDict {
        self.h.get_state()
    }

    /// 前置之後假板收到的位元組。
    fn sent(&self) -> String {
        String::from_utf8_lossy(&self.h.dev.tx_since(self.tx0)).into_owned()
    }

    /// 前置之後 `last_error` 的變更。
    fn changes(&self) -> Vec<String> {
        self.errors.lock().unwrap()[self.mark..].to_vec()
    }

    fn assert_stuck(&self, entry: &str) {
        let d = self.state();
        assert_eq!(
            s(&d, "state").as_deref(),
            Some("ATTACHED"),
            "{entry}：{d:?}"
        );
        assert_eq!(
            s(&d, "last_error").as_deref(),
            Some(STUCK),
            "{entry}：{d:?}"
        );
        assert_eq!(
            s(&d, "last_error_detail").as_deref(),
            Some(format!("matched_prompt={}", self.pattern).as_str()),
            "{entry}：{d:?}"
        );
    }

    /// 推進 [`ZERO_TX_S`] 秒：daemon 零 TX、仍是 BOOTLOADER_STUCK、`last_error` 從未變動（T15）。
    fn assert_zero_tx_locked(&self, entry: &str) {
        self.h.advance(Duration::from_secs(ZERO_TX_S));
        assert_eq!(
            self.sent(),
            "",
            "{entry}：鎖定期間 daemon 不得送出任何位元組（L2）"
        );
        self.assert_stuck(entry);
        assert_eq!(
            self.changes(),
            Vec::<String>::new(),
            "{entry}：鎖定期間 last_error 不得變動（L2、T15）"
        );
    }

    /// 解除之後推進到 READY（安全網 60 s）。
    fn advance_until_ready(&self, entry: &str) {
        for _ in 0..60 {
            if s(&self.state(), "state").as_deref() == Some("READY") {
                break;
            }
            self.h.advance(Duration::from_secs(1));
        }
        let d = self.state();
        assert_eq!(s(&d, "state").as_deref(), Some("READY"), "{entry}：{d:?}");
        assert_eq!(d.get("last_error"), Some(&PyValue::Null), "{entry}：{d:?}");
    }
}

fn processed(h: &ActorRig) {
    h.settle("RX 已交給 actor");
    let (reply, ack) = crossbeam_channel::bounded(1);
    h.data_sender()
        .send(DataEvent::TestBarrier { reply })
        .expect("排入 data lane 屏障");
    h.recv_progress(&ack)
        .expect("data lane 屏障之前的 RX 已處理");
}

fn brcm_stuck() -> Stuck {
    Stuck::new(BRCM, uboot, "^=> $")
}

fn prpl_stuck() -> Stuck {
    Stuck::new(PRPL, uboot_upper, "^U-Boot> $")
}

/// 逐格執行並收集失敗的格：每格各自建立測試台，一格失敗不影響其他格；最後一次列出全部失敗的格。
fn each_cell<C>(cells: impl IntoIterator<Item = (String, C)>, check: impl Fn(&str, C)) {
    let mut failed = Vec::new();
    let mut total = 0usize;
    for (name, cell) in cells {
        total += 1;
        let run = std::panic::AssertUnwindSafe(|| check(&name, cell));
        match std::panic::catch_unwind(run) {
            Ok(()) => println!("[綠] {name}"),
            Err(_) => {
                println!("[紅] {name}");
                failed.push(name);
            }
        }
    }
    assert!(total > 0, "情況表不得為空");
    assert!(
        failed.is_empty(),
        "{} / {total} 格紅：{failed:?}",
        failed.len()
    );
}

// ---------------------------------------------------------------------------
// T1～T6：板子仍在 bootloader 的各種輸出都不解除，零 TX（另由 T15 逐一核對 last_error 從未變動）。

/// T1：prompt 重畫（`U-Boot> ` 本身含 banner 字樣），再收到打到一半、沒有換行的 `nand erase.chip`。
fn t1(st: &Stuck) {
    st.inject(b"\r\nU-Boot> ");
    st.h.advance(Duration::from_secs(1));
    st.inject(b"nand erase.chip");
}

/// T2：prompt 重畫，再收到已執行、尚未回 prompt 的 `sf erase 0 +0x2000000`。
fn t2(st: &Stuck) {
    st.inject(b"\r\nU-Boot> ");
    st.h.advance(Duration::from_secs(1));
    st.inject(b"sf erase 0 +0x2000000\r\n");
}

/// T3：agent 以 `--allow-attached` 開 lease 送 `printenv ver`（輸出含 `U-Boot`），重開 lease 送 `sf erase …`（板子只回顯）。
/// 回傳 agent 送出的位元組。
///
/// issue 325（BC-38 R10）起，ATTACHED 的救援 lease 不因 bootloader 自己的輸出（含 `U-Boot` 字樣的命令輸出）而被 DF-20
/// 撤銷：原本靠 DF-20 讓第一個 lease 失效後再開第二個，改為每輪結束時由 agent 明確 close，並斷言 `printenv ver` 的輸出
/// 之後 lease 仍有效（規則改變結果；T3 的「agent 的位元組照送，其餘零 TX」不變）。
fn t3(st: &Stuck) -> String {
    st.h.dev.on_tx_match(
        "^printenv ver$",
        Box::new(|_| {
            b"printenv ver\r\nver=U-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\nU-Boot> "
                .to_vec()
        }),
    );
    st.h.dev.on_tx_match(
        "^sf erase",
        Box::new(|line: &[u8]| {
            let echo = String::from_utf8_lossy(line).trim_end().to_string();
            format!("{echo}\r\n").into_bytes()
        }),
    );
    let first = "printenv ver\n";
    let second = "sf erase 0 +0x2000000\n";
    for (round, data) in [first, second].into_iter().enumerate() {
        let open = st.h.request(open_req("agent:rescue", 30.0, "", true));
        assert_eq!(
            open.get("ok"),
            Some(&PyValue::Bool(true)),
            "第 {round} 個 lease：{open:?}"
        );
        let id = s(&open, "interactive_id").expect("interactive_id");
        let before = st.h.dev.tx_len();
        let sent = st.h.request(send_req(&id, data, "plain"));
        assert_eq!(
            sent.get("ok"),
            Some(&PyValue::Bool(true)),
            "L6：agent 的位元組照送：{sent:?}"
        );
        st.h.wait_for("agent 的位元組已到假板", |h| {
            h.dev.tx_len() >= before + data.len()
        });
        let echo = data.trim_end();
        st.h.wait_for("假板的回應已進視窗", |h| {
            h.rx.snapshot_from(0).text.contains(echo)
        });
        st.processed();
        st.h.advance(Duration::from_secs(1));
        let status = st.h.request(status_req(&id, 64));
        assert_eq!(
            status.get("ok"),
            Some(&PyValue::Bool(true)),
            "BC-38 R10：bootloader 自己的輸出不撤銷救援 lease（第 {round} 個）：{status:?}"
        );
        let closed = st.h.request(close_req(&id));
        assert_eq!(
            closed.get("ok"),
            Some(&PyValue::Bool(true)),
            "第 {round} 個 lease 由 agent 關閉：{closed:?}"
        );
    }
    format!("{first}{second}")
}

/// T4、T5 的第一塊：brcm 的 `tftpboot` 進度，切在 `\t #`（寬鬆的 prompt_regex 命中這一行）。
const TFTP_FIRST: &[u8] = b"tftpboot 0x1000000 openwrt.itb\r\nUsing ethernet@1e100000 device\r\nTFTP from server 192.168.1.10; our IP address is 192.168.1.1\r\nFilename 'openwrt.itb'.\r\nLoad address: 0x1000000\r\nLoading: #################################################################\r\n\t #";

/// T4：`Loading: ###…` 之後每秒一個 `#`，持續 70 秒。
fn t4(st: &Stuck) {
    st.inject(TFTP_FIRST);
    for _ in 0..70 {
        st.h.advance(Duration::from_secs(1));
        st.inject(b"#");
    }
}

/// T5：同 T4 的第一塊，之後沒有輸出。
fn t5(st: &Stuck) {
    st.inject(TFTP_FIRST);
}

/// T6：U-Boot banner、`Hit any key`、又被中斷在 `=> `、打到一半的命令。
fn t6(st: &Stuck) {
    st.inject(BANNER);
    st.inject(b"Hit any key to stop autoboot:  1 \x08\x08\x08 0 \r\n=> ");
    st.h.advance(Duration::from_secs(1));
    st.inject(b"nand erase.chip");
}

/// T1。改壞 `rx_chunk` 的鎖定判斷（改回「banner 或像 prompt 的尾行就解除」）即紅：quiet 期滿後送出 `\n`。
#[test]
fn i326_t1_prompt_redraw_then_half_typed_command_zero_tx() {
    let st = prpl_stuck();
    t1(&st);
    st.assert_zero_tx_locked("T1");
}

/// T2。改壞同一處即紅。
#[test]
fn i326_t2_prompt_redraw_then_running_command_zero_tx() {
    let st = prpl_stuck();
    t2(&st);
    st.assert_zero_tx_locked("T2");
}

/// T3：只有 agent 的位元組送到假板（L6），daemon 零 TX。改壞同一處即紅。
#[test]
fn i326_t3_agent_lease_bytes_only_zero_daemon_tx() {
    let st = prpl_stuck();
    let agent = t3(&st);
    st.h.advance(Duration::from_secs(ZERO_TX_S));
    assert_eq!(
        st.sent(),
        agent,
        "T3：只有 agent lease 的位元組（L6），daemon 不得送出任何位元組"
    );
    st.assert_stuck("T3");
    assert_eq!(
        st.changes(),
        Vec::<String>::new(),
        "T3：last_error 不得變動"
    );
}

/// T4。改壞 `rx_chunk` 的鎖定判斷即紅（寬鬆 prompt 命中 `\t #` 而解除，之後送 `\n`、`sh` 與 ready probe）。
#[test]
fn i326_t4_brcm_tftp_progress_one_hash_per_second_zero_tx() {
    let st = brcm_stuck();
    t4(&st);
    st.assert_zero_tx_locked("T4");
}

/// T5。改壞同一處即紅。
#[test]
fn i326_t5_brcm_tftp_progress_then_silence_zero_tx() {
    let st = brcm_stuck();
    t5(&st);
    st.assert_zero_tx_locked("T5");
}

/// T6：banner、autoboot 倒數都不是證據（L3）。改壞同一處即紅（banner 解除後 quiet 期滿送 `\n`）。
#[test]
fn i326_t6_banner_countdown_interrupted_half_typed_zero_tx() {
    let st = brcm_stuck();
    t6(&st);
    st.assert_zero_tx_locked("T6");
}

// ---------------------------------------------------------------------------
// T7～T10：正面證據才解除，之後重新開始確認並回到 READY。

/// 解除：last_error 不再是 BOOTLOADER_STUCK、重探次數重給（L3「解除並重新開始確認」）。
fn assert_released(st: &Stuck, entry: &str) {
    let d = st.state();
    assert_eq!(
        s(&d, "state").as_deref(),
        Some("ATTACHED"),
        "{entry}：{d:?}"
    );
    assert_ne!(
        s(&d, "last_error").as_deref(),
        Some(STUCK),
        "{entry}：應已解除：{d:?}"
    );
    assert_eq!(
        d.get("reprobe_exhausted"),
        Some(&PyValue::Bool(false)),
        "{entry}：重新開始確認：{d:?}"
    );
}

/// T7：(a) 的四種 kernel 訊息各一格——收到當下（shell prompt 出現之前）就解除，之後開到 shell 回到 READY。
///
/// 改壞 `quiet_gate::bootloader_exit_evidence` 的 kernel 訊息判斷即紅（停在 BOOTLOADER_STUCK 到 `# ` 出現；`# ` 不是證據）。
#[test]
fn i326_t7_kernel_messages_release_then_ready() {
    let cells = [
        ("Starting kernel", "Starting kernel ...\r\n"),
        (
            "Linux version 接數字",
            "Linux version 5.15.137 (builder@buildhost) (aarch64-linux-gcc 12.2) #1 SMP\r\n",
        ),
        (
            "Booting Linux on",
            "Booting Linux on physical CPU 0x0000000000 [0x410fd034]\r\n",
        ),
        (
            "kernel 時間戳",
            "[    0.000000] Machine model: Example Board\r\n",
        ),
    ];
    each_cell(
        cells.map(|(name, line)| (format!("T7 {name}"), line)),
        |name, line| {
            let st = brcm_stuck();
            st.inject(b"boot\r\n");
            st.assert_stuck(&format!("{name}：`boot` 回顯不是證據"));
            st.inject(line.as_bytes());
            assert_released(&st, name);
            shell(&st.h.dev);
            st.inject(b"\r\nBusyBox v1.36.1 built-in shell (ash)\r\n\r\n# ");
            st.advance_until_ready(name);
        },
    );
}

/// T8：kernel 訊息被切成兩塊 RX——第一塊之後仍鎖定，第二塊之後解除，最後 READY。
///
/// 改壞「只看本塊 RX」（不累積同一行已到的部分）或同一處 kernel 判斷即紅。
#[test]
fn i326_t8_kernel_message_split_across_chunks_releases() {
    let st = brcm_stuck();
    st.inject(b"boot\r\nStarting ker");
    st.assert_stuck("T8：半行還不是證據");
    st.inject(b"nel ...\r\n");
    assert_released(&st, "T8");
    shell(&st.h.dev);
    st.inject(b"\r\n# ");
    st.advance_until_ready("T8");
}

/// T9：`login:` 尾行（帳密登入到 READY）、`boot_done` 樣式的尾行，各一格。
///
/// 改壞 `bootloader_exit_evidence` 的 (b) 即紅。
#[test]
fn i326_t9_login_and_boot_done_tails_release_then_ready() {
    each_cell(
        [
            ("T9 login:".to_string(), true),
            ("T9 boot_done".to_string(), false),
        ],
        |name, login| {
            if login {
                let st = Stuck::new(BRCM_CRED, uboot, "^=> $");
                st.inject(b"boot\r\n");
                st.inject(b"\r\n\r\n(none) login: ");
                assert_released(&st, name);
                login_shell(&st.h.dev);
                st.advance_until_ready(name);
            } else {
                let st = Stuck::new(PRPL, uboot, "^=> $");
                st.inject(b"boot\r\n");
                st.inject(b"\r\nPlease press Enter to activate this console.\r\n");
                assert_released(&st, name);
                prpl_shell(&st.h.dev);
                st.advance_until_ready(name);
            }
        },
    );
}

/// T10：沒有 kernel 訊息，直接出現 `root@prplOS:/# ` → 解除，READY。
///
/// 改壞 `bootloader_exit_evidence` 的 (c) 即紅。
#[test]
fn i326_t10_user_at_host_prompt_releases_then_ready() {
    let st = Stuck::new(PRPL, uboot, "^=> $");
    st.inject(b"\r\nroot@prplOS:/# ");
    assert_released(&st, "T10");
    prpl_shell(&st.h.dev);
    st.advance_until_ready("T10");
}

/// T11：沒有 kernel 訊息，只出現 `# ` → 維持 BOOTLOADER_STUCK、零 TX；手動 `recover` 後 READY（L5、L7）。
///
/// 改壞 `rx_chunk` 的鎖定判斷（像 prompt 的尾行就解除）即紅；改壞 L5（`reprobe_existing_bridge` 在鎖定中一律擋下）則
/// 手動 recover 回不到 READY 而紅。
#[test]
fn i326_t11_bare_hash_prompt_stays_locked_until_manual_recover() {
    let st = brcm_stuck();
    st.inject(b"boot\r\n");
    st.inject(b"\r\nBusyBox v1.36.1 built-in shell (ash)\r\n\r\n# ");
    st.assert_zero_tx_locked("T11");
    shell(&st.h.dev);
    let reply = st.h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    st.advance_until_ready("T11 手動 recover");
}

/// T12：kernel 訊息解除後又重開機、停在 `=> `——尾行出現當下（不推進時鐘）就回到 BOOTLOADER_STUCK；再打到一半的命令，
/// 零 TX（L4）。
///
/// 改壞 L4（`rx_chunk` 的再鎖定）即紅：停在 PROMPT_UNAVAILABLE，之後的自動重探先送 `\n`。
#[test]
fn i326_t12_relock_on_bootloader_tail_after_release() {
    let st = brcm_stuck();
    st.inject(b"boot\r\nStarting kernel ...\r\n");
    assert_released(&st, "T12：kernel 訊息解除");
    let tx_released = st.h.dev.tx_len();
    st.inject(BANNER);
    st.inject(b"Hit any key to stop autoboot:  0 \r\n=> ");
    st.assert_stuck("T12：尾行出現當下");
    let relocked = st.errors.lock().unwrap().len();
    st.h.advance(Duration::from_secs(1));
    st.inject(b"nand erase.chip");
    st.h.advance(Duration::from_secs(ZERO_TX_S));
    assert_eq!(
        String::from_utf8_lossy(&st.h.dev.tx_since(tx_released)),
        "",
        "T12：再鎖定之後 daemon 不得送出任何位元組"
    );
    st.assert_stuck("T12");
    assert_eq!(
        st.errors.lock().unwrap()[relocked..].to_vec(),
        Vec::<String>::new(),
        "T12：再鎖定之後 last_error 不得變動"
    );
}

/// T13：尾行是打到一半的命令時，`recover`、`self-test`、`session attach` 各一格 → 回 BOOTLOADER_STUCK、零 TX（L5）。
///
/// 改壞 L5（`reprobe_existing_bridge` 在鎖定中而尾行不像 prompt 時擋下）即紅：recover 與 session attach 先送 `\n`。
#[test]
fn i326_t13_manual_entries_on_half_typed_command_zero_tx() {
    let cells = ["recover", "self-test", "session attach"];
    each_cell(cells.map(|c| (format!("T13 {c}"), c)), |name, entry| {
        let st = brcm_stuck();
        st.inject(b"\r\n=> ");
        st.h.advance(Duration::from_secs(1));
        st.inject(b"nand erase.chip");
        let reply = match entry {
            "recover" => st.h.request(SessionRequest::Recover {
                timeout_s: 2.0,
                force: false,
            }),
            "self-test" => st.h.request(SessionRequest::SelfTest {
                timeout_s: 2.0,
                strict_human_lock: false,
            }),
            _ => st.h.request(SessionRequest::SessionAttach),
        };
        let session = match reply.get("session") {
            Some(PyValue::Dict(d)) => d.clone(),
            _ => reply.clone(),
        };
        assert_eq!(
            s(&session, "last_error").as_deref(),
            Some(STUCK),
            "{name}：{reply:?}"
        );
        if entry == "self-test" {
            assert_eq!(
                s(&reply, "classification").as_deref(),
                Some("BOOTLOADER"),
                "{name}：{reply:?}"
            );
        }
        st.assert_zero_tx_locked(name);
    });
}

/// T14：`printenv` 輸出中有 `bootcmd=…; echo Starting kernel`（不在行首）→ 不解除，零 TX。
///
/// 改壞 kernel 訊息判斷的行首錨點（改成行內任意位置）即紅。
#[test]
fn i326_t14_printenv_bootcmd_echo_starting_kernel_not_evidence() {
    let st = brcm_stuck();
    st.inject(b"printenv\r\nbaudrate=115200\r\nbootcmd=run setup_env; echo Starting kernel ...; bootm 0x1000000\r\n");
    st.inject(b"bootdelay=3\r\n\r\nEnvironment size: 512/65532 bytes\r\n=> ");
    st.assert_zero_tx_locked("T14");
}

/// T15：T1～T6 期間 `last_error` 從頭到尾沒有變過（觀察者記下每一次變更），各格另核對零 TX。
#[test]
fn i326_t15_last_error_never_changes_during_t1_to_t6() {
    type Cell = (fn() -> Stuck, fn(&Stuck));
    let t3_cell: fn(&Stuck) = |st| {
        let _ = t3(st);
    };
    let cells: [(String, Cell); 6] = [
        ("T15/T1".into(), (prpl_stuck, t1)),
        ("T15/T2".into(), (prpl_stuck, t2)),
        ("T15/T3".into(), (prpl_stuck, t3_cell)),
        ("T15/T4".into(), (brcm_stuck, t4)),
        ("T15/T5".into(), (brcm_stuck, t5)),
        ("T15/T6".into(), (brcm_stuck, t6)),
    ];
    each_cell(cells, |name, (make, run)| {
        let st = make();
        run(&st);
        assert_eq!(
            st.changes(),
            Vec::<String>::new(),
            "{name}：注入期間 last_error 變過"
        );
        st.h.advance(Duration::from_secs(ZERO_TX_S));
        assert_eq!(
            st.changes(),
            Vec::<String>::new(),
            "{name}：之後 {ZERO_TX_S} 秒內 last_error 變過"
        );
        st.assert_stuck(name);
    });
}

/// T16：從未鎖定、`ATTACHED`＋`PROMPT_UNAVAILABLE`，RX 尾行變成 `=> ` → 立即（不推進時鐘）BOOTLOADER_STUCK、零 TX（L4）。
///
/// 改壞 L4（`rx_chunk` 對從未鎖定者的再鎖定）即紅：要等下一次自動重探送出 `\n` 才收斂。
#[test]
fn i326_t16_never_locked_prompt_unavailable_relocks_on_tail() {
    let (h, errors) = observed_rig(BRCM);
    let h = h.attach();
    h.wait_for("probe 已送出", |h| h.dev.tx_len() > 0);
    // 板子不回 prompt，只吐一行 log：probe 逾時 → PROMPT_UNAVAILABLE；最後一次 RX 在 2 s 前，自動重探的 3 s 靜默還沒到。
    h.inject_rx_reader_processed(b"\r\nsome boot log\r\n");
    processed(&h);
    h.advance(Duration::from_secs(2));
    let d = h.get_state();
    assert_eq!(s(&d, "state").as_deref(), Some("ATTACHED"), "前置：{d:?}");
    assert_eq!(
        s(&d, "last_error").as_deref(),
        Some("PROMPT_UNAVAILABLE"),
        "前置：{d:?}"
    );
    let tx0 = h.dev.tx_len();
    h.inject_rx_reader_processed(b"\r\n=> ");
    processed(&h);
    let d = h.get_state();
    assert_eq!(s(&d, "state").as_deref(), Some("ATTACHED"), "T16：{d:?}");
    assert_eq!(
        s(&d, "last_error").as_deref(),
        Some(STUCK),
        "T16：尾行出現當下：{d:?}"
    );
    let mark = errors.lock().unwrap().len();
    h.advance(Duration::from_secs(ZERO_TX_S));
    assert_eq!(
        String::from_utf8_lossy(&h.dev.tx_since(tx0)),
        "",
        "T16：不得先送空行"
    );
    let d = h.get_state();
    assert_eq!(s(&d, "last_error").as_deref(), Some(STUCK), "T16：{d:?}");
    assert_eq!(
        errors.lock().unwrap()[mark..].to_vec(),
        Vec::<String>::new()
    );
}

/// T17：reboot 恢復的 probe 進行中收到 shutdown，尾行是 `=> ` → `last_error` 不改判為 BOOTLOADER_STUCK（L8）。
///
/// 關機讓 RX 等待以 `Cancelled` 結束；被撤銷的結果在排空回條之前送達時，state 仍是停止流程設的 `RECOVERING`、尾行仍是
/// `=> `。以 CoreHarness 逐一投遞事件固定這個先後（ActorRig 的排空回條走優先通道，排不出這個順序）。
///
/// 現行碼由兩道守門擋下：關機 Phase 1 取走 `login_run`（`flush_shutdown_phase1_waiters`），晚到的結果在 `login_finished`
/// 被丟棄；`bootloader_abort_as_stuck` 本身在停止中也不改判（L8）。兩道都拿掉才會紅（停止中改判 BOOTLOADER_STUCK，
/// state 由 `RECOVERING` 改成 `ATTACHED`）；只拿掉其中一道仍綠。
#[test]
fn i326_t17_shutdown_during_reboot_recovery_probe_not_reclassified() {
    use sw_core::login_fsm::{LoginAbort, LoginOutcome};
    use sw_core::op_runner::OpOutcome;
    use sw_core::session_core::{Effect, SessionState};
    use sw_pal::traits::Clock;

    fn start_login(effs: &[Effect]) -> Option<(u64, u64)> {
        effs.iter().find_map(|e| match e {
            Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
            _ => None,
        })
    }

    let mut h = CoreHarness::new(PRPL);
    h.to_ready();
    let started = h.start_foreground_command("reboot");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    h.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Recovering, "前置");
    // reboot 之後的 quiet 由 prompt 解除，下一個 tick 起恢復迴圈的 probe。
    h.rx(b"\r\nroot@prplOS:/# ");
    let mut fx = Vec::new();
    for _ in 0..10 {
        fx.extend(h.advance(Duration::from_secs(1)));
        if start_login(&fx).is_some() {
            break;
        }
    }
    let (epoch, gen) = start_login(&fx).expect("前置：reboot 恢復起 probe");
    // 板子停在 `=> `：probe 的回應已進視窗，probe 仍在等 prompt。
    let now = h.clock.mono_ns();
    h.rx.append(b"\r\n=> ", now, epoch, 9_999);
    h.rx(b"\r\n=> ");
    assert_eq!(
        h.core.state(),
        SessionState::Recovering,
        "前置：probe 仍在等"
    );
    let (reply, _done) = crossbeam_channel::bounded(1);
    h.feed(ControlEvent::Shutdown { reply });
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Aborted(LoginAbort::Cancelled),
        after_rx_seq: None,
    });
    let p = h.public();
    assert_ne!(
        p["last_error"],
        PyValue::from(STUCK),
        "T17：停止中不得改判為 BOOTLOADER_STUCK：{p:?}"
    );
    assert_eq!(
        p["state"],
        PyValue::from("RECOVERING"),
        "T17：停止流程的 state 不得被改判改寫：{p:?}"
    );
}

/// L4 的送出前檢查：手動 `session recover` 的 probe 在途時 `=> ` 才到（登入在途，每塊 RX 的再鎖定不介入），probe 的結果
/// 不是 BOOTLOADER_STUCK（`PROMPT_UNAVAILABLE`）。之後的自動重探在送出第一個 TX 之前看到尾行是 bootloader 尾行 → 收斂並
/// 鎖定，不起跑登入（不送空行）。以 CoreHarness 逐一投遞事件固定先後。
///
/// 改壞 `reprobe_tick` 的送出前檢查（拿掉 `self.bootloader_evidence().is_some()` 那一段）即紅：自動重探起跑、送出 `\n`。
#[test]
fn i326_l4_presend_check_after_manual_probe_result() {
    use sw_core::login_fsm::LoginOutcome;
    use sw_core::session_core::Effect;
    use sw_pal::traits::Clock;

    fn start_login(effs: &[Effect]) -> Option<(u64, u64)> {
        effs.iter().find_map(|e| match e {
            Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
            _ => None,
        })
    }

    let mut h = CoreHarness::new(PRPL);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let (_reply, fx) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    let (epoch, gen) = start_login(&fx).expect("前置：recover 起 probe");
    let now = h.clock.mono_ns();
    h.rx.append(b"\r\n=> ", now, epoch, 9_999);
    h.rx(b"\r\n=> ");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(
        p["last_error"],
        PyValue::from("PROMPT_UNAVAILABLE"),
        "前置（尚未收斂）：{p:?}"
    );
    let mut fx = Vec::new();
    for _ in 0..30 {
        fx.extend(h.advance(Duration::from_secs(1)));
    }
    assert!(
        start_login(&fx).is_none(),
        "送出前尾行是 `=> `：不得起跑自動重探"
    );
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"), "{p:?}");
    assert_eq!(p["last_error"], PyValue::from(STUCK), "{p:?}");
}

/// 審查 V053-6705151-1（L3＋L4、L2）：鎖定中同一塊 RX 先有 kernel 訊息、處理完尾行又是 bootloader 尾行（U-Boot 的 `echo`
/// 印出 `Starting kernel`；或 kernel 訊息之後板子又重開機回到 bootloader，單次 UART read 合成一塊）→ 維持鎖定（等同解除
/// 後在同一塊 RX 內立即再鎖定），`last_error` 不在兩個值之間來回；之後打到一半的命令零 TX。另一格以還沒收到尾端空白的
/// 半行 `=>` 結尾。
///
/// 改壞 `quiet_gate::bootloader_exit_evidence`：把「尾行是 bootloader 尾行」與「bootloader 命令回顯」兩項排除一起移回
/// kernel 訊息判斷之後即紅（同一塊 RX 內先解除為 PROMPT_UNAVAILABLE、再由 L4 鎖回，觀察者記到兩次變更）；只移前者由半行
/// `=>` 那格轉紅（沒有尾端空白，命令回顯的排除接不住）；只移後者這支仍綠（`=> `、`U-Boot> ` 由前者接住），改由
/// [`i326_l3_kernel_message_then_prompt_with_keystroke_in_window_stays_locked`] 轉紅。
#[test]
fn i326_l4_single_chunk_kernel_message_then_bootloader_tail_stays_locked() {
    type Cell = (fn() -> Stuck, &'static [u8], &'static [u8]);
    let cells: [(String, Cell); 4] = [
        (
            "brcm：U-Boot echo 印出 Starting kernel".into(),
            (
                brcm_stuck,
                b"echo Starting kernel\r\nStarting kernel\r\n=> ",
                b"nand erase.chip",
            ),
        ),
        (
            "brcm：kernel 訊息後重開機回到 `=> `".into(),
            (
                brcm_stuck,
                b"boot\r\nStarting kernel ...\r\nU-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\nHit any key to stop autoboot:  0 \r\n=> ",
                b"nand erase.chip",
            ),
        ),
        (
            "brcm：U-Boot echo 之後的 prompt 只到半行 `=>`".into(),
            (
                brcm_stuck,
                b"echo Starting kernel\r\nStarting kernel\r\n=>",
                b" nand erase.chip",
            ),
        ),
        (
            "prpl：kernel 訊息後重開機回到 `U-Boot> `".into(),
            (
                prpl_stuck,
                b"boot\r\n[    0.000000] Booting Linux on physical CPU 0x0\r\n\r\nU-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\nU-Boot> ",
                b"nand erase.chip",
            ),
        ),
    ];
    each_cell(cells, |name, (make, chunk, typed)| {
        let st = make();
        st.inject(chunk);
        st.assert_stuck(name);
        assert_eq!(
            st.changes(),
            Vec::<String>::new(),
            "{name}：同一塊 RX 處理完尾行仍是 bootloader 尾行，last_error 不得變動（L2）"
        );
        st.h.advance(Duration::from_secs(1));
        st.inject(typed);
        st.assert_zero_tx_locked(name);
    });
}

/// 護欄（已知限制的範圍）：U-Boot 的 `echo Starting kernel` 輸出行與之後的 `=> ` 分成兩塊 RX——前一塊的尾行是
/// `Starting kernel`，依 L3(a) 字面解除（與真的開機在文字上無法區分）；`=> ` 一到，L4 當下（不推進時鐘）就鎖回，
/// 之後打到一半的命令零 TX。`last_error` 在兩塊之間來回一次（PROMPT_UNAVAILABLE → BOOTLOADER_STUCK），本測試不斷言
/// 這一次來回，只斷言鎖回之後不再變動、全程 daemon 零 TX。
///
/// 改壞 L4（`bootloader_lock_on_rx` 對剛解除者的再鎖定）即紅：停在 PROMPT_UNAVAILABLE，`nand erase.chip` 之後的自動重探
/// 送出 `\n`。
#[test]
fn i326_l4_split_echo_kernel_line_then_prompt_relocks_zero_tx() {
    let st = brcm_stuck();
    st.inject(b"echo Starting kernel\r\nStarting kernel\r\n");
    st.inject(b"=> ");
    st.assert_stuck("分塊 echo：`=> ` 到達當下");
    let relocked = st.errors.lock().unwrap().len();
    st.h.advance(Duration::from_secs(1));
    st.inject(b"nand erase.chip");
    st.h.advance(Duration::from_secs(ZERO_TX_S));
    assert_eq!(st.sent(), "", "分塊 echo：daemon 不得送出任何位元組");
    st.assert_stuck("分塊 echo");
    assert_eq!(
        st.errors.lock().unwrap()[relocked..].to_vec(),
        Vec::<String>::new(),
        "分塊 echo：鎖回之後 last_error 不得變動"
    );
}

/// 審查 V053-6705151-2（L4）：U-Boot 的退格回顯（`\x08 \x08`）單獨清理後是空字串，但視窗的尾行因此變回 `=> `——這塊
/// RX 處理完也要立即收斂為 BOOTLOADER_STUCK 並鎖定，之後打到一半的命令零 TX。從未鎖定（T16 的前置）與剛由 kernel 訊息
/// 解除各一格。
///
/// 改壞 `rx_chunk`（清理後為空的一塊 RX 提早返回、不做 L4 判斷）即紅：停在 PROMPT_UNAVAILABLE，`nand erase.chip` 之後的
/// 自動重探送出 `\n`。
#[test]
fn i326_l4_backspace_echo_restores_bootloader_tail_relocks() {
    each_cell(
        [
            ("從未鎖定（PROMPT_UNAVAILABLE）".to_string(), false),
            ("剛由 kernel 訊息解除".to_string(), true),
        ],
        |name, released| {
            let (h, errors, tx0) = if released {
                let st = brcm_stuck();
                st.inject(b"boot\r\nStarting kernel ...\r\n");
                assert_released(&st, name);
                let tx0 = st.h.dev.tx_len();
                (st.h, st.errors, tx0)
            } else {
                let (h, errors) = observed_rig(BRCM);
                let h = h.attach();
                h.wait_for("probe 已送出", |h| h.dev.tx_len() > 0);
                h.inject_rx_reader_processed(b"\r\nsome boot log\r\n");
                processed(&h);
                h.advance(Duration::from_secs(2));
                let d = h.get_state();
                assert_eq!(
                    s(&d, "last_error").as_deref(),
                    Some("PROMPT_UNAVAILABLE"),
                    "{name} 前置：{d:?}"
                );
                let tx0 = h.dev.tx_len();
                (h, errors, tx0)
            };
            // prompt 與第一個按鍵合在同一塊到達（尾行 `=> x` 不是 bootloader 尾行），接著退格回顯。
            h.inject_rx_reader_processed(b"\r\n=> x");
            processed(&h);
            h.inject_rx_reader_processed(b"\x08 \x08");
            processed(&h);
            let d = h.get_state();
            assert_eq!(s(&d, "state").as_deref(), Some("ATTACHED"), "{name}：{d:?}");
            assert_eq!(
                s(&d, "last_error").as_deref(),
                Some(STUCK),
                "{name}：退格回顯處理完尾行是 `=> `，當下就要鎖定：{d:?}"
            );
            let mark = errors.lock().unwrap().len();
            h.advance(Duration::from_secs(1));
            h.inject_rx_reader_processed(b"nand erase.chip");
            processed(&h);
            h.advance(Duration::from_secs(ZERO_TX_S));
            assert_eq!(
                String::from_utf8_lossy(&h.dev.tx_since(tx0)),
                "",
                "{name}：鎖定之後 daemon 不得送出任何位元組"
            );
            let d = h.get_state();
            assert_eq!(s(&d, "last_error").as_deref(), Some(STUCK), "{name}：{d:?}");
            assert_eq!(
                errors.lock().unwrap()[mark..].to_vec(),
                Vec::<String>::new(),
                "{name}：鎖定之後 last_error 不得變動"
            );
        },
    );
}

/// 審查 V053-6705151-1 的負載變體（L3「不算證據：bootloader 命令的回顯」）：解除判斷讀的是處理當下的整個視窗。帶著
/// kernel 訊息與 `=> ` 的那塊 RX 交給 core 之前，human 的第一個按鍵已進視窗（尾行是 `=> n`）→ 仍不解除、`last_error`
/// 不變；打完的命令也不會讓自動重探起跑。以 CoreHarness 分開「進視窗」與「交給 core」固定這個先後；CoreHarness 沒有
/// 執行 effect 的假板，零 TX 以 core 推進 260 秒都沒有產生起跑登入（送出空行）的 `StartLogin` 核對。
///
/// 改壞 `quiet_gate::bootloader_exit_evidence`（把命令回顯的排除移回 kernel 訊息判斷之後）即紅：解除為
/// PROMPT_UNAVAILABLE，尾行 `=> nand erase.chip` 不是 bootloader 尾行，L4 不再鎖定，自動重探起跑。
#[test]
fn i326_l3_kernel_message_then_prompt_with_keystroke_in_window_stays_locked() {
    use sw_core::session_core::Effect;
    use sw_pal::traits::Clock;

    let mut h = CoreHarness::new(BRCM);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let epoch = h.epoch();
    let mut rx = |h: &mut CoreHarness, seq: u64, bytes: &[u8]| {
        let now = h.clock.mono_ns();
        h.rx.append(bytes, now, epoch, seq);
        h.rx(bytes)
    };
    rx(&mut h, 9_001, b"\r\n=> ");
    let p = h.public();
    assert_eq!(
        p["last_error"],
        PyValue::from(STUCK),
        "前置（L4 鎖定）：{p:?}"
    );
    // 兩塊先後進視窗，之後才依序交給 core。
    let first: &[u8] = b"echo Starting kernel\r\nStarting kernel\r\n=> ";
    let now = h.clock.mono_ns();
    h.rx.append(first, now, epoch, 9_002);
    h.rx.append(b"n", now, epoch, 9_003);
    h.rx(first);
    h.rx(b"n");
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"), "{p:?}");
    assert_eq!(
        p["last_error"],
        PyValue::from(STUCK),
        "尾行是 `=> n`：板子仍在 bootloader，不得解除：{p:?}"
    );
    let mut fx = Vec::new();
    fx.extend(h.advance(Duration::from_secs(1)));
    fx.extend(rx(&mut h, 9_004, b"and erase.chip"));
    fx.extend(h.advance(Duration::from_secs(ZERO_TX_S)));
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::StartLogin { .. })),
        "鎖定中不得起跑登入（送出空行）"
    );
    let p = h.public();
    assert_eq!(p["last_error"], PyValue::from(STUCK), "{p:?}");
}
