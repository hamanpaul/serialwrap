//! issue 414 W5：真的 supervisor 執行檔搭配假 `serialwrapd`／假隧道；只用 loopback，不開序列埠、不連外網。
//!
//! 在 Windows 執行交叉編譯的測試檔時，把 `serialwrap-share.exe`、`share_host_fakes.exe` 與測試檔放在同一個
//! Windows 本機目錄，並以 `SW_TEST_SHARE_HOST_DIR` 指定該目錄；未設定時使用 Cargo 建置的路徑。
#![cfg(feature = "test-fakes")]
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::BufRead,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use sw_pal::share_host::ProcessMark;
use sw_share::host::{options::LogChoice, record::Home};

#[cfg(all(test, windows))]
#[path = "support/board.rs"]
mod board;
#[cfg(all(test, windows))]
#[path = "support/flow.rs"]
mod flow;
#[path = "support/site.rs"]
mod site;
use site::*;

#[test]
fn secret_never_in_argv_env_logs_state_or_diagnostics_and_stop_leaves_nothing() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--profile", "op3-template", "--json"]);
    let invitation = share.invitation();
    assert_eq!((&invitation["ok"], &invitation["com"], &invitation["state"]), (&json!(true), &json!("COM5"), &json!("READY")));
    assert_eq!(invitation["capabilities"]["command"], true);
    assert!(invitation["stop_command"].as_str().unwrap().ends_with("share stop"));
    assert!(site.events().iter().any(|e| e == "public connection"), "公布之前必須已從公開入口回環驗證");
    assert!(banner(&invitation["console_url"]).starts_with("board "));

    let (text, code) = code_of(&invitation);
    let mut remote = dial(&site, &code).unwrap();
    let resume = "b".repeat(64);
    let claim = json!({"method":"claim","params":{"share_id":code.share_id,"invite":code.invite,"resume_secret":resume}});
    assert_eq!(remote.call(claim).unwrap()["ok"], true);
    let listed = remote.call(json!({"method":"session.list","params":{}})).unwrap();
    assert_eq!(listed["sessions"][0]["com"], "COM5");

    let status = site.json(&["status"]);
    assert_eq!((&status["active"], &status["com"], &status["phase"], &status["remote"]), (&json!(true), &json!("COM5"), &json!("sharing"), &json!(true)));
    // 第二場分享在碰到任何 COM 之前就被拒絕。
    let (refused, out, _) = site.run(&["COM8"]);
    assert_eq!(refused, 1);
    assert!(out.contains("SHARE_CLEANUP_PENDING"), "{out}");
    assert_eq!(site.daemons().len(), 1);
    let on_disk: String = files(&site.at("work")).iter().map(|p| String::from_utf8_lossy(&fs::read(p).unwrap_or_default()).into_owned()).collect();

    let kept = site.at("rx.log");
    let done = site.json(&["stop", "--keep-log", kept.to_str().unwrap()]);
    assert_eq!(done["log"], kept.to_str().unwrap());
    assert_eq!(fs::read(&kept).unwrap(), b"boot log\n");
    let (exit, rest, log) = share.finish();
    assert_eq!(exit, Some(0), "{log}");
    assert_eq!(rest, "", "stdout 只有一份 JSON");
    site.everything_ended();
    assert!(dial(&site, &code).is_err());
    assert_eq!(site.events().last().map(String::as_str), Some("release gateway_open=false"), "先撤權，才要求 daemon 釋放 COM");
    let left: Vec<_> = files(&site.at("work")).into_iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(left, ["lock"], "只留下跨行程鎖檔");

    for (place, content) in [("argv／環境變數", site.records()), ("工作目錄", on_disk), ("診斷", log), ("狀態", status.to_string()), ("停止結果", done.to_string())] {
        for secret in [text.as_str(), &code.invite, &code.share_id, &resume, &code.host] {
            assert!(!content.contains(secret), "{place} 不得含連線碼或其內容");
        }
    }
    assert_eq!(site.json(&["stop"])["ok"], true, "重複停止是成功的無動作");
    assert_eq!(site.json(&["status"])["active"], false);
}
#[test]
fn killed_supervisor_leaves_no_process_and_log_can_be_settled_later() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json"]);
    let invitation = share.invitation();
    assert_eq!(invitation["capabilities"]["command"], false, "未指定 profile 時遠端只能觀看");
    let (_, code) = code_of(&invitation);
    share.child.kill().unwrap();
    share.child.wait().unwrap();
    site.everything_ended();
    assert!(dial(&site, &code).is_err());
    let status = site.json(&["status"]);
    assert_eq!((&status["active"], &status["log_pending"], &status["com"]), (&json!(false), &json!(true), &json!("COM5")));
    let (refused, out, _) = site.run(&["COM5"]);
    assert_eq!((refused, out.contains("SHARE_CLEANUP_PENDING")), (1, true), "{out}");
    let (undecided, out, _) = site.run(&["stop"]);
    assert_eq!((undecided, out.contains("--keep-log")), (1, true), "沒有終端時要說明怎麼選：{out}");
    assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
    assert_eq!(site.daemons().len(), 1);
    assert_eq!(site.json(&["status"])["log_pending"], false);
}
#[test]
fn board_swapped_before_the_daemon_is_ready_is_never_published() {
    // 使用者選定的板、隔離 daemon 接上時的板；空字串是認不出 USB 身分。
    for (chosen, attached) in [("BOARD-A17", "BOARD-B22"), ("BOARD-A17", ""), ("", "BOARD-B22")] {
        let site = Site::new();
        site.board(chosen);
        fs::write(site.at("bin/hold"), "").unwrap();
        let mut share = site.share(&["COM5", "--profile", "op3-template", "--json", "--discard-log"]);
        eventually("隔離 daemon 已啟動", || site.daemons().len() == 1);
        site.board(attached);
        fs::remove_file(site.at("bin/hold")).unwrap();
        let answer = share.invitation();
        assert_eq!(answer["error_code"], "SHARE_DEVICE_EXCLUDED", "{chosen:?}→{attached:?}：{answer}");
        assert_eq!(share.finish().0, Some(1));
        assert!(site.public().is_none(), "核對身分之前不得啟動隧道");
        site.everything_ended();
    }
}
/// 隔離 daemon 拒絕啟動時，使用者要看到是哪一種原因；只說明固定的分類，不轉出其他內容。
#[test]
fn the_reason_the_daemon_refused_the_port_reaches_the_user() {
    let refused = "serialwrapd: SHARE_DEVICE_EXCLUDED";
    let private = format!(r"{refused}: C:\Users\someone\root token=abc123");
    let waiting = sw_pal::share_device::WAITING_LINE;
    for (stderr, code, says) in [
        (format!("{refused}: registry"), "SHARE_DEVICE_EXCLUDED", "登錄"),
        (format!("{refused}: rule"), "SHARE_DEVICE_EXCLUDED", "排除規則"),
        (format!("{refused}: bluetooth"), "SHARE_DEVICE_EXCLUDED", "藍牙"),
        (format!("{refused}: identity"), "SHARE_DEVICE_EXCLUDED", "沒有 USB 身分"),
        (format!("{refused}: changed"), "SHARE_DEVICE_EXCLUDED", "與選定時不同"),
        (format!("{refused}: settings"), "SHARE_DEVICE_EXCLUDED", "排除設定"),
        (format!("{refused}: profile"), "SHARE_DEVICE_EXCLUDED", "profile"),
        (private, "SHARE_DEVICE_EXCLUDED", "拒絕"),
        (refused.into(), "SHARE_DEVICE_EXCLUDED", "拒絕"),
        // 只有啟動時的拒絕算數：等候被占用的埠時，其他診斷提到同一個錯誤碼不得蓋掉真正的原因。
        (format!("{waiting}\nserialwrapd: WARNING: COM5 SHARE_DEVICE_EXCLUDED: changed"), "SHARE_DAEMON_DOWN", "關閉占用的程式"),
    ] {
        let site = Site::new();
        fs::write(site.at("bin/refuse"), format!("{stderr}\n")).unwrap();
        let mut share = site.share(&["COM5", "--json", "--discard-log"]);
        let answer = share.invitation();
        let message = answer["message"].as_str().unwrap();
        assert_eq!(answer["error_code"], code, "{stderr}：{answer}");
        assert!(message.contains(says), "{stderr} 應說明「{says}」：{message}");
        assert!(!message.contains("someone") && !message.contains("abc123"), "{message}");
        assert_eq!(share.finish().0, Some(1));
        assert!(site.public().is_none());
    }
}
#[test]
fn stop_log_disposition_is_retryable_latest_explicit_choice_wins() {
    let site = Site::new();
    let kept = site.at("late.log");
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    share.invitation();
    let done = site.json(&["stop", "--keep-log", kept.to_str().unwrap()]);
    assert_eq!(done["log"], kept.to_str().unwrap(), "停止時明確要求保留，不得依啟動時的選項丟棄：{done}");
    assert_eq!(fs::read(&kept).unwrap(), b"boot log\n");
    let (exit, _, log) = share.finish();
    assert_eq!(exit, Some(0), "{log}");
    // 停止時沒有指定，仍依啟動時的選項處置。
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    share.invitation();
    assert_eq!(site.json(&["stop"])["ok"], true);
    assert_eq!(share.finish().0, Some(0));
    assert_eq!(site.json(&["status"])["log_pending"], false);
    site.everything_ended();
}
#[test]
fn stop_log_disposition_is_retryable_reported_log_exists_after_the_command_returns() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json"]);
    share.invitation();
    let journal: Value = serde_json::from_str(&fs::read_to_string(site.at("work/journal.json")).unwrap()).unwrap();
    let own = site.at("work").join(journal["generation"].as_str().unwrap());
    let inside = own.join("saved.log");
    let (code, out, _) = site.run(&["stop", "--keep-log", inside.to_str().unwrap()]);
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!((code, &answer["ok"], &answer["error_code"]), (1, &json!(false), &json!("SHARE_CLEANUP_PENDING")), "{out}");
    assert!(!inside.exists());
    assert!(own.join("daemon/wal/raw.wal.ndjson").exists(), "拒絕匯出時來源必須保留");
    // 停止本身照常完成，只剩紀錄待處置。
    assert_eq!(share.finish().0, Some(0));
    site.everything_ended();
    assert_eq!(site.json(&["status"])["log_pending"], true);
    let kept = site.at("comb.log");
    let done = site.json(&["stop", "--keep-log", kept.to_str().unwrap()]);
    assert_eq!(done["log"], kept.to_str().unwrap());
    assert_eq!(fs::read(&kept).unwrap(), b"boot log\n");
    assert!(!own.exists());
}
/// 一場已結束、紀錄待處置的分享；只有 `share stop` 會用到，不需要假 daemon 與假隧道。
struct Ended(tempfile::TempDir);
const RX: &[u8] = b"boot\nlogin: \xff\nready\n";
/// 模擬中途被終止時的結束碼。
const DIED: i32 = 86;
impl Ended {
    fn new() -> Self {
        let ended = Self(tempfile::tempdir().unwrap());
        Self::record(&ended.base(), "a");
        ended
    }
    /// 與 [`Self::new`] 相同，但世代只屬於這一份；回傳（分享、世代）。
    /// Windows 的控制通道以世代命名而且整台電腦共用，會查詢通道的案例並行時不能用同一個世代。
    fn distinct() -> (Self, String) {
        let ended = Self(tempfile::tempdir().unwrap());
        let digest = Sha256::digest(ended.0.path().to_str().unwrap());
        let generation: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        Self::leave(&ended.base(), &generation);
        (ended, generation)
    }
    /// 在 `base` 留下一場已結束、有 RX 的分享；世代為重複的 `digit`。
    fn record(base: &Path, digit: &str) {
        Self::leave(base, &digit.repeat(32));
    }
    fn leave(base: &Path, generation: &str) {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let home = Home::open(base).unwrap();
        fs::write(base.join("journal.json"), json!({"generation":generation,"com":"COM5","exported":null}).to_string()).unwrap();
        let root = home.create(&home.journal().unwrap().unwrap()).unwrap();
        for dir in ["wal", "config", "profiles"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        fs::write(root.join("config/config.yaml"), "x: 1\n").unwrap();
        fs::write(root.join("profiles/share.yaml"), "x: 1\n").unwrap();
        let line = |payload: &[u8]| format!("{}\n", json!({"seq":1,"com":"COM5","dir":"RX","payload_b64":STANDARD.encode(payload)}));
        fs::write(root.join("wal/raw.wal.ndjson.20270101T000000Z"), line(&RX[..5])).unwrap();
        fs::write(root.join("wal/raw.wal.ndjson"), line(&RX[5..])).unwrap();
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn base(&self) -> PathBuf {
        self.at("work")
    }
    /// 執行 `share stop`；`die` 為在第幾個步驟之後立即結束行程，0 為不中斷。
    fn stop(&self, die: u32, args: &[&str]) -> (i32, Value) {
        let done = self.stop_output(die, args);
        (done.status.code().unwrap_or(-1), serde_json::from_slice(&done.stdout).unwrap_or_default())
    }
    fn stop_output(&self, die: u32, args: &[&str]) -> std::process::Output {
        self.command(die, "stop").args(args).output().unwrap()
    }
    fn command(&self, die: u32, action: &str) -> Command {
        let site = json!({"base":self.base(),"bin":self.at("bin"),"config":self.at("config.yaml"),"ports":self.at("ports.json"),
            "digest":"","public":self.at("public"),"die_after":die});
        fs::write(self.at("site.json"), site.to_string()).unwrap();
        let mut command = Command::new(built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share")));
        command.args(["share", action]).env("SERIALWRAP_TEST_SHARE_SITE", self.at("site.json")).stdin(Stdio::null());
        command
    }
    /// 來源仍完整：兩個 WAL 檔都在。刪除只會整檔移除，不會改寫內容。
    fn source(&self) -> bool {
        Self::source_of(&self.base(), "a")
    }
    fn source_of(base: &Path, digit: &str) -> bool {
        ["raw.wal.ndjson.20270101T000000Z", "raw.wal.ndjson"].iter()
            .all(|name| base.join(digit.repeat(32)).join("daemon/wal").join(name).is_file())
    }
    fn saved(&self, name: &str) -> bool {
        fs::read(self.at(name)).is_ok_and(|raw| raw == RX)
    }
    /// 除了跨行程鎖檔，不留下任何東西。
    fn clean(&self) -> bool {
        fs::read_dir(self.base()).unwrap().all(|e| e.unwrap().file_name() == "lock")
    }
}
#[test]
fn stop_log_disposition_is_retryable_when_the_record_points_inside_the_share() {
    let ended = Ended::new();
    let inside = ended.base().join("a".repeat(32)).join("saved.log");
    fs::write(&inside, RX).unwrap();
    let journal = json!({"generation":"a".repeat(32),"com":"COM5","exported":inside});
    fs::write(ended.base().join("journal.json"), journal.to_string()).unwrap();
    let (code, answer) = ended.stop(0, &[]);
    assert_eq!((code, &answer["error_code"]), (1, &json!("SHARE_CLEANUP_PENDING")), "{answer}");
    assert!(ended.source() && fs::read(&inside).unwrap() == RX);
    let out = ended.at("comb.log");
    let (code, answer) = ended.stop(0, &["--keep-log", out.to_str().unwrap()]);
    assert_eq!((code, &answer["log"]), (0, &json!(out)), "{answer}");
    assert!(ended.saved("comb.log"), "命令返回後，回報的檔案必須存在且內容完整");
    assert!(ended.clean());
}
/// 已有確認過的匯出檔時不會再存一份；沒說出來，使用者會到新指定的位置找檔案。
#[test]
fn stop_says_where_the_log_already_is_when_another_place_is_requested() {
    let note = "沒有另存到";
    for (asked, said) in [("b.log", true), ("sub/../a.log", false)] {
        let ended = Ended::new();
        fs::create_dir(ended.at("sub")).unwrap();
        let (kept, asked) = (ended.at("a.log"), ended.at(asked));
        fs::write(&kept, RX).unwrap();
        let sha256: String = Sha256::digest(RX).iter().map(|b| format!("{b:02x}")).collect();
        let journal = json!({"generation":"a".repeat(32),"com":"COM5","exported":kept,"sha256":sha256});
        fs::write(ended.base().join("journal.json"), journal.to_string()).unwrap();
        let done = ended.stop_output(0, &["--keep-log", asked.to_str().unwrap()]);
        let (answer, text) = (String::from_utf8(done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap());
        assert_eq!(done.status.code(), Some(0), "{answer} {text}");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["log"], json!(kept));
        assert!(ended.saved("a.log") && !ended.at("b.log").exists() && ended.clean());
        assert_eq!(text.contains(note), said, "{text}");
        assert!(!said || (text.contains(kept.to_str().unwrap()) && text.contains(asked.to_str().unwrap())), "{text}");
    }
}
/// 在每一個步驟之後中止，再以每一種選項重試。步驟數由程式自己決定，之後新增步驟也會自動納入。
#[test]
fn stop_log_disposition_is_retryable_after_being_killed_at_any_step() {
    let mut steps = 0;
    for again in ["same", "other", "ask", "discard"] {
        for die in 1.. {
            let ended = Ended::new();
            let (first, other) = (ended.at("rx.log"), ended.at("other.log"));
            let (first, other) = (first.to_str().unwrap(), other.to_str().unwrap());
            let (code, answer) = ended.stop(die, &["--keep-log", first]);
            if code != DIED {
                assert_eq!((code, &answer["log"]), (0, &json!(first)), "{answer}");
                assert!(ended.saved("rx.log") && ended.clean());
                break;
            }
            steps = steps.max(die);
            let place = format!("第 {die} 步後中止，再以 {again} 重試");
            assert!(ended.source() || ended.saved("rx.log"), "{place}：兩份都不完整");
            let args = match again { "same" => vec!["--keep-log", first], "other" => vec!["--keep-log", other], "ask" => vec![], _ => vec!["--discard-log"] };
            let (code, answer) = ended.stop(0, &args);
            if let Some(log) = answer["log"].as_str() {
                assert_eq!(fs::read(log).unwrap(), RX, "{place}：{answer}");
            }
            if code == 0 {
                assert!(ended.clean(), "{place}");
                assert!(again == "discard" || !answer["log"].is_null() || ended.saved("rx.log"), "{place}：{answer}");
                continue;
            }
            // 只有「還沒選擇」與「上次留下半份同名檔」需要使用者再指定一次；來源必須完整。
            assert!(["same", "ask"].contains(&again), "{place}：{answer}");
            assert_eq!(answer["error_code"], "SHARE_CLEANUP_PENDING", "{place}");
            assert!(ended.source(), "{place}：回錯時必須保留來源");
            let (code, answer) = ended.stop(0, &["--keep-log", other]);
            assert_eq!((code, &answer["log"]), (0, &json!(other)), "{place}：{answer}");
            assert!(ended.saved("other.log") && ended.clean(), "{place}");
        }
    }
    assert!(steps >= 12, "匯出、記錄與逐檔刪除都要能在中間中止；目前只有 {steps} 步");
}
#[test]
fn stop_log_disposition_is_retryable_after_a_discard_was_killed_at_any_step() {
    let mut steps = 0;
    for again in ["keep", "ask", "discard"] {
        for die in 1.. {
            let ended = Ended::new();
            let (code, answer) = ended.stop(die, &["--discard-log"]);
            if code != DIED {
                assert!(code == 0 && answer["log"].is_null() && ended.clean(), "{answer}");
                break;
            }
            steps = steps.max(die);
            let whole = ended.source();
            let out = ended.at("rx.log");
            let args = match again { "keep" => vec!["--keep-log", out.to_str().unwrap()], "ask" => vec![], _ => vec!["--discard-log"] };
            let (code, answer) = ended.stop(0, &args);
            let place = format!("丟棄到第 {die} 步後中止，再以 {again} 重試：{answer}");
            if !answer["log"].is_null() {
                assert!(ended.saved("rx.log"), "{place}：不得把剩下的部分當成完整紀錄");
            }
            // 一旦開始刪除來源，丟棄就會做完；還沒開始時沒有指定就再問一次。
            // 已記下開始丟棄之後才改要保留時，無法證明來源完整：不匯出，也不再刪除任何東西。
            assert!(code == 0 || (whole && again == "ask") || again == "keep", "{place}");
            assert!(code == 0 || ended.source() == whole, "{place}：回錯時不得再刪除來源");
            assert_eq!(code == 0, ended.clean(), "{place}");
            if code != 0 {
                assert_eq!(ended.stop(0, &["--discard-log"]).0, 0, "{place}");
                assert!(ended.clean(), "{place}");
            }
        }
    }
    assert!(steps >= 8, "目前只有 {steps} 步");
}
/// 每次都在很前面就被終止，最後仍會做完，而且途中隨時至少有一份完整紀錄。
#[test]
fn stop_log_disposition_is_retryable_under_repeated_kills() {
    let ended = Ended::new();
    let out = ended.at("rx.log");
    let mut rounds = 0;
    loop {
        // 半份同名檔不會被覆寫，由使用者移走後再試。
        if out.exists() && !ended.saved("rx.log") {
            fs::remove_file(&out).unwrap();
        }
        let (code, answer) = ended.stop(4 + rounds % 3, &["--keep-log", out.to_str().unwrap()]);
        assert!(ended.source() || ended.saved("rx.log"), "第 {rounds} 次");
        if code != DIED {
            assert_eq!(code, 0, "{answer}");
            break;
        }
        rounds += 1;
        assert!(rounds < 200, "沒有進展");
    }
    assert!(rounds > 1 && ended.saved("rx.log") && ended.clean());
}
/// 只由補清測試以子程序執行，代表上一場分享留下、仍在執行的子程序；直接跑整套時立即返回。
#[test]
fn leftover_child_process() {
    if std::env::var_os("SW_TEST_SHARE_LEFTOVER").is_some() {
        std::thread::sleep(Duration::from_secs(120));
    }
}
struct Leftover(Child);
impl Leftover {
    fn new() -> (Self, ProcessMark) {
        let child = Command::new(std::env::current_exe().unwrap()).args(["--exact", "leftover_child_process", "--nocapture"])
            .env("SW_TEST_SHARE_LEFTOVER", "1").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let mark = ProcessMark::of(&child).unwrap();
        (Self(child), mark)
    }
    fn alive(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}
impl Drop for Leftover {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Ended {
    fn children(&self, text: &str) {
        fs::write(self.base().join("a".repeat(32)).join("processes.ndjson"), text).unwrap();
    }
}
fn child(mark: &ProcessMark) -> String {
    format!("{}\n", json!({"role":"serialwrapd","pid":mark.pid,"created":mark.created,"image":mark.image}))
}
/// 只終止建立時間與映像路徑都相同的行程；證明不了就全部保留並說明。
#[test]
fn stop_after_a_crash_ends_only_processes_proven_to_belong_to_the_share() {
    // 仍在執行的同一個行程：結束它，再依選擇處置紀錄。
    let ended = Ended::new();
    let (mut left, mark) = Leftover::new();
    ended.children(&child(&mark));
    let out = ended.at("rx.log");
    let (code, answer) = ended.stop(0, &["--keep-log", out.to_str().unwrap()]);
    assert_eq!((code, &answer["log"]), (0, &json!(out)), "{answer}");
    assert!(!left.alive() && ended.saved("rx.log") && ended.clean());
    // 重開機或 pid 被重用：原本的行程已不在，現在使用這個 pid 的行程不能動。
    let ended = Ended::new();
    let (mut other, mark) = Leftover::new();
    ended.children(&child(&ProcessMark { created: mark.created + 1, ..mark.clone() }));
    assert_eq!(ended.stop(0, &["--discard-log"]).0, 0);
    assert!(other.alive() && ended.clean());
    // 無法證明：不終止、不刪除，連明確指定丟棄也一樣。
    let ended = Ended::new();
    ended.children(&child(&ProcessMark { image: format!("{}x", mark.image), ..mark.clone() }));
    for args in [&["--discard-log"][..], &["--keep-log", out.to_str().unwrap()], &[]] {
        let (code, answer) = ended.stop(0, args);
        assert_eq!((code, &answer["error_code"]), (1, &json!("SHARE_CLEANUP_PENDING")), "{answer}");
        assert!(answer["message"].as_str().unwrap().contains(&mark.pid.to_string()), "要指出是哪個行程：{answer}");
        assert!(other.alive() && ended.source());
    }
    // 使用者自行結束那個行程之後，同一個命令就能做完。
    drop(other);
    assert_eq!(ended.stop(0, &["--discard-log"]).0, 0);
    assert!(ended.clean());
}
/// 重開機後同一個 pid 可能屬於系統服務，目前使用者無權查看；原本的行程不可能還在，補清不得一直被擋住。
/// 一般使用者無權查看的固定行程：Linux 為 pid 1，Windows 為 pid 4；在另一個平台不存在也同樣算已結束。
#[test]
fn stop_after_a_reboot_is_not_blocked_by_a_system_process_reusing_the_pid() {
    let rows: String = [1, 4].map(|pid| child(&ProcessMark { pid, created: u64::MAX, image: "serialwrapd".into() })).concat();
    for keep in [true, false] {
        let ended = Ended::new();
        ended.children(&rows);
        let out = ended.at("rx.log");
        let args = if keep { vec!["--keep-log", out.to_str().unwrap()] } else { vec!["--discard-log"] };
        let (code, answer) = ended.stop(0, &args);
        assert_eq!(code, 0, "{answer}");
        assert!(ended.clean() && ended.saved("rx.log") == keep);
    }
}
#[test]
fn stop_after_a_crash_keeps_everything_when_the_process_record_is_unreadable() {
    let ended = Ended::new();
    let (mut other, mark) = Leftover::new();
    for bad in ["{}\n", "x\n", "{\"role\":\"serialwrapd\",\"pid\":0,\"created\":1,\"image\":\"x\"}\n"] {
        ended.children(&format!("{}{bad}", child(&mark)));
        assert_eq!(ended.stop(0, &["--discard-log"]).0, 1, "{bad}");
        assert!(ended.source() && other.alive(), "{bad}：先看完整份記錄才決定要不要動手");
    }
    // 寫到一半的最後一列代表那個行程從未開始受管理，由作業系統隨 supervisor 一起結束。
    ended.children("{\"role\":\"serialwrapd\",\"pi");
    assert_eq!(ended.stop(0, &["--discard-log"]).0, 0);
    assert!(ended.clean());
}
/// 讓檔案刪不掉，直到回傳值被釋放：Windows 由另一個 handle 占住；Linux 沒有這種鎖，以不可寫的目錄代替。
#[cfg(all(test, windows))]
fn occupy(path: &Path) -> Option<fs::File> {
    Some(sw_pal::share_host::open_pinned(path).unwrap())
}
#[cfg(all(test, unix))]
fn occupy(path: &Path) -> Option<Writable> {
    let dir = path.parent().unwrap().to_path_buf();
    let mut mode = fs::metadata(&dir).unwrap().permissions();
    let before = mode.clone();
    mode.set_readonly(true);
    fs::set_permissions(&dir, mode).unwrap();
    let held = Writable(dir.clone(), before);
    // root 不受目錄權限限制，無法模擬。
    fs::File::create(dir.join("probe")).is_err().then_some(held)
}
#[cfg(all(test, unix))]
struct Writable(PathBuf, fs::Permissions);
#[cfg(all(test, unix))]
impl Drop for Writable {
    fn drop(&mut self) {
        fs::set_permissions(&self.0, self.1.clone()).unwrap();
        let _ = fs::remove_file(self.0.join("probe"));
    }
}
#[test]
fn stop_after_a_crash_resumes_once_an_occupied_file_is_released() {
    for (name, keep) in [("wal/raw.wal.ndjson", true), ("wal/raw.wal.ndjson", false), ("config/config.yaml", true), ("config/config.yaml", false)] {
        let ended = Ended::new();
        let out = ended.at("rx.log");
        let args = if keep { vec!["--keep-log", out.to_str().unwrap()] } else { vec!["--discard-log"] };
        let Some(held) = occupy(&ended.base().join("a".repeat(32)).join("daemon").join(name)) else { return };
        for _ in 0..2 {
            let (code, answer) = ended.stop(0, &args);
            assert_eq!((code, &answer["error_code"]), (1, &json!("SHARE_CLEANUP_PENDING")), "{name} {answer}");
            let file = Path::new(name).file_name().unwrap().to_str().unwrap();
            assert!(answer["message"].as_str().unwrap().contains(file), "要指出被占住的檔案：{answer}");
            assert!(!keep || ended.saved("rx.log"), "{answer}");
        }
        drop(held);
        let (code, answer) = ended.stop(0, &args);
        assert_eq!((code, answer["log"].is_null()), (0, !keep), "{answer}");
        assert!(ended.clean() && ended.saved("rx.log") == keep);
    }
}
/// 停止命令等鎖時，要停的那一場可能已經結束，之後又開始並結束了另一場。
/// 拿到鎖的停止命令只能處置它當初要停的那一場；下一場的記錄與 RX 都不能動。
#[cfg(all(test, unix))]
#[test]
fn stop_that_gets_the_lock_late_never_touches_the_next_share() {
    use std::io::Write;
    let signal = |child: &Child, name: &str| assert!(Command::new("kill").args([name, &child.id().to_string()]).status().unwrap().success());
    for answered in [true, false] {
        for choice in ["--discard-log", "--keep-log", ""] {
            let place = format!("要停的那一場{}回覆，選項 {choice:?}", if answered { "有" } else { "沒有" });
            // 測試扮演 A：持有鎖，並在控制通道上收到停止要求。
            let ended = Ended::new();
            let held = sw_pal::native_client().fs.file_lock_exclusive(&ended.base().join("lock"), false).unwrap();
            let own = ended.base().join("a".repeat(32));
            let mut control = sw_pal::share_host::ControlListener::bind(&own, &"a".repeat(32)).unwrap();
            let out = ended.at("rx.log");
            let args = match choice { "" => vec![], "--keep-log" => vec![choice, out.to_str().unwrap()], _ => vec![choice] };
            let stop = ended.command(0, "stop").args(&args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            let mut asked = std::io::BufReader::new(control.accept().unwrap());
            let mut line = String::new();
            asked.read_line(&mut line).unwrap();
            assert!(line.contains("\"op\":\"stop\""), "{line}");
            // 停止命令正在等回覆；趁它停住時換場，再讓它拿到鎖。
            signal(&stop, "-STOP");
            if answered {
                writeln!(asked.get_mut(), "{}", json!({"ok":true})).unwrap();
            }
            drop((asked, control));
            fs::remove_dir_all(&own).unwrap();
            Ended::record(&ended.base(), "b");
            drop(held);
            signal(&stop, "-CONT");

            let done = stop.wait_with_output().unwrap();
            let (answer, text) = (String::from_utf8(done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap());
            assert!(Ended::source_of(&ended.base(), "b"), "{place}：刪掉了下一場的 RX：{answer}{text}");
            let journal: Value = serde_json::from_slice(&fs::read(ended.base().join("journal.json")).unwrap()).unwrap();
            assert_eq!((&journal["generation"], &journal["exported"]), (&json!("b".repeat(32)), &Value::Null), "{place}：{answer}{text}");
            assert!(!out.exists(), "{place}：不得把下一場的 RX 當成這一場匯出");
            assert_eq!((done.status.code(), serde_json::from_str::<Value>(&answer).unwrap()), (Some(0), json!({"ok":true})), "{place}：{text}");
            assert!(text.contains("另一場"), "{place}：要說明沒有處置的是另一場：{text}");
            // 舊版的回覆沒有 `com`；那一場的記錄寫著 COM5，不得說成還沒開啟任何 COM。
            assert!(!text.contains("沒有開啟任何 COM"), "{place}：{text}");
            assert_eq!(text.contains("正在撤銷授權並釋放 COM"), answered, "{place}：{text}");
            // 下一場的 RX 由之後的停止命令處置。
            assert_eq!(ended.stop(0, &["--discard-log"]).0, 0);
            assert!(ended.clean());
        }
    }
}
/// 等待期間已經換成另一場而且它正在執行：不停止它、不動它的紀錄，也不能回報成功。
#[cfg(all(test, unix))]
#[test]
fn stop_never_reports_success_while_another_share_is_running() {
    let ended = Ended::new();
    let held = sw_pal::native_client().fs.file_lock_exclusive(&ended.base().join("lock"), false).unwrap();
    let mut control = sw_pal::share_host::ControlListener::bind(&ended.base().join("a".repeat(32)), &"a".repeat(32)).unwrap();
    let stop = ended.command(0, "stop").arg("--discard-log").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut asked = std::io::BufReader::new(control.accept().unwrap());
    asked.read_line(&mut String::new()).unwrap();
    // 已收到對第一場的停止要求；鎖一直有人持有，記錄換成下一場。
    Ended::record(&ended.base(), "b");
    drop((asked, control));
    let done = stop.wait_with_output().unwrap();
    let answer: Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!((done.status.code(), &answer["error_code"]), (Some(1), &json!("SHARE_CLEANUP_PENDING")), "{answer}");
    assert!(answer["message"].as_str().unwrap().contains("另一場"), "{answer}");
    assert!(Ended::source_of(&ended.base(), "b"));
    drop(held);
}
/// 有人持有鎖時，狀態只說證明得了的事；放開之後，記錄就是全部的事實。
#[test]
fn status_never_guesses_who_is_holding_the_share() {
    let idle = json!({"ok":true,"active":false,"log_pending":false});
    let pending = json!({"ok":true,"active":false,"log_pending":true,"com":"COM5"});
    // 記錄裡的 COM、隔離 daemon 是否啟動過（留有 WAL）、控制通道是否還有人；持有期間說得準的結果、放開之後的結果。
    let cases = [
        ("還沒寫下記錄", None, false, false, None, &idle),
        ("還沒選定 COM", Some(""), false, false, None, &idle),
        ("剛寫下記錄，通道還沒建立", Some("COM5"), false, false, None, &pending),
        ("通道還在，但沒有回答", Some("COM5"), true, true, None, &pending),
        ("分享已經不在，由別的命令持有鎖", Some("COM5"), true, false, Some(&pending), &pending),
    ];
    std::thread::scope(|scope| {
        for (case, com, daemon, channel, held, free) in cases {
            scope.spawn(move || {
                let (ended, generation) = Ended::distinct();
                let own = ended.base().join(&generation);
                match com {
                    None => fs::remove_file(ended.base().join("journal.json")).unwrap(),
                    Some(com) => fs::write(ended.base().join("journal.json"), json!({"generation":generation,"com":com}).to_string()).unwrap(),
                }
                if !daemon {
                    fs::remove_dir_all(own.join("daemon/wal")).unwrap();
                }
                let control = channel.then(|| sw_pal::share_host::ControlListener::bind(&own, &generation).unwrap());
                let lock = sw_pal::native_client().fs.file_lock_exclusive(&ended.base().join("lock"), false).unwrap();
                let ask = || {
                    let done = ended.command(0, "status").output().unwrap();
                    (done.status.code(), serde_json::from_slice::<Value>(&done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap())
                };
                let (code, answer, log) = ask();
                match held {
                    Some(sure) => assert_eq!((code, &answer), (Some(0), sure), "{case}"),
                    None => assert_eq!((code, &answer["error_code"]), (Some(1), &json!("SHARE_CLEANUP_PENDING")), "{case}：{answer}"),
                }
                assert!(log.contains("另一個命令"), "{case}：{log}");
                drop((lock, control));
                let (code, answer, _) = ask();
                assert_eq!((code, &answer), (Some(0), free), "{case}，放開之後");
            });
        }
    });
}
/// 有人短暫持有鎖，在狀態查詢讀過記錄之後才放開：放開之後的記錄就是答案，不能說還有別的命令在處理。
#[test]
fn status_answers_from_the_record_once_a_brief_holder_lets_go() {
    let idle = json!({"ok":true,"active":false,"log_pending":false});
    let pending = json!({"ok":true,"active":false,"log_pending":true,"com":"COM5"});
    // 是否留有 WAL、持有者放開之前是否已經處置完、放開之後的結果。
    let cases = [("建立 WAL 之前就中止", false, false, &pending), ("留有 WAL", true, false, &pending), ("持有者處置完才放開", true, true, &idle)];
    std::thread::scope(|scope| {
        for (case, daemon, settled, want) in cases {
            scope.spawn(move || {
                let (ended, generation) = Ended::distinct();
                if !daemon {
                    fs::remove_dir_all(ended.base().join(generation).join("daemon/wal")).unwrap();
                }
                let brief = sw_pal::native_client().fs.file_lock_exclusive(&ended.base().join("lock"), false).unwrap();
                let mut command = ended.command(0, "status");
                let pause = Pause::new(ended.0.path());
                let mut status = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
                pause.reached(&mut status);
                if settled {
                    Home::open(&ended.base()).unwrap().finish(&LogChoice::Discard).unwrap();
                }
                drop(brief);
                pause.resume();
                let done = status.wait_with_output().unwrap();
                let (answer, log) = (serde_json::from_slice::<Value>(&done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap());
                assert_eq!((done.status.code(), &answer, log.as_str()), (Some(0), want, ""), "{case}");
            });
        }
    });
}
/// 記錄讀不懂時不能說沒有分享，也不能動它的紀錄；不論當時有沒有人持有鎖。
#[test]
fn an_unreadable_record_is_never_reported_as_no_share() {
    for held in [false, true] {
        let ended = Ended::new();
        fs::write(ended.base().join("journal.json"), "{").unwrap();
        let _lock = held.then(|| sw_pal::native_client().fs.file_lock_exclusive(&ended.base().join("lock"), false).unwrap());
        for args in [&["status"][..], &["stop"], &["stop", "--discard-log"]] {
            let done = ended.command(0, args[0]).args(&args[1..]).output().unwrap();
            let answer: Value = serde_json::from_slice(&done.stdout).unwrap();
            assert_eq!((done.status.code(), &answer["error_code"]), (Some(1), &json!("SHARE_CLEANUP_PENDING")), "{args:?}：{answer}");
            assert!(answer["message"].as_str().unwrap().contains(ended.base().join("journal.json").to_str().unwrap()), "{args:?}：{answer}");
            assert!(ended.source(), "{args:?}：{answer}");
        }
    }
}
/// 連有沒有分享都看不到時，不得說已停止或沒有分享，也不得動裡面的紀錄。
#[cfg(all(test, unix))]
#[test]
fn a_place_that_cannot_be_checked_is_never_reported_as_no_share() {
    // 路徑被一般檔案占住時，任何使用者都查不到；沒有權限的情況 root 不受限制，只有一般使用者能模擬。
    for no_permission in [false, true] {
        let ended = Ended::new();
        let shut = ended.at("shut");
        let mode = |mode: &str| assert!(Command::new("chmod").arg(mode).arg(&shut).status().unwrap().success());
        let kept = if no_permission {
            fs::create_dir(&shut).unwrap();
            fs::rename(ended.base(), shut.join("work")).unwrap();
            shut.join("work")
        } else {
            fs::write(&shut, "").unwrap();
            ended.base()
        };
        for (action, args) in [("status", &[][..]), ("stop", &["--discard-log"]), ("stop", &[])] {
            let mut command = ended.command(0, action);
            let mut site: Value = serde_json::from_slice(&fs::read(ended.at("site.json")).unwrap()).unwrap();
            site["base"] = json!(shut.join("work"));
            fs::write(ended.at("site.json"), site.to_string()).unwrap();
            if no_permission {
                mode("000");
            }
            let seen = fs::symlink_metadata(shut.join("work")).is_ok();
            let done = command.args(args).output().unwrap();
            if no_permission {
                mode("700");
            }
            if seen {
                assert!(no_permission, "這個障礙對任何使用者都要成立");
                return;
            }
            let answer: Value = serde_json::from_slice(&done.stdout).unwrap();
            assert_eq!((done.status.code(), &answer["error_code"]), (Some(1), &json!("SHARE_CLEANUP_PENDING")), "{action} {args:?}：{answer}");
            assert!(answer["message"].as_str().unwrap().contains(shut.to_str().unwrap()), "要指出是哪個位置：{answer}");
            assert!(Ended::source_of(&kept, "a"), "{action} {args:?}：{answer}");
        }
    }
}
/// 上一場沒有清完，直接再開一場：留下的行程要先結束，才會碰 COM。
#[test]
fn share_after_a_crash_first_ends_leftovers_of_the_previous_share() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json"]);
    share.invitation();
    share.child.kill().unwrap();
    share.child.wait().unwrap();
    site.everything_ended();
    let journal: Value = serde_json::from_slice(&fs::read(site.at("work/journal.json")).unwrap()).unwrap();
    let work = site.at("work").join(journal["generation"].as_str().unwrap());
    // 正常啟動時就要記下兩個子程序。
    let record = fs::read_to_string(work.join("processes.ndjson")).unwrap();
    let roles: Vec<_> = record.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["role"].as_str().unwrap().to_string()).collect();
    assert_eq!(roles, ["serialwrapd", "cloudflared"]);
    let (mut left, mark) = Leftover::new();
    fs::write(work.join("processes.ndjson"), format!("{record}{}", child(&mark))).unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert_eq!((code, out.contains("SHARE_CLEANUP_PENDING")), (1, true), "RX 尚未處置：{out}");
    assert!(!left.alive());
    assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
}
/// 分享在啟動、執行與收尾的每一個步驟之後被終止：子程序都要跟著結束，再執行一次 stop 就能清乾淨。
#[test]
fn share_killed_at_any_step_leaves_no_process_and_is_cleaned_by_the_next_stop() {
    let site = Site::new();
    let (mut before, mut after) = (0, 0);
    for step in 1.. {
        site.die_after(step);
        let mut share = site.share(&["COM5", "--json", "--discard-log"]);
        let mut line = String::new();
        share.out.read_line(&mut line).unwrap();
        site.die_after(0);
        if line.is_empty() { before += 1 } else { after += 1 }
        let stopped = site.json(&["stop", "--discard-log"]);
        let (code, _, log) = share.finish();
        assert_eq!(stopped["ok"], true, "第 {step} 步：{log}");
        site.everything_ended();
        let left: Vec<_> = files(&site.at("work")).into_iter().filter(|p| p.file_name().unwrap() != "lock").collect();
        assert!(left.is_empty(), "第 {step} 步之後留下 {left:?}");
        if code != Some(DIED) {
            assert!(!line.is_empty() && code == Some(0), "{log}");
            break;
        }
    }
    assert!(before >= 7, "建立記錄、目錄、啟動與記下子程序都要能在中間中止；目前只有 {before} 步");
    assert!(after >= 1);
}
#[test]
fn share_refuses_a_log_destination_inside_its_own_work_directory_before_opening_any_port() {
    let site = Site::new();
    // 先跑過一次失敗的分享，讓工作目錄存在。
    assert!(site.run(&["COM9"]).1.contains("DEVICE_NOT_FOUND"));
    let inside = site.at("work/saved.log");
    let mut share = site.share(&["COM5", "--json", "--keep-log", inside.to_str().unwrap()]);
    let answer = share.invitation();
    assert_eq!((&answer["ok"], &answer["error_code"]), (&json!(false), &json!("INVALID_ARGS")));
    assert_eq!(share.finish().0, Some(2));
    assert!(site.daemons().is_empty(), "不得啟動 daemon，也就不會開 COM");
    assert!(!inside.exists());
}
#[test]
fn failures_before_publishing_release_everything_and_are_distinguishable() {
    let site = Site::new();
    fs::write(site.at("bin/no-tunnel"), "").unwrap();
    let (code, out, log) = site.run(&["COM5", "--json", "--discard-log"]);
    assert_eq!(code, 1);
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["error_code"], "SHARE_PROVIDER_UNAVAILABLE", "{log}");
    assert!(!out.contains("sw1:") && !log.contains("sw1:"));
    site.everything_ended();
    assert_eq!(site.daemons().len(), 1);

    site.describe(&"0".repeat(64));
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert_eq!((code, out.contains("SHARE_INTEGRITY_FAILED")), (1, true), "{out}");
    fs::remove_file(site.at("bin").join(format!("cloudflared{}", suffix()))).unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert_eq!((code, out.contains("SHARE_PROVIDER_UNAVAILABLE")), (1, true), "{out}");
    fs::write(site.at("config.yaml"), "windows:\n  exclude_coms: [COM5]\n").unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert_eq!((code, out.contains("SHARE_DEVICE_EXCLUDED")), (1, true), "{out}");
    for (args, wanted) in [(&["COM9"][..], "DEVICE_NOT_FOUND"), (&["COM8", "--profile", "shell"], "INVALID_ARGS"), (&[], "INVALID_ARGS")] {
        let (_, out, _) = site.run(args);
        assert!(out.contains(wanted), "{args:?} {out}");
    }
    assert_eq!(site.daemons().len(), 1, "以上失敗都不得啟動 daemon，也就不會開 COM");
    assert_eq!(site.json(&["status"])["log_pending"], false, "沒有 RX 的失敗不留下待處置紀錄");
}
/// 安裝版的程式目錄有完整性清單，不能放額外的檔案；核對過的隧道程式改放分享工作目錄。
#[test]
fn provider_may_be_placed_in_the_private_work_directory_instead_of_the_program_directory() {
    let site = Site::new();
    let name = format!("cloudflared{}", suffix());
    let (beside, placed) = (site.at("bin").join(&name), site.at("work").join(&name));
    sw_pal::share_host::owner_dir(&site.at("work")).unwrap();
    fs::copy(&beside, &placed).unwrap();
    fs::remove_file(&beside).unwrap();
    fs::write(site.at("work").join("plan.json"), json!({"com":"COM5"}).to_string()).unwrap();
    let mut described: Value = serde_json::from_slice(&fs::read(site.at("site.json")).unwrap()).unwrap();
    described["public"] = json!(site.at("work/public"));
    fs::write(site.at("site.json"), described.to_string()).unwrap();
    let mut share = site.share(&["COM5", "--json"]);
    assert_eq!(share.invitation()["ok"], true);
    site.json(&["stop", "--discard-log"]);
    assert_eq!(share.finish().0, Some(0));
    assert!(placed.exists(), "使用者放置的檔案不隨清理移除");
    // 內容不符時一樣不執行、也不開 COM；兩處都沒有時說明可以放在哪裡。
    fs::write(&placed, b"other").unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert!(code == 1 && out.contains("SHARE_INTEGRITY_FAILED"), "{out}");
    fs::remove_file(&placed).unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert!(code == 1 && out.contains("SHARE_PROVIDER_UNAVAILABLE"), "{out}");
    let message = serde_json::from_str::<Value>(&out).unwrap()["message"].as_str().unwrap().to_string();
    assert!(message.contains(beside.to_str().unwrap()) && message.contains(placed.to_str().unwrap()), "{message}");
    assert_eq!(site.daemons().len(), 1, "失敗的兩次都沒有啟動 daemon");
}
#[test]
fn busy_com_waits_then_shares_and_same_board_keeps_console_url() {
    let site = Site::new();
    fs::write(site.at("bin/hold"), "").unwrap();
    let mut share = site.share(&["COM5", "--profile", "op3-template", "--json", "--discard-log"]);
    let log = share.log.clone();
    eventually("顯示正在等候", || log.lock().unwrap().contains("COM5 尚無法獨占"));
    assert_eq!(site.json(&["status"])["phase"], "waiting");
    assert!(!site.events().iter().any(|e| e.starts_with("tunnel ")), "取得 COM 之前不得建立公開入口");
    fs::remove_file(site.at("bin/hold")).unwrap();
    let invitation = share.invitation();
    let first = banner(&invitation["console_url"]);
    fs::write(site.at("bin/daemon-exit"), "").unwrap();
    eventually("同一塊板重新接上", || site.daemons().len() == 2 && site.json(&["status"])["phase"] == "sharing");
    let second = banner(&invitation["console_url"]);
    assert!(second.starts_with("board ") && second != first, "固定入口接到新的 daemon：{first} {second}");
    let (_, code) = code_of(&invitation);
    let mut remote = dial(&site, &code).unwrap();
    let claim = json!({"method":"claim","params":{"share_id":code.share_id,"invite":code.invite,"resume_secret":"c".repeat(64)}});
    assert_eq!(remote.call(claim).unwrap()["ok"], true, "同一場授權沿用");
    // 換成另一塊板：不重新開 COM，也不沿用授權。
    site.board("BOARD-B02");
    fs::write(site.at("bin/daemon-exit"), "").unwrap();
    eventually("回報 daemon 已退出", || site.json(&["status"])["phase"] == "daemon_down");
    assert_eq!(remote.call(json!({"method":"session.list","params":{}})).unwrap()["error_code"], "SHARE_DAEMON_DOWN");
    assert_eq!(site.daemons().len(), 2);
    assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
    let (exit, _, log) = share.finish();
    assert_eq!(exit, Some(1), "{log}");
    site.everything_ended();
}
/// 登錄讀不到不等於換了板子：一樣不沿用授權，但要說出真正的原因，使用者才知道該重試而不是檢查接線。
/// 身分讀不到：不能證明是同一塊，立即停止重建。
#[test]
fn an_unreadable_registry_is_never_described_as_another_board_while_sharing() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    assert_eq!(share.invitation()["ok"], true);
    let log = share.log.clone();
    let phase = || site.json(&["status"])["phase"].clone();
    site.unreadable("devices");
    fs::write(site.at("bin/daemon-exit"), "").unwrap();
    eventually("停止重建", || phase() == "daemon_down");
    assert_eq!(site.daemons().len(), 1, "核對不了身分就不得重新開埠");
    assert!(log.lock().unwrap().contains("讀不到裝置的登錄資料") && !log.lock().unwrap().contains("同一個裝置"), "{}", log.lock().unwrap());
    assert_eq!(site.json(&["stop"])["ok"], true);
    assert_eq!(share.finish().0, Some(1));
}
/// 清單讀不到：裝置可能還在，繼續等；恢復後照常接回，一直讀不到才以這個原因結束。
#[test]
fn an_unreadable_port_list_is_waited_for_and_then_named_as_the_reason() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    assert_eq!(share.invitation()["ok"], true);
    let log = share.log.clone();
    let phase = || site.json(&["status"])["phase"].clone();
    site.unreadable("list");
    fs::write(site.at("bin/daemon-exit"), "").unwrap();
    eventually("正在確認裝置", || phase() == "reconnecting");
    site.unreadable("");
    eventually("接回同一塊板", || phase() == "sharing" && site.daemons().len() == 2);
    site.unreadable("list");
    fs::write(site.at("bin/daemon-exit"), "").unwrap();
    eventually("正在確認裝置", || phase() == "reconnecting");
    fs::write(site.at("bin/clock"), "3600").unwrap();
    eventually("停止等待", || phase() == "daemon_down");
    assert!(log.lock().unwrap().contains("讀不到序列埠清單") && !log.lock().unwrap().contains("沒有在期限內回來"), "{}", log.lock().unwrap());
    assert_eq!(site.json(&["stop"])["ok"], true);
    assert_eq!(share.finish().0, Some(1));
}
#[test]
fn an_unreadable_registry_is_never_described_as_another_board_before_publishing() {
    let site = Site::new();
    fs::write(site.at("bin/hold"), "").unwrap();
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    eventually("隔離 daemon 已啟動", || site.daemons().len() == 1);
    site.unreadable("devices");
    fs::remove_file(site.at("bin/hold")).unwrap();
    let answer = share.invitation();
    let message = answer["message"].as_str().unwrap();
    assert_eq!(answer["error_code"], "SHARE_DEVICE_EXCLUDED", "{answer}");
    assert!(message.contains("讀不到裝置的登錄資料") && !message.contains("不同"), "{message}");
    assert_eq!(share.finish().0, Some(1));
    assert!(site.public().is_none());
}
/// 選定的 COM 正被占用的一場分享；`answer` 是占用者查詢的回答。
fn occupied(answer: &str) -> (Site, Share) {
    let site = Site::new();
    fs::write(site.at("bin/hold"), "").unwrap();
    fs::write(site.at("bin/holders"), answer).unwrap();
    let share = site.share(&["COM5", "--profile", "op3-template", "--json", "--discard-log"]);
    (site, share)
}
fn told(share: &Share) -> Vec<String> {
    share.log.lock().unwrap().lines().filter(|l| l.contains("尚無法獨占")).map(str::to_string).collect()
}
#[test]
fn a_busy_com_names_its_proven_holder_and_is_taken_over_after_release() {
    let (site, mut share) = occupied("[{\"pid\":4242,\"name\":\"ttermpro.exe\"}]\n");
    eventually("說明占用者", || !told(&share).is_empty());
    assert!(told(&share)[0].contains("COM5 尚無法獨占，持有者是 ttermpro.exe（pid 4242）。"), "{:?}", told(&share));
    // 查詢只針對所選的 COM；本次分享自己的行程不算占用者。
    let lookups = site.lookups();
    assert_eq!(lookups.len(), 1);
    let daemon = files(&site.at("bin")).iter().find_map(|p| p.file_name()?.to_str()?.strip_prefix("serialwrapd.")?.strip_suffix(".json")?.parse::<u32>().ok()).unwrap();
    assert_eq!(lookups[0].2, json!({"com":"COM5","ours":[share.child.id(), daemon]}));
    fs::remove_file(site.at("bin/hold")).unwrap();
    assert_eq!(share.invitation()["ok"], true, "放開後自動接手，不必重新執行");
    assert_eq!(site.daemons().len(), 1);
    assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
    let (exit, _, log) = share.finish();
    assert_eq!((exit, log.matches("尚無法獨占").count()), (Some(0), 1), "{log}");
    site.everything_ended();
}
/// 真的行程與真的輸出 pipe：daemon 說完占用就結束，supervisor 來不及看到它還活著的樣子。
#[test]
fn a_daemon_that_exits_right_after_reporting_a_busy_com_still_gets_its_holder_named() {
    let site = Site::new();
    fs::write(site.at("bin/busy-exit"), "").unwrap();
    fs::write(site.at("bin/holders"), "[{\"pid\":4242,\"name\":\"ttermpro.exe\"}]\n").unwrap();
    let mut share = site.share(&["COM5", "--profile", "op3-template", "--json", "--discard-log"]);
    let answer = share.invitation();
    assert_eq!(answer["error_code"], "SHARE_DAEMON_DOWN", "{answer}");
    assert!(answer.to_string().contains("請先關閉占用的程式再重新分享"), "{answer}");
    let (exit, _, log) = share.finish();
    assert_eq!((exit, log.matches("尚無法獨占").count()), (Some(1), 1), "{log}");
    assert!(log.contains("COM5 尚無法獨占，持有者是 ttermpro.exe（pid 4242）。"), "{log}");
    assert_eq!((site.daemons().len(), site.lookups().len()), (1, 1));
    assert!(site.public().is_none(), "沒有取得 COM，不得建立公開入口");
    site.everything_ended();
}
/// 查詢程式壞掉或不在時，分享照常等候；看不懂的回答不得變成某個程式的名稱。
#[test]
fn an_unusable_holder_answer_is_reported_as_unknown() {
    let endless = "x".repeat(300_000);
    for answer in ["", "不是 JSON\n", "{}\n", "[{\"pid\":\"4242\",\"name\":\"a.exe\"}]\n", "[{\"pid\":4242,\"name\":\"\"}]\n", "[]\n", &endless] {
        let (site, share) = occupied(answer);
        eventually("說明占用者", || !told(&share).is_empty());
        assert!(told(&share)[0].contains("持有者未知"), "{:?}", told(&share));
        assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
        assert_eq!(share.finish().0, Some(130));
        site.everything_ended();
    }
    let site = Site::new();
    fs::write(site.at("bin/hold"), "").unwrap();
    fs::remove_file(site.at("bin").join(format!("serialwrap-share{}", suffix()))).unwrap();
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    eventually("說明占用者", || told(&share).iter().any(|l| l.contains("持有者未知")));
    fs::remove_file(site.at("bin/hold")).unwrap();
    assert_eq!(share.invitation()["ok"], true);
    assert_eq!(site.json(&["stop"])["ok"], true);
    assert_eq!(share.finish().0, Some(0));
}
/// 查詢永遠沒有回答：逾時就放棄並結束查詢行程；分享的停止與被終止也都不會留下它。
#[test]
fn a_stuck_holder_lookup_is_ended_and_never_holds_up_the_share() {
    for end in ["timeout", "stop", "kill"] {
        let site = Site::new();
        for flag in ["hold", "holders-stuck"] {
            fs::write(site.at("bin").join(flag), "").unwrap();
        }
        let mut share = site.share(&["COM5", "--json", "--discard-log"]);
        eventually("查詢已開始", || site.lookups().len() == 1);
        assert_eq!(site.json(&["status"])["phase"], "waiting", "還在查的時候就看得出正在等候");
        let (port, ..) = site.lookups()[0];
        let ended = || std::net::TcpStream::connect(port).is_err();
        assert!(!ended() && told(&share).is_empty());
        match end {
            "timeout" => {
                fs::write(site.at("bin/clock"), "6").unwrap();
                eventually("放棄查詢", || told(&share).iter().any(|l| l.contains("持有者未知")));
                eventually("查詢行程已結束", ended);
                fs::remove_file(site.at("bin/hold")).unwrap();
                assert_eq!(share.invitation()["ok"], true, "放棄查詢不影響接手");
                assert_eq!(site.json(&["stop"])["ok"], true);
                assert_eq!(share.finish().0, Some(0));
            }
            "stop" => {
                assert_eq!(site.json(&["stop"])["ok"], true);
                assert_eq!(share.finish().0, Some(130));
            }
            _ => {
                share.child.kill().unwrap();
                share.child.wait().unwrap();
                site.everything_ended();
                assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
            }
        }
        site.everything_ended();
    }
}
/// 查詢入口本身：不是給使用者的命令，只回一行清單；證明不了任何占用者時是空清單。
#[test]
fn the_holder_lookup_entry_answers_with_a_list_only() {
    let run = |input: &str| {
        let program = built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share"));
        let mut child = Command::new(program).arg("port-holders").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), input.as_bytes()).unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    };
    assert_eq!(run("{\"com\":\"COM250\",\"ours\":[]}\n"), "[]\n");
    for bad in ["", "{\n", "{\"com\":\"../x\",\"ours\":[]}\n"] {
        assert_eq!(run(bad), "[]\n", "{bad:?}");
    }
    let (_, help, _) = Site::new().run(&["--help"]);
    assert!(!help.contains("port-holders"));
}
#[test]
fn stop_never_sends_anything_to_whoever_took_over_the_old_daemon_port() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    share.invitation();
    site.board("BOARD-B02");
    fs::write(site.at("bin/daemon-exit"), "").unwrap();
    eventually("回報 daemon 已退出", || site.json(&["status"])["phase"] == "daemon_down");
    // 另一個程式接手了已結束 daemon 的埠，例如使用者的正式 daemon。
    let other = std::net::TcpListener::bind(site.daemons()[0]).unwrap();
    other.set_nonblocking(true).unwrap();
    assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
    share.finish();
    while let Ok((socket, _)) = other.accept() {
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut line = String::new();
        let _ = std::io::BufReader::new(socket).read_line(&mut line);
        assert_eq!(line, "", "停止時不得送出任何內容給接手舊埠的其他程式");
    }
}

#[cfg(all(test, unix))]
mod signals {
    use super::*;
    fn interrupt(share: &Share) {
        assert!(Command::new("kill").args(["-INT", &share.child.id().to_string()]).status().unwrap().success());
    }
    #[test]
    fn ctrl_c_revokes_then_releases_and_reports_the_kept_log() {
        let site = Site::new();
        let kept = site.at("rx.log");
        let mut share = site.share(&["COM5", "--keep-log", kept.to_str().unwrap()]);
        let mut text = String::new();
        while !text.contains("停止：") {
            assert_ne!(share.out.read_line(&mut text).unwrap(), 0, "{text}");
        }
        for part in ["telnet://127.0.0.1:", "ttermpro.exe 127.0.0.1:", "serialwrap connect 'sw1:", "只能觀看"] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        interrupt(&share);
        let (exit, _, log) = share.finish();
        assert_eq!(exit, Some(0), "{log}");
        assert!(log.contains("rx.log"), "{log}");
        assert_eq!(fs::read(&kept).unwrap(), b"boot log\n");
        assert_eq!(site.events().last().map(String::as_str), Some("release gateway_open=false"));
        site.everything_ended();
    }
    #[test]
    fn ctrl_c_while_waiting_cancels_without_opening_the_tunnel() {
        let site = Site::new();
        fs::write(site.at("bin/hold"), "").unwrap();
        let share = site.share(&["COM5", "--json", "--discard-log"]);
        let log = share.log.clone();
        eventually("顯示正在等候", || log.lock().unwrap().contains("尚無法獨占"));
        interrupt(&share);
        let (exit, out, log) = share.finish();
        assert_eq!((exit, out.as_str()), (Some(130), ""), "{log}");
        assert!(!site.events().iter().any(|e| e.starts_with("tunnel ")));
        site.everything_ended();
    }
}

/// 只在原生 Windows 執行，不連外網。
///
/// ```text
/// $env:SW_TEST_SHARE_HOST_DIR = '<放三個 exe 的目錄>'
/// $env:SW_TEST_SERIALWRAPD = '<serialwrapd.exe>'; $env:SW_TEST_SERIALWRAP = '<serialwrap.exe>'
/// $env:SW_TEST_SHARE_E2E_DAEMON = '<share_e2e_daemon.exe>'
/// $env:SW_TEST_COM_PAIR = 'COM20:COM21'; $env:SW_TEST_CONSOLE_PAIR = 'COM22:COM23'
/// .\host_process.exe --ignored --test-threads=1 --nocapture cap_
/// ```
#[cfg(all(test, windows))]
mod native {
    use super::*;
    use std::{io::{Read, Write}, net::TcpStream};
    fn port(com: &str) -> fs::File {
        fs::OpenOptions::new().read(true).write(true).open(format!(r"\\.\{com}")).unwrap_or_else(|e| panic!("{com}：{e}"))
    }
    fn only_the_assigned_pairs() {
        assert_eq!(std::env::var("SW_TEST_COM_PAIR").unwrap(), "COM20:COM21", "本案只授權這一對");
        assert_eq!(std::env::var("SW_TEST_CONSOLE_PAIR").unwrap(), "COM22:COM23", "本案只授權這一對");
    }
    /// 由 `serialwrap share` 起到受邀端命令、固定 console 同步、`share stop`、COM 可重新獨占為止。
    /// `serialwrap.exe` 與 `serialwrapd.exe` 用正式建置；supervisor 是同一份程式的 `test-fakes` 建置，
    /// 隧道是本機替身，選埠與核對裝置時看的 COM 登錄來自 `ports.json`，所以不證明 supervisor 能讀真實登錄。
    /// COM21 端是假板子。
    /// 受邀端直接使用線上協定的 client：`serialwrap connect` 只在 WSL／Linux 執行，由 `end_to_end.rs` 涵蓋。
    /// 除了另一支的環境變數，另需 `SW_TEST_SERIALWRAP`（`serialwrap.exe`）。
    #[test]
    #[ignore = "cap:windows_com"]
    #[allow(non_snake_case)]
    fn cap_windows_com__share_runs_from_the_cli_to_the_released_port() {
        only_the_assigned_pairs();
        let site = Site::new();
        let cli = site.at("bin/serialwrap.exe");
        fs::copy(std::env::var_os("SW_TEST_SERIALWRAP").unwrap(), &cli).unwrap();
        fs::copy(std::env::var_os("SW_TEST_SERIALWRAPD").unwrap(), site.at("bin/serialwrapd.exe")).unwrap();
        fs::copy(built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share")), site.at("bin/serialwrap-share.exe")).unwrap();
        fs::write(site.at("ports.json"), json!({"COM20":""}).to_string()).unwrap();
        let board = board::Board::on_com("COM21");
        let during = || {
            drop(["COM22", "COM23"].map(port));
            assert!(fs::OpenOptions::new().read(true).write(true).open(r"\\.\COM20").is_err(), "分享期間 COM20 由隔離 daemon 獨占");
        };
        flow::share_from_start_to_released_port(&site, cli, "COM20", &board, &during, &|| drop(port("COM20")));
    }
    #[test]
    #[ignore = "cap:windows_com"]
    #[allow(non_snake_case)]
    fn cap_windows_com__real_daemon_opens_only_the_selected_port_and_releases_it() {
        only_the_assigned_pairs();
        let site = Site::new();
        fs::copy(std::env::var_os("SW_TEST_SERIALWRAPD").unwrap(), site.at("bin/serialwrapd.exe")).unwrap();
        fs::write(site.at("ports.json"), json!({"COM20":""}).to_string()).unwrap();
        let mut board = port("COM21");
        let mut share = site.share(&["COM20", "--json", "--discard-log"]);
        let invitation = share.invitation();
        assert_eq!((&invitation["com"], &invitation["capabilities"]["command"]), (&json!("COM20"), &json!(false)));
        // 其他埠仍可由別人獨占開啟，證明隔離 daemon 沒有持有它們；選定的埠則否。
        drop(["COM22", "COM23"].map(port));
        assert!(fs::OpenOptions::new().read(true).write(true).open(r"\\.\COM20").is_err());
        let mut console = TcpStream::connect(invitation["console_url"].as_str().unwrap().strip_prefix("telnet://").unwrap()).unwrap();
        console.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut seen = Vec::new();
        let mut buf = [0; 256];
        std::thread::sleep(Duration::from_millis(500));
        board.write_all(b"hello from board\r\n").unwrap();
        while !String::from_utf8_lossy(&seen).contains("hello from board") {
            let n = console.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            seen.extend_from_slice(&buf[..n]);
        }
        assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
        assert_eq!(share.finish().0, Some(0));
        drop(port("COM20"));
    }
    /// 只由下方測試以子程序執行，扮演占用 COM 的程式；直接跑整套時立即返回。stdin 關閉時放開並結束。
    #[test]
    fn port_holding_process() {
        if let Ok(com) = std::env::var("SW_TEST_SHARE_HOLD") {
            let _held = port(&com);
            println!("\nHOLDING");
            std::io::stdout().flush().unwrap();
            let _ = std::io::stdin().read(&mut [0]);
        }
    }
    /// 由另一個程式持有 COM20，確認已開啟才返回；附上它的檔名。
    /// 它結束前還要印測試結果，輸出的讀端要留到那時候，否則會因寫入失敗以 101 結束。
    fn hold_com20() -> (Child, impl BufRead, String) {
        let program = std::env::current_exe().unwrap();
        let mut holder = Command::new(&program).args(["--exact", "native::port_holding_process", "--nocapture"])
            .env("SW_TEST_SHARE_HOLD", "COM20").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut out = std::io::BufReader::new(holder.stdout.take().unwrap());
        assert!(out.by_ref().lines().map_while(Result::ok).any(|l| l == "HOLDING"));
        (holder, out, program.file_name().unwrap().to_string_lossy().into_owned())
    }
    /// 占用 COM20 的 `holder` 應該怎麼顯示。它沿用本測試的權杖：以 Windows 服務執行時（群組含 `S-1-5-6`）一律不指名。
    /// 由系統的 `whoami` 判斷，不沿用產品自己的判定。
    fn occupied_by(holder: &Child, name: &str) -> String {
        let whoami = Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\whoami.exe");
        let told = Command::new(whoami).args(["/groups", "/fo", "csv", "/nh"]).output().unwrap();
        let groups = String::from_utf8_lossy(&told.stdout);
        assert!(told.status.success() && groups.contains("\"S-1-1-0\""), "每個權杖都有 Everyone；沒有就是讀不懂：{groups}");
        if groups.contains("\"S-1-5-6\"") {
            return "COM20 尚無法獨占，持有者未知。".into();
        }
        format!("COM20 尚無法獨占，持有者是 {name}（pid {}）。", holder.id())
    }
    /// 正式 `serialwrapd` 遇到沒有 USB 身分的埠（com0com）被占用：說出占用者後結束，放開之後重新分享就可以用。
    /// 占用查詢、開埠與 daemon 都是真的；supervisor 看到的 COM 登錄來自 `ports.json`。
    #[test]
    #[ignore = "cap:windows_com"]
    #[allow(non_snake_case)]
    fn cap_windows_com__busy_port_without_usb_identity_names_its_holder_and_needs_a_new_share() {
        only_the_assigned_pairs();
        let site = Site::new();
        fs::copy(std::env::var_os("SW_TEST_SERIALWRAPD").unwrap(), site.at("bin/serialwrapd.exe")).unwrap();
        fs::copy(built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share")), site.at("bin/serialwrap-share.exe")).unwrap();
        fs::write(site.at("ports.json"), json!({"COM20":""}).to_string()).unwrap();
        let _board = board::Board::on_com("COM21");
        let (mut holder, _out, name) = hold_com20();
        let mut share = site.share(&["COM20", "--json", "--discard-log"]);
        let answer = share.invitation();
        assert_eq!(answer["error_code"], "SHARE_DAEMON_DOWN", "{answer}");
        let (exit, _, log) = share.finish();
        assert_eq!((exit, log.matches("尚無法獨占").count()), (Some(1), 1), "{log}");
        let wanted = occupied_by(&holder, &name);
        assert!(log.contains(&wanted), "應為 {wanted}：{log}");
        assert!(holder.try_wait().unwrap().is_none(), "不得影響占用的程式");
        drop(holder.stdin.take());
        assert!(holder.wait().unwrap().success());
        let mut again = site.share(&["COM20", "--json", "--discard-log"]);
        assert_eq!(again.invitation()["ok"], true);
        assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
        assert_eq!(again.finish().0, Some(0));
        drop(port("COM20"));
    }
    /// A5：COM20 先由另一個程式持有；顯示的名稱與 pid 必須就是它，放開後同一場分享自動接手。
    /// 占用查詢與開埠都是真的 Windows 行為；選埠與認板用的 COM 登錄來自 `ports.json`，因為 com0com 沒有 USB 序號，
    /// 正式 daemon 遇到占用就會要求重新分享。因此 daemon 用 `share_e2e_daemon.exe`（`SW_TEST_SHARE_E2E_DAEMON`）。
    #[test]
    #[ignore = "cap:windows_com"]
    #[allow(non_snake_case)]
    fn cap_windows_com__busy_port_names_its_holder_and_is_taken_over_after_release() {
        only_the_assigned_pairs();
        let site = Site::with_daemon(Path::new(&std::env::var_os("SW_TEST_SHARE_E2E_DAEMON").unwrap()));
        fs::copy(built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share")), site.at("bin/serialwrap-share.exe")).unwrap();
        fs::write(site.at("ports.json"), json!({"COM20":"BOARD-A17"}).to_string()).unwrap();
        fs::write(site.at("bin/ttys.json"), json!({"COM20":"COM20"}).to_string()).unwrap();
        let _board = board::Board::on_com("COM21");
        let (mut holder, _out, name) = hold_com20();

        let mut share = site.share(&["COM20", "--profile", "op3-template", "--json", "--discard-log"]);
        eventually("說明占用者", || !told(&share).is_empty());
        let wanted = occupied_by(&holder, &name);
        assert!(told(&share)[0].starts_with(&wanted), "{:?}", told(&share));
        assert!(holder.try_wait().unwrap().is_none(), "查詢不得影響占用的程式");
        drop(holder.stdin.take());
        assert!(holder.wait().unwrap().success());
        let invitation = share.invitation();
        assert_eq!((&invitation["ok"], &invitation["com"]), (&json!(true), &json!("COM20")), "放開後自動接手：{invitation}");
        assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
        let (exit, _, log) = share.finish();
        assert_eq!((exit, log.matches("尚無法獨占").count()), (Some(0), 1), "{log}");
        drop(port("COM20"));
    }
    /// 還在主控台等使用者選 COM 時，另一個視窗的停止要能取消它；正在等待輸入的讀取不得拖住結束。
    /// 須由主控台視窗執行（清單讀 `CONIN$`），執行期間不要按鍵；不開 COM。
    #[test]
    #[ignore = "cap:interactive_desktop"]
    #[allow(non_snake_case)]
    fn cap_interactive_desktop__another_window_can_stop_a_share_that_is_still_choosing_a_port() {
        let site = Site::new();
        let mut command = site.command(&["--json", "--discard-log"]);
        command.stdin(fs::OpenOptions::new().read(true).write(true).open("CONIN$").unwrap());
        let share = site.start(command);
        eventually("列出可分享的 COM", || share.log.lock().unwrap().contains("輸入編號"));
        let status = site.json(&["status"]);
        assert_eq!((&status["active"], &status["phase"], &status["com"]), (&json!(true), &json!("choosing"), &Value::Null), "{status}");
        let begun = std::time::Instant::now();
        assert_eq!(site.json(&["stop"]), json!({"ok":true}));
        let (code, out, log) = share.finish();
        assert!(begun.elapsed() < Duration::from_secs(20), "不得空等到期限：{log}");
        assert_eq!((code, out.as_str()), (Some(130), ""), "{log}");
        assert!(log.contains("未開啟任何 COM") && site.daemons().is_empty(), "{log}");
        assert_eq!(site.json(&["status"]), json!({"ok":true,"active":false,"log_pending":false}));
    }
    /// 使用者執行的是 `serialwrap.exe`：它要原樣轉回結果與結束碼，被強制結束時整場分享也必須結束。
    /// 使用假 daemon 與假隧道，不開 COM；另需 `SW_TEST_SERIALWRAP`（`serialwrap.exe`）。
    #[test]
    #[ignore = "cap:interactive_desktop"]
    #[allow(non_snake_case)]
    fn cap_interactive_desktop__killing_the_main_cli_ends_the_whole_share() {
        let site = Site::new();
        let cli = site.at("bin/serialwrap.exe");
        fs::copy(std::env::var_os("SW_TEST_SERIALWRAP").unwrap(), &cli).unwrap();
        fs::copy(built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share")), site.at("bin/serialwrap-share.exe")).unwrap();
        let refused = site.command_of(cli.clone(), &["COM9"]).output().unwrap();
        assert_eq!(refused.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&refused.stdout).contains("DEVICE_NOT_FOUND"));
        let mut share = site.start(site.command_of(cli.clone(), &["COM5", "--json"]));
        let (_, code) = code_of(&share.invitation());
        share.child.kill().unwrap();
        share.child.wait().unwrap();
        site.everything_ended();
        assert!(dial(&site, &code).is_err());
        assert_eq!(site.json(&["status"])["active"], false, "supervisor 不得在主 CLI 結束後繼續分享");
        assert!(site.command_of(cli, &["stop", "--discard-log"]).status().unwrap().success());
    }
}
/// 板子在列出或核對 COM 的前一刻才插上，之後一直在場：看到的就是它，照常分享。
#[test]
fn a_board_plugged_in_just_before_the_port_is_checked_is_shared() {
    let site = Site::new();
    site.board_arrives_with_the_next_port_list("BOARD-A17");
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    let answer = share.invitation();
    assert_eq!((&answer["ok"], &answer["com"]), (&json!(true), &json!("COM5")), "{answer}");
    assert_eq!(site.json(&["stop"])["ok"], true);
    assert_eq!(share.finish().0, Some(0));
}
/// 需要終端的操作；PTY 只在這個平台有。
#[cfg(all(test, unix))]
mod terminal {
    use super::*;
    use sw_pal::{console_pty::{ConsoleTransportFactory, NativeConsoleFactory, PtyPair}, ConsoleKind};
    /// 在終端執行一個命令，等到它問 `question` 為止。
    fn asking(site: &Site, args: &[&str], question: &str) -> (PtyPair, Share) {
        let pair = NativeConsoleFactory::new(ConsoleKind::Pty).create_pty().unwrap();
        let keyboard = fs::OpenOptions::new().read(true).write(true).open(&pair.slave_path).unwrap();
        let mut command = site.command(args);
        command.stdin(keyboard);
        let share = site.start(command);
        eventually(question, || share.log.lock().unwrap().contains(question));
        (pair, share)
    }
    /// 不指定 COM 啟動分享，等到清單列出為止。
    fn menu(site: &Site) -> (PtyPair, Share) {
        asking(site, &["--json", "--discard-log"], "輸入編號")
    }
    /// 分享已被強制結束，另一個視窗的停止命令正在問 RX 去留並持有鎖：這不是正在啟動的分享。
    /// 其他命令看得出它待處置，也不能搶先處置；那個視窗決定「稍後再說」之後，後來的停止命令才接手。
    #[test]
    fn a_stop_that_is_asking_about_the_log_is_not_a_share_starting() {
        // 被強制結束的分享可能留下控制通道的檔案，也可能沒有。
        for channel_file in [true, false] {
            let site = Site::new();
            let mut share = site.share(&["COM5", "--json"]);
            assert_eq!(share.invitation()["ok"], true);
            share.child.kill().unwrap();
            share.child.wait().unwrap();
            site.everything_ended();
            let journal: Value = serde_json::from_slice(&fs::read(site.at("work/journal.json")).unwrap()).unwrap();
            let own = site.at("work").join(journal["generation"].as_str().unwrap());
            if !channel_file {
                fs::remove_file(own.join("control.sock")).unwrap();
            }
            let (mut pair, first) = asking(&site, &["stop"], "要保留這次的 RX 紀錄嗎");

            let (code, out, log) = site.run(&["status"]);
            let status: Value = serde_json::from_str(&out).unwrap();
            assert_eq!((code, &status), (0, &json!({"ok":true,"active":false,"log_pending":true,"com":"COM5"})));
            assert!(log.contains("另一個命令"), "{log}");
            let (code, out, _) = site.run(&["COM8", "--json"]);
            assert!(code == 1 && out.contains("SHARE_CLEANUP_PENDING") && out.contains("另一個命令"), "{out}");
            assert_eq!(site.daemons().len(), 1, "還沒處置完，不得再開一個 COM");
            assert!(own.join("daemon/wal/raw.wal.ndjson").exists());

            // 後來的停止命令確實遇到有人持有鎖之後，那個視窗才作答。
            let pause = Pause::new(site.0.path());
            let mut second = site.share(&["stop", "--discard-log"]);
            pause.reached(&mut second.child);
            pair.master.try_write(b"\n").unwrap();
            let (code, out, log) = first.finish();
            assert!(code == Some(1) && out.contains("SHARE_CLEANUP_PENDING"), "{out} {log}");
            assert!(own.join("daemon/wal/raw.wal.ndjson").exists(), "接手之前，任何命令都不得動這份紀錄");
            pause.resume();
            let (code, out, log) = second.finish();
            assert_eq!((code, serde_json::from_str::<Value>(&out).unwrap()), (Some(0), json!({"ok":true,"com":"COM5"})), "{log}");
            nothing_left_but_the_lock(&site);
        }
    }
    /// 清單列得出來的每一列，記下的都是列出時看到的那一塊；剛插上的板子也一樣。
    #[test]
    fn a_board_that_appears_with_the_list_can_be_chosen_from_it() {
        let site = Site::new();
        site.board_arrives_with_the_next_port_list("BOARD-A17");
        let (mut pair, mut share) = menu(&site);
        assert!(share.log.lock().unwrap().contains("1. COM5"));
        pair.master.try_write(b"1\n").unwrap();
        let answer = share.invitation();
        assert_eq!((&answer["ok"], &answer["com"]), (&json!(true), &json!("COM5")), "{answer}");
        assert_eq!(site.json(&["stop"])["ok"], true);
        assert_eq!(share.finish().0, Some(0));
    }
    /// 選單列出 COM 之後、選定之前換板：以列出當時的裝置為準，不得把新板當成使用者選定的那一塊。
    #[test]
    fn a_board_swapped_while_choosing_from_the_list_is_never_shared() {
        for (now, shared) in [("BOARD-A17", true), ("BOARD-B22", false), ("", false)] {
            let site = Site::new();
            let (mut pair, mut share) = menu(&site);
            site.board(now);
            pair.master.try_write(b"COM5\n").unwrap();
            let answer = share.invitation();
            assert_eq!(answer["ok"], shared, "BOARD-A17→{now:?}：{answer}");
            if shared {
                assert_eq!(site.json(&["stop"])["ok"], true);
                assert_eq!(share.finish().0, Some(0));
            } else {
                assert_eq!(answer["error_code"], "SHARE_DEVICE_EXCLUDED", "{answer}");
                assert_eq!(share.finish().0, Some(1));
                assert!(site.daemons().is_empty(), "核對不過就不得啟動 daemon，也就不會開 COM");
            }
        }
    }
    /// 還沒選定 COM 就結束：沒有啟動任何子程序，也不留下需要處置的記錄。
    fn ended_before_choosing(site: &Site, share: Share) {
        let (code, out, log) = share.finish();
        assert_eq!((code, out.as_str()), (Some(130), ""), "{log}");
        assert!(log.contains("未開啟任何 COM") && !log.contains("釋放"), "{log}");
        nothing_left(site);
    }
    fn nothing_left(site: &Site) {
        assert!(site.daemons().is_empty() && site.public().is_none());
        nothing_left_but_the_lock(site);
    }
    fn nothing_left_but_the_lock(site: &Site) {
        let left: Vec<_> = files(&site.at("work")).into_iter().filter(|p| p.file_name().unwrap() != "lock").collect();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(site.json(&["status"]), json!({"ok":true,"active":false,"log_pending":false}));
    }
    #[test]
    fn another_window_can_see_and_stop_a_share_that_is_still_choosing_a_port() {
        for args in [&["stop"][..], &["stop", "--discard-log"], &["stop", "--keep-log", "none.log"]] {
            let site = Site::new();
            let (_pair, share) = menu(&site);
            let status = site.json(&["status"]);
            assert_eq!((&status["active"], &status["phase"], &status["com"]), (&json!(true), &json!("choosing"), &Value::Null), "{status}");
            let begun = std::time::Instant::now();
            let done = site.command(args).current_dir(site.0.path()).output().unwrap();
            let text = String::from_utf8_lossy(&done.stdout).into_owned() + &String::from_utf8_lossy(&done.stderr);
            assert!(begun.elapsed() < Duration::from_secs(20), "{args:?} 不得空等到期限：{text}");
            assert_eq!(done.status.code(), Some(0), "{args:?}：{text}");
            assert!(text.contains("還在等候選擇 COM") && !text.contains("正在撤銷授權"), "{args:?}：{text}");
            ended_before_choosing(&site, share);
            assert!(!site.at("none.log").exists());
        }
    }
    #[test]
    fn ctrl_c_while_choosing_a_port_cancels() {
        let site = Site::new();
        let (_pair, share) = menu(&site);
        assert!(Command::new("kill").args(["-INT", &share.child.id().to_string()]).status().unwrap().success());
        ended_before_choosing(&site, share);
    }
    #[test]
    fn enter_at_the_port_list_cancels_and_leaves_no_record() {
        let site = Site::new();
        let (mut pair, share) = menu(&site);
        pair.master.try_write(b"\n").unwrap();
        ended_before_choosing(&site, share);
    }
    /// 選 COM 期間或之前的任何一步被強制結束，都不會擋住下一場，也不需要處置紀錄。
    #[test]
    fn a_share_killed_before_a_port_is_chosen_never_blocks_the_next_one() {
        for next in ["stop", "share"] {
            let mut steps = 0;
            for step in 1.. {
                let site = Site::new();
                site.die_after(step);
                let pair = NativeConsoleFactory::new(ConsoleKind::Pty).create_pty().unwrap();
                let mut command = site.command(&["--json", "--discard-log"]);
                command.stdin(fs::OpenOptions::new().read(true).write(true).open(&pair.slave_path).unwrap());
                let mut share = site.start(command);
                let mut listed = false;
                eventually("列出 COM 或中止", || {
                    listed = share.log.lock().unwrap().contains("輸入編號");
                    listed || share.child.try_wait().unwrap().is_some()
                });
                share.child.kill().unwrap();
                share.child.wait().unwrap();
                site.die_after(0);
                if next == "stop" {
                    assert_eq!(site.json(&["stop"]), json!({"ok":true}), "第 {step} 步");
                    nothing_left(&site);
                } else {
                    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
                    assert_eq!(share.invitation()["ok"], true, "第 {step} 步");
                    assert_eq!(site.json(&["stop"])["ok"], true);
                    assert_eq!(share.finish().0, Some(0));
                }
                if listed {
                    break;
                }
                steps += 1;
            }
            assert!(steps >= 2, "選 COM 之前就要留下可供另一個視窗停止的記錄；目前只有 {steps} 步");
        }
    }
}
