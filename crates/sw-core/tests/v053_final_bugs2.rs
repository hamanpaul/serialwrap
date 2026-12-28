//! 0.5.3 候選凍結前的既有缺陷，收尾（final-bugs2）：每一項先列情況表，再逐列測試。
//!
//! 本檔只有檔案傳輸（G1、G2）；TCP listener、輸入屏障與釋出紀錄補寫（G4～G6）沿用 `v053_final_bugs.rs` 的測試台，放在該檔。
//!
//! 等待一律以事件或虛擬時鐘為準，不以實際經過的時間判定。
//!
//! G1「檔案傳輸各階段把命令回顯裡的字元當成 prompt」、G2「前一筆命令的 prompt 遲到」。每個階段（工具探測、chunk、md5、
//! mv、清理、pull 本體）都是「送出一筆命令，等它做完」，共用同一套判定（規則見下方 J2～J4）：
//!
//! | 命中 prompt 時的 RX | 之後 | 預期 |
//! |---|---|---|
//! | 結果標記與它之後的 prompt | — | 立即完成，不看回顯（不回顯的板子也一樣） |
//! | 結果標記，prompt 剛好被 log 蓋住 | — | 照舊立即採用結果 |
//! | 結果標記，但命中的 prompt 都在標記之前 | prompt 到齊 | 等到 prompt 才完成，不提早送下一筆 |
//! | 同上 | prompt 一直沒有出現（例如和 log 黏在一起） | 至多再等 1 秒就採用結果，不等到期限 |
//! | 失敗標記與 prompt 之後來了 log，頭幾個字剛好和命令開頭相同 | log 的其餘部分 | 不當成回顯重新開始；照失敗回覆 |
//! | 停在回顯中的 prompt 字元（`>`、`#`、`'…'$`），含該處折行而之後每次都命中 | 回顯走完、結果到齊 | 照常傳輸，不提早送下一筆 |
//! | 同上 | 命令失敗：失敗標記與 prompt | 該階段原有的失敗碼，立即回覆 |
//! | 同上 | 不再有輸出 | 該階段原有的逾時碼，期限不重新起算 |
//! | 只有遲到的 prompt（可能連著前一筆命令的輸出），還沒有回顯 | 回顯開始 | 不算數；等這筆命令自己的結果 |
//! | 遲到的 prompt 與回顯的開頭一起到 | 其餘回顯與結果 | 同上 |
//! | 失敗標記與 prompt、沒有回顯（板子不回顯） | — | 該階段原有的失敗碼，立即回覆 |
//! | 只有 prompt、沒有回顯，也沒有結果 | 任何 log | 等到期限；log 不延長 |
//!
//! J2～J4「這一筆命令何時算做完」。G1、G2 原本靠回顯與 prompt 推論失敗，板子不回顯、回答較慢，或 log 蓋住 prompt 時還是
//! 會判錯。改成一條規則，每個階段共用：**看到這筆命令自己印出的結果標記才算做完**。標記在回顯裡是拆開寫的，只有命令執行
//! 之後才會完整出現；成功與失敗都會印（失敗時數字不是 42）。prompt 只決定什麼時候送下一筆：標記之後至多再等 1 秒。每次
//! 醒來（條件命中、任何新 RX、期限到）都先判定，再決定繼續等或推進讀取位置。
//!
//! | 標記 | 標記之後的 prompt | 預期 |
//! |---|---|---|
//! | 成功 | 看得到 | 立即完成 |
//! | 成功 | 被 log 蓋住，或沒有出現 | 至多再等 1 秒就採用成功 |
//! | 失敗 | 看得到 | 立即回該階段的失敗碼 |
//! | 失敗 | 被 log 蓋住，或沒有出現 | 至多再等 1 秒，同上 |
//! | 沒有 | 任何情形 | 等到該階段的期限，回逾時碼；探測看得到 shell 錯誤時回 `TRANSFER_PROBE_FAILED` |
//!
//! 下列各項的任何組合都不改變上表的結果：
//!
//! | 項目 | 情形 |
//! |---|---|
//! | 回顯 | 完整、分段（停在會命中 prompt 樣式的字元）、沒有、被 log 打斷 |
//! | 標記之前的 prompt | 沒有、上一筆遲到的 |
//! | 標記的位置 | 獨立成行、接在沒換行的 log 後面、後面直接接 log |
//! | 到達切段 | 同一批、逐字元、從標記中間切開並跨過 pull 的輪詢片段或強制搬移的位置 |
//!
//! 例外與補充：
//!
//! | 情形 | 預期 |
//! |---|---|
//! | 命令文字本身含有完整的標記（例如檔名就叫 `SW_XFER_MV_42`） | 標記要獨立成行才算；回顯、md5 與錯誤訊息裡的檔名不算 |
//! | pull 已經開始收內容，未完成的最後一行就是這個 shell 的 prompt（例如 `session.recover` 送了 Ctrl-C） | 立即回 `PULL_PARSE_FAILED`，不等期限（BC-46 P5） |
//! | 同上，而探測做完時 prompt 只收到一半（樣式先命中，其餘和下一筆的回顯一起到） | 同上 |
//! | pull 已經開始收內容，log 收到一半，剛好命中 prompt 樣式 | 不算，繼續收 |
//! | 探測沒有標記，shell 錯誤在這次的回顯之前（前一筆命令遲到的輸出） | 不算這次的錯誤，回 `TRANSFER_TIMEOUT` |
//! | 標記本身被 log 從中間切斷 | 看不到標記，等到期限（已知限制） |
//!
//! J5「結果標記以外還要讀回來的東西」。標記說明命令成功之後，md5 還要讀 checksum；探測沒有標記時，還要分辨 shell 錯誤是不是
//! 這次的。
//!
//! 板子照原樣印出 md5sum 的輸出，前面是這次傳輸的標記，後面是結果標記，兩者都帶這次傳輸的隨機值；md5sum 讀 stdin，輸出與
//! 遠端路徑無關。取值只有一條規則：**只看兩個標記之間，逐行套用 Python 的規則**——行首（可有空白與一個 `\\`）、
//! 剛好 32 個十六進位字元、之後是空白或行尾。
//!
//! | 兩個標記之間 | checksum |
//! |---|---|
//! | 一行合法的 digest；用空格或 Tab 分隔、有沒有檔名或換行、前後有沒有 md5sum 自己印的別行（即使是 `SW_XFER_MD5_64BIT=1` 這種像標記的文字）都一樣 | 這個 digest |
//! | 同上，另有插進來的 log（不是合法的 digest 行） | 同上 |
//! | 同一個 digest 出現兩次 | 同上 |
//! | 兩個以上不同的合法 digest（與 Python 取第一個不同） | 讀不到，不猜 |
//! | 沒有合法的行：digest 被 log 插斷、不是剛好 32 個字元、只出現在行首以外的欄位、md5sum 沒有輸出 | 讀不到 |
//! | 自己的 digest 不成行，而插進來的 log 剛好是一行合法的 | 讀到的是那一行；與檔案內容不符，回 `CHECKSUM_MISMATCH` |
//!
//! | 其他情形 | checksum |
//! |---|---|
//! | 兩個標記之外有別的 digest：回顯之前或之後、行首、`<digest>  <同一個路徑>`、檔名本身 | 不看 |
//! | 標記黏在任何字元後面（空格、冒號、十六進位字元、prompt） | 不影響 |
//! | 檔名是固定的標記文字（例如 `SW_XFER_MD5_42`），甚至在回顯裡獨立成行 | 不影響：標記帶有這次傳輸的隨機值 |
//! | 回顯折行，或被 log 打斷，不論幾段、插在哪裡（包括剛好補上標記的開頭或結尾） | 不影響：命令文字裡沒有連在一起的隨機值 |
//! | 路徑含單引號、空白、`\\`、換行、`!`、`#`，或就是 32 個十六進位字元 | 不影響 |
//! | shell 開了 `set -e`、`-f`、`-u`、`-v`、`-x`，有唯讀變數，或改過 `IFS`（包括唯讀） | 不影響；結果標記不會比 digest 先到 |
//! | 這次傳輸的標記被 log 插斷，或沒有出現 | 讀不到 |
//! | 結果標記被 log 插斷 | 等到期限，讀不到 |
//!
//! 讀不到一律回 `CHECKSUM_VERIFY_FAILED`。
//!
//! 探測的 shell 錯誤只看這筆命令自己的輸出，也就是最後一次回顯之後的部分：
//!
//! | RX 裡的命令文字 | 算不算回顯 |
//! |---|---|
//! | 結尾出現在行尾：完整、折行（換行、空白加 `\r`、游標控制碼）、水平捲動、重印一次 | 算 |
//! | 開頭出現在行首或 prompt 之後：命令被截短、還沒走完、結尾被 log 打斷 | 算 |
//! | 開頭之前是 prompt，而目錄名稱含有錯誤關鍵字（`/tmp/permission denied# `） | 算，prompt 不是診斷 |
//! | 診斷訊息引用的開頭、結尾或整筆命令 | 不算，整行留給錯誤分類 |
//! | 同上，引用之前剛好以 prompt 字元結尾（`sh: syntax error in command> `），或沒有錯誤關鍵字（`bash: <整筆命令>`） | 同上：以 shell 的名稱開頭（行首或 prompt 之後）的一律是診斷 |
//! | 沒有（板子不回顯） | 命令送出之後的全部 RX 都是它的輸出 |
//!
//! 命令失敗也不能改變操作者的 shell：開了 `set -e` 時，失敗標記照樣印出，shell 不退出，下一行照常執行。

#![cfg(feature = "test-fakes")]

mod support;

use std::sync::Arc;
use std::time::Duration;

use support::fake_shell::{FakeShell, FixedIds, MemFiles, RxScript, RxTimeline, ShellCaps};
use support::file_transfer_session::{pull_req, push_req, XferRig, XFER_WAIT};
use support::*;
use sw_core::file_transfer::{pull_file, push_file, templates, PullParams, PushParams};
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::pypath::PathFlavor;

fn is_ok(reply: &PyDict) -> bool {
    reply.get("ok") == Some(&PyValue::Bool(true))
}

fn code(reply: &PyDict) -> Option<String> {
    reply.get("error_code").and_then(PyValue::as_str).map(str::to_string)
}

// ─────────────────────────── G1、G2 ───────────────────────────

/// 出貨 `brcm-template` 的 prompt 樣式（`sw_core/assets/profiles/default.yaml`）。
const BRCM: &str = r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$";
/// 只看結尾字元的常見寫法；命令裡的 `'…_'$((42+$?))` 停在 `$` 時會命中。
const TAIL: &str = r"[$#>]\s*$";
/// 不看行尾的樣式：遲到的 prompt 會一直命中。
const OPEN: &str = r"(?m)^(?:root@t:[^\r\n#]*)?# ";
const TIMEOUT: Duration = Duration::from_secs(10);
/// 只有 prompt 而看不到回顯時，等回顯開始的時間。
const ECHO_WAIT: Duration = Duration::from_secs(1);
const LOG: &str = "[   12.345678] usb 1-1: new device\r\n";
const DATA: &[u8] = b"final-bugs2";

fn ns(d: Duration) -> u64 {
    d.as_nanos() as u64
}

/// 傳輸中的一筆命令。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    PushProbe,
    Chunk,
    PushMd5,
    Mv,
    /// chunk 失敗之後的清理。
    Cleanup,
    PullProbe,
    PullBody,
    PullMd5,
}

impl Stage {
    const ALL: [Stage; 8] = [
        Stage::PushProbe,
        Stage::Chunk,
        Stage::PushMd5,
        Stage::Mv,
        Stage::Cleanup,
        Stage::PullProbe,
        Stage::PullBody,
        Stage::PullMd5,
    ];

    fn cmd_id_suffix(self) -> &'static str {
        match self {
            Stage::PushProbe | Stage::PullProbe => "-probe",
            Stage::Chunk => "-0",
            Stage::PushMd5 | Stage::PullMd5 => "-md5",
            Stage::Mv => "-mv",
            Stage::Cleanup => "-cleanup",
            Stage::PullBody => "-b64",
        }
    }

    fn is_pull(self) -> bool {
        matches!(self, Stage::PullProbe | Stage::PullBody | Stage::PullMd5)
    }

    /// 這個階段的命令照常做完時，整次傳輸的結果。
    fn normal(self) -> Result<(), &'static str> {
        match self {
            Stage::Cleanup => Err("TARGET_DECODER_FAILED"),
            _ => Ok(()),
        }
    }

    /// 這個階段的命令失敗時的錯誤碼。
    fn failed(self) -> &'static str {
        match self {
            Stage::PushProbe => "TARGET_DECODER_MISSING",
            Stage::Chunk | Stage::Cleanup => "TARGET_DECODER_FAILED",
            Stage::PushMd5 | Stage::PullMd5 => "CHECKSUM_VERIFY_FAILED",
            Stage::Mv => "MOVE_FAILED",
            Stage::PullProbe => "TARGET_ENCODER_MISSING",
            Stage::PullBody => "TARGET_ENCODER_FAILED",
        }
    }

    /// 命令執行失敗時的輸出與 prompt：錯誤訊息、失敗標記。
    fn failure(self) -> String {
        format!("sh: failed\r\n{}\r\n# ", self.failure_mark())
    }

    /// 這個階段等不到命令做完時的錯誤碼。
    fn timed_out(self) -> &'static str {
        match self {
            Stage::PushProbe | Stage::Chunk | Stage::PullProbe | Stage::PullBody => "TRANSFER_TIMEOUT",
            Stage::Mv => "MOVE_TIMEOUT",
            _ => self.failed(),
        }
    }

    /// 讓這個階段的 RX 依 `timeline` 抵達，其餘命令正常執行。
    fn run(self, prompt: &str, timeline: impl Fn(&str, &str) -> RxScript + Send + Sync + 'static) -> Run {
        self.run_all(prompt, self.cmd_id_suffix(), Arc::new(timeline))
    }

    /// 同 [`Self::run`]，`suffix` 為空字串時套用到每一筆命令。
    fn run_all(self, prompt: &str, suffix: &'static str, timeline: RxTimeline) -> Run {
        let mut caps = ShellCaps::busybox_base64();
        caps.rx_timeline = Some((suffix, timeline));
        caps.decoder_fails_chunk = (self == Stage::Cleanup).then_some(0);
        let mut sh = FakeShell::new(caps);
        let files = MemFiles::with("/host/a.bin", DATA);
        let reply = if self.is_pull() {
            sh.put_file("/etc/cfg#1.bin", DATA);
            pull_file(
                &mut sh,
                &files,
                &mut FixedIds::new(&["eeeeeeee"]),
                &PullParams {
                    remote_path: "/etc/cfg#1.bin".into(),
                    local_path: Some("/host/out.bin".into()),
                    timeout: TIMEOUT,
                    prompt_regex: prompt.into(),
                    source: "agent".into(),
                    max_console_line_chars: None,
                    path_flavor: PathFlavor::Posix,
                },
            )
        } else {
            push_file(
                &mut sh,
                &files,
                &mut FixedIds::new(&["0123456789ab", "bbbbbbbb"]),
                &PushParams {
                    local_path: "/host/a.bin".into(),
                    remote_path: "/tmp/out#1.bin".into(),
                    chunk_size: 512,
                    timeout: TIMEOUT,
                    prompt_regex: prompt.into(),
                    source: "agent".into(),
                    ack_mode: "none".into(),
                    echo_slice_size: 64,
                    echo_timeout: Duration::from_secs(5),
                    max_console_line_chars: None,
                },
            )
        };
        let reply = reply.expect("傳輸不應中止");
        let outcome = if is_ok(&reply) { Ok(()) } else { Err(code(&reply).unwrap_or_default()) };
        Run { stage: self, outcome, sh, files }
    }
}

struct Run {
    stage: Stage,
    outcome: Result<(), String>,
    sh: FakeShell,
    files: MemFiles,
}

impl Run {
    /// 結果是 `expect`，花了 `elapsed`，而且離開時這筆命令的 RX 已經到齊。
    fn assert(&self, what: &str, expect: Result<(), &str>, elapsed: Duration) {
        let stage = self.stage;
        assert_eq!(self.outcome, expect.map_err(str::to_string), "{stage:?}：{what}");
        assert_eq!(self.sh.now_ns, ns(elapsed), "{stage:?}：{what}：花費的時間");
        assert!(!self.sh.script_pending(), "{stage:?}：{what}：命令還沒做完就離開");
        if expect.is_ok() {
            let got = if stage.is_pull() {
                self.files.get("/host/out.bin")
            } else {
                self.sh.file("/tmp/out#1.bin")
            };
            assert_eq!(got.as_deref(), Some(DATA), "{stage:?}：{what}：內容");
        }
    }
}

/// 回顯中會命中 `prompt` 的位置：`(樣式, 命令在該處之前的長度)`。
fn pauses(cmd: &str) -> Vec<(&'static str, usize)> {
    // 每筆命令都以 `'SW_XFER_…_'$((42+$?))` 這類標記結尾。
    let mut found = vec![(TAIL, cmd.rfind("$((").expect("結果標記") + 1)];
    if let Some(at) = cmd.find("#1.bin") {
        found.push((BRCM, at + 1));
    }
    if let Some(at) = cmd.find("2>") {
        found.push((BRCM, at + 2));
    }
    found
}

fn script(segments: &[(Duration, String)]) -> RxScript {
    RxScript { segments: segments.to_vec(), after_first_hit: None }
}

fn at_once(segments: &[&str]) -> RxScript {
    RxScript::of(segments)
}

/// 對每個階段、回顯中每個會命中的位置跑一次。`timeline` 收到 `(階段, 停住前的回顯, 其餘回顯, 輸出與 prompt)`。
fn each_pause(
    what: &str,
    stages: &[Stage],
    timeline: fn(Stage, &str, &str, &str) -> RxScript,
    expect: fn(Stage) -> (Result<(), &'static str>, Duration),
) {
    for &stage in stages {
        for prompt in [TAIL, BRCM] {
            let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen = Arc::clone(&reached);
            let run = stage.run(prompt, move |cmd, out| {
                let cut = pauses(cmd).into_iter().find(|(p, _)| *p == prompt).map(|(_, cut)| cut);
                match cut {
                    Some(cut) => {
                        let re = sw_proto::pyre::compile(prompt, sw_proto::pyre::PyFlags(0)).unwrap();
                        assert!(re.search(&cmd[..cut]).is_some(), "前提：停住的回顯會命中 {prompt}：{}", &cmd[..cut]);
                        seen.store(true, std::sync::atomic::Ordering::SeqCst);
                        timeline(stage, &cmd[..cut], &cmd[cut..], out)
                    }
                    None => at_once(&[&format!("{cmd}\r\n{out}")]),
                }
            });
            if reached.load(std::sync::atomic::Ordering::SeqCst) {
                let (outcome, elapsed) = expect(stage);
                run.assert(&format!("{what}（{prompt}）"), outcome, elapsed);
            } else {
                assert_eq!(prompt, BRCM, "{stage:?}：每筆命令都有會命中 TAIL 的位置");
            }
        }
    }
}

fn normal(stage: Stage) -> (Result<(), &'static str>, Duration) {
    (stage.normal(), Duration::ZERO)
}

#[test]
fn g1_echo_paused_at_prompt_char_waits_for_the_result() {
    each_pause(
        "停在 prompt 字元",
        &Stage::ALL,
        |_, head, rest, out| at_once(&[head, &format!("{rest}\r\n{out}")]),
        normal,
    );
    each_pause(
        "停住之後逐段抵達",
        &Stage::ALL,
        |_, head, rest, out| {
            let (a, b) = out.split_at(out.len() / 2);
            at_once(&[head, &format!("{rest}\r\n"), a, b])
        },
        normal,
    );
    // 在 prompt 字元之後以 `\n` 折行：`(?m)` 的樣式之後每次比對都會命中這一行。
    each_pause(
        "停住處折行",
        &Stage::ALL,
        |_, head, rest, out| {
            let (a, b) = out.split_at(out.len() / 2);
            at_once(&[&format!("{head}\n"), &format!("{rest}\r\n{a}"), b])
        },
        normal,
    );
}

/// chunk 命令的 `>` 前面是空白，`brcm-template` 不會命中；板子剛好在它前面折行時才會。
#[test]
fn g1_chunk_echo_folded_before_redirect_waits_for_the_result() {
    let run = Stage::Chunk.run(BRCM, |cmd, out| {
        let at = cmd.find("> ").expect("轉向");
        at_once(&[&format!("{}\r\n>", &cmd[..at]), &format!("{}\r\n{out}", &cmd[at + 1..])])
    });
    run.assert("`>` 之前折行", Ok(()), Duration::ZERO);
}

/// 結果標記已經到了，但命中的只有回顯裡的字元：等到 prompt 才送下一筆；prompt 一直沒來也不等到期限。
#[test]
fn g1_result_without_prompt_waits_for_the_prompt() {
    each_pause(
        "prompt 比結果晚到",
        &Stage::ALL,
        |_, head, rest, out| {
            let body = out.strip_suffix("# ").expect("prompt");
            at_once(&[&format!("{head}\n{rest}\r\n{body}"), "# "])
        },
        normal,
    );
    let run = Stage::Mv.run(BRCM, |cmd, out| {
        let cut = cmd.find("#1.bin").expect("路徑") + 1;
        let body = out.strip_suffix("# ").expect("prompt");
        at_once(&[&format!("{}\n{}\r\n{body}# {LOG}", &cmd[..cut], &cmd[cut..])])
    });
    run.assert("prompt 和 log 黏在一起", Ok(()), ECHO_WAIT);
    // 先收到遲到的 prompt：等回顯剩下的時間不拿來等這筆命令的 prompt。
    let run = Stage::Mv.run(BRCM, |cmd, out| {
        let body = out.strip_suffix("# ").expect("prompt");
        script(&[
            (Duration::ZERO, "# ".into()),
            (Duration::from_millis(900), format!("{cmd}\r\n{body}")),
            (Duration::from_millis(900), "# ".into()),
        ])
    });
    run.assert("遲到的 prompt 之後結果先到、prompt 後到", Ok(()), Duration::from_millis(1800));
}

#[test]
fn g1_failure_after_paused_echo_is_reported_at_once() {
    each_pause(
        "停住之後命令失敗",
        &Stage::ALL,
        |stage, head, rest, _| at_once(&[head, &format!("{rest}\r\n{}", stage.failure())]),
        |stage| (Err(stage.failed()), Duration::ZERO),
    );
}

/// 停在回顯的時間算在期限內，之後的回顯不重新起算（pull 本體的時限是「多久沒有進展」，回顯不算進展）。
#[test]
fn g1_echo_paused_forever_times_out_with_the_stage_code() {
    each_pause(
        "停住之後不再有結果",
        &Stage::ALL,
        |_, head, rest, _| script(&[(Duration::ZERO, head.into()), (Duration::from_secs(6), rest[..3].into())]),
        |stage| (Err(stage.timed_out()), TIMEOUT),
    );
}

/// 遲到的 prompt 的各種抵達方式；`echo` 為命令的回顯。
fn late_prompts(echo: &str) -> Vec<(&'static str, Vec<String>)> {
    vec![
        ("單獨抵達", vec!["# ".into(), echo.into()]),
        ("和回顯的開頭一起到", vec![format!("# {}", &echo[..3]), echo[3..].into()]),
        ("和整段回顯一起到", vec![format!("# {echo}")]),
        ("連著前一筆命令的輸出", vec!["permission denied\r\n# ".into(), echo.into()]),
        ("之後先來 log 才開始回顯", vec!["# ".into(), format!("\r\n{LOG}"), echo.into()]),
        ("換行前的游標查詢", vec!["\x1b[6n\r\n# \x1b[J".into(), echo.into()]),
    ]
}

#[test]
fn g2_late_prompt_before_the_echo_is_not_the_result() {
    for stage in Stage::ALL {
        for prompt in [BRCM, TAIL, OPEN] {
            for case in 0..late_prompts("echo").len() {
                let run = stage.run(prompt, move |cmd, out| {
                    let (_, mut segments) = late_prompts(cmd).swap_remove(case);
                    segments.push(format!("\r\n{out}"));
                    at_once(&segments.iter().map(String::as_str).collect::<Vec<_>>())
                });
                let what = format!("遲到的 prompt {}（{prompt}）", late_prompts("echo")[case].0);
                run.assert(&what, stage.normal(), Duration::ZERO);
            }
        }
    }
}

/// 遲到的 prompt 之後命令真的失敗：以自己的失敗標記為準，立即回覆。
#[test]
fn g2_failure_after_late_prompt_is_reported_at_once() {
    for stage in Stage::ALL {
        for prompt in [BRCM, OPEN] {
            let run = stage.run(prompt, move |cmd, _| {
                let failure = stage.failure();
                let body = failure.strip_suffix("# ").expect("prompt");
                at_once(&["permission denied\r\n# ", cmd, &format!("\r\n{body}"), "# "])
            });
            run.assert("遲到的 prompt 之後命令失敗", Err(stage.failed()), Duration::ZERO);
        }
    }
}

/// 遲到的 prompt 之後回顯停住：照該階段的期限逾時，不把遲到的 prompt 當成結果。
#[test]
fn g2_late_prompt_then_stuck_echo_times_out() {
    for stage in Stage::ALL {
        for prompt in [BRCM, OPEN] {
            let run = stage.run(prompt, |cmd, _| at_once(&["# ", &cmd[..20]]));
            run.assert("遲到的 prompt 之後回顯停住", Err(stage.timed_out()), TIMEOUT);
        }
    }
}

/// 不回顯的板子：成功時每個階段都立即完成。
#[test]
fn g2_board_without_echo_succeeds_at_once() {
    for stage in [Stage::Mv, Stage::PullMd5] {
        for prompt in [BRCM, TAIL, OPEN] {
            let run = stage.run_all(prompt, "", Arc::new(|_, out| at_once(&[out])));
            run.assert("不回顯", Ok(()), Duration::ZERO);
        }
    }
}

/// 不回顯的板子：命令失敗時立即回覆原有的失敗碼（失敗標記就是證據，不必等回顯）。沒有標記、只有 prompt 就不是這筆命令的
/// 結果：等到期限，期間的 log 不延長。
#[test]
fn g2_board_without_echo_reports_failure_after_the_echo_wait() {
    for stage in Stage::ALL {
        for prompt in [BRCM, OPEN] {
            let run = stage.run(prompt, move |_, _| at_once(&[&stage.failure()]));
            run.assert("不回顯而且失敗", Err(stage.failed()), Duration::ZERO);
            let run = stage.run(prompt, |_, _| {
                let step = Duration::from_millis(400);
                script(&[(Duration::ZERO, "# ".into()), (step, LOG.into()), (step, LOG.into())])
            });
            run.assert("不回顯，只有 prompt 與 log", Err(stage.timed_out()), TIMEOUT);
        }
    }
}

/// 失敗標記與 prompt 之後，log 的頭幾個字剛好和命令開頭相同：不得當成回顯重新開始而等到期限。只有不看行尾的樣式
/// 在 log 接上來之後仍命中那個 prompt。
#[test]
fn g2_log_resembling_the_echo_start_does_not_block() {
    for stage in Stage::ALL {
        for rest in ["", "x: ready\r\n"] {
            let run = stage.run(OPEN, move |cmd, _| {
                let mut script = at_once(&[&format!("{cmd}\r\n{}", stage.failure())]);
                script.after_first_hit = Some(format!("{}{rest}", &cmd[..2]));
                script
            });
            run.assert("失敗之後的 log 像回顯的開頭", Err(stage.failed()), Duration::ZERO);
        }
    }
}

// ─────────────────────────── J2～J4 ───────────────────────────

/// 沒有換行的 log：標記或 prompt 會接在它後面。
const PARTIAL_LOG: &str = "[   12.345678] usb 1-1: ";
/// 標記之後等 prompt 的上限。
const PROMPT_WAIT: Duration = Duration::from_secs(1);
/// pull 本體每次輪詢的上限；prompt 沒出現時，最晚這麼久之後才看到標記。
const POLL: Duration = Duration::from_millis(250);

impl Stage {
    /// 命令執行失敗時印出的結果標記。
    fn failure_mark(self) -> &'static str {
        match self {
            Stage::PushProbe => "SW_XFER_DECODER_OPENSSL_43",
            Stage::Chunk => "SW_XFER_CHUNK_43",
            Stage::PushMd5 => "SW_bbbbbbbb_43",
            Stage::PullMd5 => "SW_eeeeeeee_43",
            Stage::Mv => "SW_XFER_MV_43",
            Stage::Cleanup => "SW_XFER_CLEANUP_43",
            Stage::PullProbe => "SW_XFER_ENCODER_OPENSSL_43",
            Stage::PullBody => templates::ENCODER_FAILURE_SENTINEL,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Echo {
    Whole,
    /// 停在會命中 prompt 樣式的字元（檔名的 `#`、探測的 `2>`，其餘停在標記的 `'$`）。
    Split,
    None,
    Logged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Success,
    Failure,
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum After {
    Prompt,
    /// prompt 後面緊接著 log。
    Covered,
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arrival {
    Once,
    Chars,
    /// 從結果的中間切開，隔 300 ms（超過 pull 的一個輪詢片段）。
    Cut,
}

/// 一筆命令的 RX：`(遲到的 prompt, 回顯, 標記, 標記之後, 到達切段)`。
type Case = (bool, Echo, Mark, After, Arrival);

fn timeline(stage: Stage, case: Case, cmd: &str, out: &str) -> RxScript {
    let (late, echo, mark, after, arrival) = case;
    let mut head = vec![if late { "# ".to_string() } else { String::new() }];
    match echo {
        Echo::Whole => head.push(format!("{cmd}\r\n")),
        Echo::Split => {
            let cut = pauses(cmd).last().expect("會停住的位置").1;
            head.extend([cmd[..cut].to_string(), format!("{}\r\n", &cmd[cut..])]);
        }
        Echo::None => {}
        Echo::Logged => head.push(format!("{}\r\n{LOG}{}\r\n", &cmd[..20], &cmd[20..])),
    }
    let result = match mark {
        Mark::Success => out.strip_suffix("# ").expect("prompt").to_string(),
        Mark::Failure => format!("sh: failed\r\n{}\r\n", stage.failure_mark()),
        Mark::Missing => "sh: failed\r\n".to_string(),
    };
    let tail = match after {
        After::Prompt => "# ".to_string(),
        After::Covered => format!("# {LOG}"),
        After::Nothing => String::new(),
    };
    let mut segments: Vec<(Duration, String)> = Vec::new();
    let mut push = |delay, text: String| {
        if !text.is_empty() {
            segments.push((delay, text));
        }
    };
    match arrival {
        Arrival::Once => {
            let (last, first) = head.split_last().expect("至少一段");
            first.iter().for_each(|text| push(Duration::ZERO, text.clone()));
            push(Duration::ZERO, format!("{last}{result}{tail}"));
        }
        Arrival::Chars => {
            for c in head.concat().chars().chain(result.chars()) {
                push(Duration::ZERO, c.to_string());
            }
            push(Duration::ZERO, tail);
        }
        Arrival::Cut => {
            head.iter().for_each(|text| push(Duration::ZERO, text.clone()));
            let cut = result.trim_end().len() - 3;
            push(Duration::ZERO, result[..cut].to_string());
            push(Duration::from_millis(300), format!("{}{tail}", &result[cut..]));
        }
    }
    script(&segments)
}

/// 上表的規則：只看標記與它之後的 prompt。
fn expected(stage: Stage, prompt: &str, case: Case) -> (Result<(), &'static str>, Duration, Duration) {
    let (_, _, mark, after, arrival) = case;
    let outcome = match mark {
        Mark::Success => stage.normal(),
        Mark::Failure => Err(stage.failed()),
        Mark::Missing => return (Err(stage.timed_out()), TIMEOUT, TIMEOUT),
    };
    let arrived = if arrival == Arrival::Cut { Duration::from_millis(300) } else { Duration::ZERO };
    // 不看行尾的樣式被 log 接上之後仍然命中。
    let visible = after == After::Prompt || after == After::Covered && prompt == OPEN;
    let (least, slack) = match (visible, stage) {
        (true, _) => (arrived, Duration::ZERO),
        (false, Stage::PullBody) => (arrived + PROMPT_WAIT, POLL),
        (false, _) => (arrived + PROMPT_WAIT, Duration::ZERO),
    };
    (outcome, least, least + slack)
}

/// 情況表的完整組合：每個階段 × 遲到的 prompt × 回顯 × 標記 × 標記之後 × 到達切段。
#[test]
fn j2_every_stage_follows_its_own_mark() {
    let mut wrong = Vec::new();
    for stage in Stage::ALL {
        for prompt in [BRCM, TAIL, OPEN] {
            for late in [false, true] {
                for echo in [Echo::Whole, Echo::Split, Echo::None, Echo::Logged] {
                    for mark in [Mark::Success, Mark::Failure, Mark::Missing] {
                        for after in [After::Prompt, After::Covered, After::Nothing] {
                            for arrival in [Arrival::Once, Arrival::Chars, Arrival::Cut] {
                                if arrival == Arrival::Chars && prompt != BRCM {
                                    continue;
                                }
                                let case = (late, echo, mark, after, arrival);
                                let run = std::panic::catch_unwind(|| {
                                    stage.run(prompt, move |cmd, out| timeline(stage, case, cmd, out))
                                });
                                let (outcome, least, most) = expected(stage, prompt, case);
                                let ok = run.as_ref().is_ok_and(|run| {
                                    run.outcome == outcome.map_err(str::to_string)
                                        && (ns(least)..=ns(most)).contains(&run.sh.now_ns)
                                });
                                if !ok {
                                    let got = run.map(|run| (run.outcome, run.sh.now_ns)).ok();
                                    wrong.push(format!("{stage:?} {prompt} {case:?}：{got:?}，應為 {outcome:?}"));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} 種組合不符：\n{}", wrong.len(), wrong[..wrong.len().min(12)].join("\n"));
}

/// 標記接在沒換行的 log 後面，或後面直接接 log。
#[test]
fn j2_mark_glued_to_a_log_line_counts() {
    for stage in Stage::ALL {
        for (before, after) in [(PARTIAL_LOG, "\r\n"), ("", LOG), (PARTIAL_LOG, LOG)] {
            let run = stage.run(BRCM, move |cmd, out| {
                // pull 的內容從開始標記到結束標記：log 只會接在開始標記前面、結束標記後面。
                let body = out.strip_suffix("\n# ").expect("標記與 prompt");
                let at = if stage == Stage::PullBody { 0 } else { body.rfind('\n').map_or(0, |at| at + 1) };
                at_once(&[&format!("{cmd}\r\n{}{before}{}{after}# ", &body[..at], &body[at..])])
            });
            run.assert(&format!("標記前 {before:?}、後 {after:?}"), stage.normal(), Duration::ZERO);
        }
        let run = stage.run(BRCM, move |cmd, _| {
            at_once(&[&format!("{cmd}\r\n{PARTIAL_LOG}{}{LOG}# ", stage.failure_mark())])
        });
        run.assert("失敗標記前後都是 log", Err(stage.failed()), Duration::ZERO);
    }
}

/// 對照：結束碼可能是一到三位數（例如 127 找不到命令），標記的數字是 42 加上結束碼。
#[test]
fn j2_any_failure_status_is_a_failure() {
    for status in [1, 2, 57, 58, 127, 130, 137, 255] {
        for (stage, prefix) in [(Stage::Chunk, "SW_XFER_CHUNK_"), (Stage::Mv, "SW_XFER_MV_"), (Stage::PullMd5, "SW_eeeeeeee_")] {
            let run = stage.run(BRCM, move |cmd, _| {
                at_once(&[&format!("{cmd}\r\nsh: failed\r\n{prefix}{}\r\n# ", 42 + status)])
            });
            run.assert(&format!("結束碼 {status}"), Err(stage.failed()), Duration::ZERO);
        }
    }
}

/// 板子上的 shell 不印任何標記就回到 prompt（命令被截短、語法不支援）：不能靠 prompt 推論，等到期限。
#[test]
fn j4_shell_error_is_reported_when_the_probe_times_out() {
    for stage in [Stage::PushProbe, Stage::PullProbe] {
        for echo in [true, false] {
            let run = stage.run(BRCM, move |cmd, _| {
                let echo = if echo { format!("{cmd}\r\n") } else { String::new() };
                at_once(&[&format!("{echo}sh: syntax error: unexpected \"then\"\r\n# ")])
            });
            run.assert("探測只有 shell 錯誤", Err("TRANSFER_PROBE_FAILED"), TIMEOUT);
        }
    }
}

/// 前一筆命令遲到的 shell 錯誤在這次探測的回顯之前：不是這次探測的錯誤。
#[test]
fn j4_shell_error_before_the_echo_is_not_this_probe() {
    for stage in [Stage::PushProbe, Stage::PullProbe] {
        let run = stage.run(BRCM, |cmd, _| at_once(&["sh: x: permission denied\r\n# ", &format!("{cmd}\r\n")]));
        run.assert("前一筆命令的 shell 錯誤", Err("TRANSFER_TIMEOUT"), TIMEOUT);
    }
}

/// 以 `remote` 為板子上的檔名跑一次；`body` 決定指定命令的 RX。
fn transfer_named(
    pull: bool,
    remote: &str,
    suffix: &'static str,
    timeline: impl Fn(&str, &str) -> RxScript + Send + Sync + 'static,
) -> (PyDict, FakeShell) {
    let mut caps = ShellCaps::busybox_base64();
    caps.rx_timeline = Some((suffix, Arc::new(timeline)));
    let mut sh = FakeShell::new(caps);
    let files = MemFiles::with("/host/a.bin", DATA);
    let reply = if pull {
        sh.put_file(remote, DATA);
        pull_file(
            &mut sh,
            &files,
            &mut FixedIds::new(&["eeeeeeee"]),
            &PullParams {
                remote_path: remote.into(),
                local_path: Some("/host/out.bin".into()),
                timeout: TIMEOUT,
                prompt_regex: BRCM.into(),
                source: "agent".into(),
                max_console_line_chars: None,
                path_flavor: PathFlavor::Posix,
            },
        )
    } else {
        push_file(
            &mut sh,
            &files,
            &mut FixedIds::new(&["0123456789ab", "bbbbbbbb"]),
            &PushParams {
                local_path: "/host/a.bin".into(),
                remote_path: remote.into(),
                chunk_size: 512,
                timeout: TIMEOUT,
                prompt_regex: BRCM.into(),
                source: "agent".into(),
                ack_mode: "none".into(),
                echo_slice_size: 64,
                echo_timeout: Duration::from_secs(5),
                max_console_line_chars: None,
            },
        )
    };
    (reply.expect("傳輸不應中止"), sh)
}

/// 檔名裡就有完整的標記：回顯（含剛好在檔名前後折行）、md5 的輸出與錯誤訊息都不是結果。
#[test]
fn j2_mark_inside_the_file_name_is_not_a_result() {
    for (pull, remote, suffix, stuck) in [
        (false, "SW_XFER_MV_42", "-mv", "MOVE_TIMEOUT"),
        (false, "/tmp/SW_XFER_MV_57", "-mv", "MOVE_TIMEOUT"),
        (true, "/etc/SW_XFER_MD5_42", "-md5", "CHECKSUM_VERIFY_FAILED"),
        (true, "/etc/SW_XFER_ENCODER_FAILED_42", "-b64", "TRANSFER_TIMEOUT"),
        (true, "/etc/===SW_XFER_END===", "-b64", "TRANSFER_TIMEOUT"),
    ] {
        let name = remote.rsplit('/').next().expect("檔名").to_string();
        let (reply, _) = transfer_named(pull, remote, suffix, |cmd, out| at_once(&[cmd, "\r\n", out]));
        assert!(is_ok(&reply), "{remote}：{reply:?}");
        let (reply, sh) = transfer_named(pull, remote, suffix, move |cmd, _| {
            let at = cmd.find(&name).expect("命令裡的檔名");
            let (before, rest) = cmd.split_at(at);
            at_once(&[before, "\r\n", &name, &rest[name.len()..], "\r\n", &format!("sh: can't open '{name}'\r\n# ")])
        });
        assert_eq!(code(&reply).as_deref(), Some(stuck), "{remote}：{reply:?}");
        assert!(sh.now_ns >= ns(TIMEOUT), "{remote}：等到期限");
    }
}

/// 逐項重現補審的三個案例。
#[test]
fn j2_move_done_with_the_prompt_covered_is_a_success() {
    let run = Stage::Mv.run(BRCM, |cmd, out| {
        let at = cmd.find("#1.bin").expect("路徑") + 1;
        at_once(&[&cmd[..at], &format!("{}\r\n{out}{LOG}", &cmd[at..])])
    });
    run.assert("搬移完成，prompt 被 log 蓋住", Ok(()), PROMPT_WAIT);
}

#[test]
fn j3_pull_received_with_the_prompt_covered_is_a_success() {
    let run = Stage::PullBody.run(BRCM, |cmd, out| {
        let at = cmd.find("#1.bin").expect("路徑") + 1;
        at_once(&[&cmd[..at], &format!("{}\r\n{out}\n{LOG}", &cmd[at..])])
    });
    assert_eq!(run.outcome, Ok(()));
    assert_eq!(run.files.get("/host/out.bin").as_deref(), Some(DATA));
    assert!(run.sh.now_ns <= ns(PROMPT_WAIT + POLL), "{}", run.sh.now_ns);
}

#[test]
fn j4_slow_board_without_echo_still_reports_its_tool() {
    for stage in [Stage::PushProbe, Stage::PullProbe] {
        for wait in [1500, 9000].map(Duration::from_millis) {
            let run = stage.run(BRCM, move |_, out| script(&[(Duration::ZERO, "# ".into()), (wait, out.to_owned())]));
            run.assert("不回顯，上一筆的 prompt 遲到，結果較慢", Ok(()), wait);
        }
    }
}

/// 對照：pull 收到一半時，結束標記跨過輪詢片段，或跨過沒有換行的超長片段被強制搬移的位置。
#[test]
fn j3_end_mark_split_by_the_read_position_counts() {
    let big: Vec<u8> = (0u8..=250).cycle().take(60_000).collect();
    let encoded = templates::b64encode(&big);
    for cut in 1..templates::SENTINEL_END.len() {
        let mut caps = ShellCaps::busybox_base64();
        let body = encoded.clone();
        caps.rx_timeline = Some((
            "-b64",
            Arc::new(move |cmd: &str, _: &str| {
                let (head, tail) = templates::SENTINEL_END.split_at(cut);
                script(&[
                    (Duration::ZERO, format!("{cmd}\r\n{}\r\n{body}{head}", templates::SENTINEL_BEGIN)),
                    (Duration::from_millis(700), format!("{tail}\r\n# ")),
                ])
            }),
        ));
        let mut sh = FakeShell::new(caps);
        sh.put_file("/etc/big", &big);
        let files = MemFiles::empty();
        let reply = pull_file(
            &mut sh,
            &files,
            &mut FixedIds::new(&["eeeeeeee"]),
            &PullParams {
                remote_path: "/etc/big".into(),
                local_path: Some("/host/big".into()),
                timeout: TIMEOUT,
                prompt_regex: BRCM.into(),
                source: "agent".into(),
                max_console_line_chars: None,
                path_flavor: PathFlavor::Posix,
            },
        )
        .expect("傳輸不應中止");
        assert!(is_ok(&reply), "切在第 {cut} 字：{reply:?}");
        assert_eq!(files.get("/host/big").as_deref(), Some(big.as_slice()));
    }
}

/// pull 收內容時：只收到一半的 log 命中 prompt 樣式不算結束；shell 真的回到 prompt 才立即結束。
#[test]
fn j3_only_the_shell_prompt_itself_ends_a_started_pull() {
    let second = Duration::from_secs(1);
    for partial in ["<6>", "[   12.345678] eth0: <LINK> #", "root@other:/# "] {
        let run = Stage::PullBody.run(BRCM, move |cmd, out| {
            let (begin, rest) = out.split_once('\n').expect("開始標記");
            script(&[
                (Duration::ZERO, format!("{partial}")),
                (Duration::ZERO, format!("{cmd}\r\n{begin}\r\n")),
                (Duration::ZERO, rest.to_string()),
            ])
        });
        run.assert(&format!("開始標記之前的 {partial:?}"), Ok(()), Duration::ZERO);
        // 開始收內容之後才出現的半行 log：接著 log 走完，再收到內容。log 本身是獨立的一行，不會混進內容。
        let run = Stage::PullBody.run(BRCM, move |cmd, _| {
            script(&[
                (Duration::ZERO, format!("{cmd}\r\n{}\r\n", templates::SENTINEL_BEGIN)),
                (second, partial.to_string()),
                (second, format!(" (\r\n{}\r\n{}\r\n{}\r\n# ", templates::SENTINEL_BEGIN, templates::b64encode(DATA), templates::SENTINEL_END)),
            ])
        });
        run.assert(&format!("收內容途中的 {partial:?}"), Ok(()), second * 2);
    }
    let run = Stage::PullBody.run(BRCM, move |cmd, _| {
        script(&[
            (Duration::ZERO, format!("{cmd}\r\n{}\r\nZmlu\r\n", templates::SENTINEL_BEGIN)),
            (second, "^C\r\n# ".into()),
        ])
    });
    run.assert("shell 回到 prompt", Err("PULL_PARSE_FAILED"), second);
}

/// 探測做完時 prompt 可能只收到一半（樣式在 prompt 走完之前就命中），其餘部分和下一筆命令的回顯一起到。之後 shell 回到
/// prompt 時照樣認得出來。
#[test]
fn j3_prompt_seen_only_in_part_still_ends_a_started_pull() {
    let second = Duration::from_secs(1);
    for (style, prompt, seen) in [
        (BRCM, "# ", "# "),
        (BRCM, "# ", "#"),
        (BRCM, "root@t:/tmp# ", "root@t:/tmp#"),
        // 不看行尾的樣式（例如只比對 prompt 的開頭）。
        (r"(?m)^root@t:", "root@t:/tmp# ", "root@t:"),
    ] {
        let timeline: RxTimeline = Arc::new(move |cmd, out| {
            if cmd.starts_with("if test ") {
                let body = out.strip_suffix("# ").expect("prompt");
                return at_once(&[&format!("{cmd}\r\n{body}{seen}")]);
            }
            let rest = &prompt[seen.len()..];
            script(&[
                (Duration::ZERO, format!("{rest}{cmd}\r\n{}\r\nZmlu\r\n", templates::SENTINEL_BEGIN)),
                (second, format!("^C\r\n{prompt}")),
            ])
        });
        let run = Stage::PullBody.run_all(style, "", timeline);
        run.assert(&format!("探測時只看到 {seen:?}，shell 回到 {prompt:?}"), Err("PULL_PARSE_FAILED"), second);
    }
}

// ─────────────────────────── J5 ───────────────────────────

/// 別的檔案（或舊內容）的 digest。
const OTHER: &str = "00000000000000000000000000000000";

/// 假 shell 對讀 checksum 命令的輸出 → `(這次傳輸的標記, digest, 分隔與檔名, 結果標記與 prompt)`。
fn checksum_parts(out: &str) -> (&str, &str, &str, &str) {
    let (line, rest) = out.split_once('\n').expect("md5sum 的輸出");
    let at = line.find(&templates::md5_hex(DATA)).expect("檔案內容的 digest");
    (&line[..at], &line[at..at + 32], &line[at + 32..], rest)
}

/// `(這次傳輸的標記, digest, 分隔與檔名, 遠端路徑) -> 結果標記之前的輸出`。
type ChecksumOutput = fn(&str, &str, &str, &str) -> String;

/// 每一列各跑 push 與 pull、有回顯與沒有回顯。
fn each_checksum(rows: &[(&str, ChecksumOutput)], expect: Result<(), &'static str>) {
    let mut wrong = Vec::new();
    for (stage, path) in [(Stage::PushMd5, "/tmp/.sw_upload_0123456789ab"), (Stage::PullMd5, "/etc/cfg#1.bin")] {
        for &(what, output) in rows {
            for echo in [true, false] {
                let run = stage.run(BRCM, move |cmd, out| {
                    let (mark, digest, name, rest) = checksum_parts(out);
                    let echo = if echo { format!("{cmd}\r\n") } else { String::new() };
                    at_once(&[&format!("{echo}{}{rest}", output(mark, digest, name, path))])
                });
                if run.outcome != expect.map_err(str::to_string) || run.sh.now_ns != 0 {
                    wrong.push(format!("{stage:?} {what}（回顯：{echo}）：{:?}", run.outcome));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "應為 {expect:?}：\n{}", wrong.join("\n"));
}

/// 兩個標記之間那一行 digest 就是答案，標記前後有什麼別的輸出都不影響。md5sum 自己的分隔與檔名在真的 shell 上驗，見
/// [`j5_checksum_does_not_depend_on_the_state_of_the_shell`]。
#[test]
fn j5_checksum_is_the_one_between_the_marks() {
    each_checksum(
        &[
            ("之後的 log 含有別的 digest", |m, d, n, _| format!("{m}{d}{n}\r\n[worker] {OTHER} verified\r\n")),
            ("之後的 log 是同一個路徑", |m, d, n, p| format!("{m}{d}{n}\r\n[worker] {OTHER}  {p}\r\n")),
            ("之前的 log 含有別的 digest", |m, d, n, _| format!("[worker] {OTHER} verified\r\n{m}{d}{n}\r\n")),
            ("之前的 log 是同一個路徑", |m, d, n, p| format!("[worker] {OTHER}  {p}\r\n{m}{d}{n}\r\n")),
            ("之前的 log 以 digest 開頭", |m, d, n, _| format!("{OTHER} old\r\n{m}{d}{n}\r\n")),
            ("之前的 log 在行首、同一個路徑", |m, d, n, p| format!("{OTHER}  {p}\r\n{m}{d}{n}\r\n")),
            ("之前的 log 也是從 stdin 讀的", |m, d, n, _| format!("{OTHER}  -\r\n{m}{d}{n}\r\n")),
            ("黏在以空格結尾的 log 後面", |m, d, n, _| format!("{PARTIAL_LOG}{m}{d}{n}\r\n")),
            ("黏在以冒號結尾的 log 後面", |m, d, n, _| format!("[worker] online:{m}{d}{n}\r\n")),
            ("黏在十六進位字元後面", |m, d, n, _| format!("[worker] id={OTHER}{m}{d}{n}\r\n")),
            ("黏在反斜線後面", |m, d, n, _| format!("\\{m}{d}{n}\r\n")),
            ("接在遲到的 prompt 後面", |m, d, n, _| format!("# {m}{d}{n}\r\n")),
            ("後面直接接 log", |m, d, n, _| format!("{m}{d}{n}{LOG}")),
            ("set -x 的追蹤", |m, d, n, _| {
                let result = m.replace("ft-", "").replace('=', "_42");
                format!("+ printf %s {OTHER} {d} {result}\r\n{m}{d}{n}\r\n")
            }),
            ("標記之後插進別的 log", |m, d, n, _| format!("{m}{LOG}{d}{n}\r\n")),
            ("標記之後只有換行", |m, d, n, _| format!("{m}\r\n{d}{n}\r\n")),
            ("標記之後的 log 在行中有別的 digest", |m, d, n, _| format!("{m}[worker] {OTHER}\r\n{d}{n}\r\n")),
            ("檔名中間插進 log", |m, d, _, _| format!("{m}{d}  {LOG}-\r\n")),
            ("md5sum 的說明含有結果標記的前綴", |m, d, n, _| format!("{m}tool: SW_XFER_MD5_MODE=stdin\r\n{d}{n}\r\n")),
            ("同上，在 digest 之後", |m, d, n, _| format!("{m}{d}{n}\r\ntool: SW_XFER_MD5_, SW_XFER_MD5_4\r\n")),
            ("同一個 digest 又印一次", |m, d, n, p| format!("{m}{d}{n}\r\n{}  {p}\r\n", d.to_uppercase())),
        ],
        Ok(()),
    );
}

/// 兩個標記之間讀不出唯一的 digest：回讀不到，不得改用標記之外的 digest，也不得猜。
#[test]
fn j5_interrupted_checksum_is_not_replaced_by_another_one() {
    each_checksum(
        &[
            ("標記之後插進同一個路徑的 log", |m, d, n, p| format!("{m}{OTHER}  {p}\r\n{d}{n}\r\n")),
            ("標記之後插進單獨一行 digest", |m, d, n, _| format!("{m}{OTHER}\r\n{d}{n}\r\n")),
            ("標記之後插進也是從 stdin 讀的 log", |m, d, n, _| format!("{m}{OTHER}  -\r\n{d}{n}\r\n")),
            ("digest 之後插進同一個路徑的 log", |m, d, n, p| format!("{m}{d}{n}\r\n{OTHER}  {p}\r\n")),
            ("digest 之後插進單獨一行 digest", |m, d, n, _| format!("{m}{d}{n}\r\n{OTHER}\r\n")),
            ("標記從中間斷開", |m, d, n, p| {
                format!("{}[worker] {OTHER}  {p}\r\n{}{d}{n}\r\n", &m[..m.len() / 2], &m[m.len() / 2..])
            }),
            ("digest 從中間斷開", |m, d, n, p| {
                format!("{m}{}[worker] {OTHER}  {p}\r\n{}{n}\r\n", &d[..16], &d[16..])
            }),
            ("digest 之後立即插進 log", |m, d, n, p| format!("{m}{d}[worker] {OTHER}  {p}\r\n{n}\r\n")),
            ("少一個字元", |m, d, n, p| format!("{OTHER}  {p}\r\n{m}{}{n}\r\n", &d[1..])),
            ("多一個字元", |m, d, n, p| format!("{OTHER}  {p}\r\n{m}{d}0{n}\r\n")),
            ("連續 64 個字元", |m, d, n, p| format!("{OTHER}  {p}\r\n{m}{d}{OTHER}{n}\r\n")),
            ("沒有 digest", |m, _, _, p| format!("{OTHER}  {p}\r\n{m}\r\n")),
            ("沒有輸出，結果標記緊接在後", |m, _, _, p| format!("{OTHER}  {p}\r\n{m}")),
            ("只在行首以外的欄位", |m, d, _, _| format!("{m}tool build {d}\r\n")),
            ("沒有標記", |_, d, n, p| format!("{d}{n}\r\n{d}  {p}\r\n")),
        ],
        Err("CHECKSUM_VERIFY_FAILED"),
    );
    // 自己的 digest 不成行，插進來的 log 剛好是一行合法的：分不出來，照那一行比對，不會說成功。
    each_checksum(
        &[
            ("少一個字元", |m, d, n, p| format!("{m}{}{n}\r\n{OTHER}  {p}\r\n", &d[1..])),
            ("多一個字元", |m, d, n, p| format!("{m}{d}0{n}\r\n{OTHER}  {p}\r\n")),
            ("連續 64 個字元", |m, d, n, p| format!("{m}{d}{OTHER}{n}\r\n{OTHER}  {p}\r\n")),
            ("沒有 digest", |m, _, _, p| format!("{m}\r\n{OTHER}  {p}\r\n")),
        ],
        Err("CHECKSUM_MISMATCH"),
    );
}

/// 檔名是固定的標記文字，包括在回顯裡剛好獨立成行：不是結果。結果標記不必獨立成行。回顯 3 秒之後才有輸出，看到結果標記就要
/// 立即回覆。
#[test]
fn j5_checksum_of_a_file_named_like_the_result_mark() {
    const LATER: Duration = Duration::from_secs(3);
    type Output = fn(&str, &str, &str) -> String;
    let rows: [(&str, Output, Option<&str>); 7] = [
        ("照常", |m, d, r| format!("{m}{d}  -\r\n{r}42\r\n"), None),
        ("md5sum 的輸出沒有換行", |m, d, r| format!("{m}{d}{r}42\r\n"), None),
        ("同上，有檔名", |m, d, r| format!("{m}{d}  -{r}42\r\n"), None),
        ("結果標記接在 log 後面", |m, d, r| format!("{m}{d}  -\r\n[worker] {r}42\r\n"), None),
        ("結果標記後面直接接 log", |m, d, r| format!("{m}{d}  -\r\n{r}42{LOG}"), None),
        ("失敗，沒有輸出", |m, _, r| format!("{m}{r}43\r\n"), Some("CHECKSUM_VERIFY_FAILED")),
        ("同上，後面直接接 log", |m, _, r| format!("{m}{r}43{LOG}"), Some("CHECKSUM_VERIFY_FAILED")),
    ];
    let mut wrong = Vec::new();
    for remote in ["/etc/SW_XFER_MD5_42", "/etc/SW_XFER_MD5_43", "/etc/a\nSW_XFER_MD5_42\nb", "/etc/a\nSW_XFER_MD5_43\nb"] {
        for (what, output, expect) in rows {
            let (reply, sh) = transfer_named(true, remote, "-md5", move |cmd, out| {
                let (mark, digest, _, rest) = checksum_parts(out);
                let result = rest.strip_suffix("42\n# ").expect("結果標記與 prompt");
                let own = format!("{}# ", output(mark, digest, result));
                script(&[(Duration::ZERO, format!("{}\r\n", cmd.replace('\n', "\r\n"))), (LATER, own)])
            });
            if is_ok(&reply) != expect.is_none() || code(&reply).as_deref() != expect || sh.now_ns != ns(LATER) {
                wrong.push(format!("{remote:?} {what}：{reply:?}，應為 {expect:?}；經過 {} ns", sh.now_ns));
            }
        }
    }
    assert!(wrong.is_empty(), "{} 種不符：\n{}", wrong.len(), wrong.join("\n"));
}

/// 工具的說明或檔名剛好像固定寫法的結果標記，甚至獨立成行：都不是這次傳輸的結果，不論在 digest 之前或之後。
#[test]
fn j5_fixed_text_is_never_the_checksum_result() {
    const LATER: Duration = Duration::from_secs(3);
    let mut wrong = Vec::new();
    for remote in ["/etc/plain", "/etc/SW_XFER_MD5_64BIT", "/etc/SW_XFER_MD5_42"] {
        for text in ["tool: SW_XFER_MD5_64BIT=1", "SW_XFER_MD5_64BIT", "SW_XFER_MD5_42", "SW_XFER_MD5_43", "SW_XFER_MV_42"] {
            for before in [true, false] {
                // 說明先到，其餘晚 3 秒：不得在說明到達時就判定做完。
                let (reply, sh) = transfer_named(true, remote, "-md5", move |cmd, out| {
                    let (mark, digest, name, rest) = checksum_parts(out);
                    let (first, then) = if before {
                        (format!("{mark}{text}\r\n"), format!("{digest}{name}\r\n{rest}"))
                    } else {
                        (format!("{mark}{digest}{name}\r\n{text}\r\n"), rest.to_string())
                    };
                    script(&[(Duration::ZERO, format!("{cmd}\r\n{first}")), (LATER, then)])
                });
                if !is_ok(&reply) || sh.now_ns != ns(LATER) {
                    wrong.push(format!("{remote} {text:?}（digest 之前：{before}）：{reply:?}；經過 {} ns", sh.now_ns));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} 種不符：\n{}", wrong.len(), wrong.join("\n"));
}

/// 回顯在任何位置折行，或被數字開頭的 log（包括這個檔案自己的 digest）打斷，都不是結果。回顯先到、輸出晚 3 秒：要等到輸出。
#[test]
fn j5_echo_is_never_the_checksum_result() {
    const LATER: Duration = Duration::from_secs(3);
    let own_digest = format!("{}  /etc/cfg#1.bin\r\n", templates::md5_hex(DATA));
    let logs = [own_digest, "42 usb\r\n".into(), "169.254.1.1 up\r\n".into()];
    let mut wrong = Vec::new();
    for stage in [Stage::PushMd5, Stage::PullMd5] {
        let mut check = |what: String, broken: Arc<dyn Fn(&str) -> String + Send + Sync>| {
            let run = stage.run(BRCM, move |cmd, out| {
                script(&[(Duration::ZERO, format!("{}\r\n", broken(cmd))), (LATER, out.to_string())])
            });
            if run.outcome != Ok(()) || run.sh.now_ns != ns(LATER) {
                wrong.push(format!("{stage:?} {what}：{:?}，經過 {} ns", run.outcome, run.sh.now_ns));
            }
        };
        let path = if stage == Stage::PushMd5 { "/tmp/.sw_upload_0123456789ab" } else { "/etc/cfg#1.bin" };
        let len = templates::checksum_command(path, "ft-0123abcd").len();
        for piece in FOLDS.map(str::to_string).iter().chain(&logs) {
            for at in 1..len {
                let inside = piece.clone();
                check(format!("第 {at} 字插進 {piece:?}"), Arc::new(move |cmd| format!("{}{inside}{}", &cmd[..at], &cmd[at..])));
            }
        }
        // 剛好在結果標記的前面折行，後面又插進 log。
        for (fold, log) in FOLDS.into_iter().flat_map(|fold| logs.iter().map(move |log| (fold, log.clone()))) {
            check(format!("折行 {fold:?} 又插進 {log:?}"), Arc::new(move |cmd| {
                let (start, end) = (cmd.rfind("SW_").expect("結果標記"), cmd.rfind("$((").expect("結束碼"));
                format!("{}{fold}{}{log}{}", &cmd[..start], &cmd[start..end], &cmd[end..])
            }));
        }
    }
    assert!(wrong.is_empty(), "{} 種不符：\n{}", wrong.len(), wrong.join("\n"));
}

/// 兩段 log 分別插在回顯的不同位置，第二段剛好接在其中一個標記的前綴後面：不知道這次的隨機值就湊不出任何標記。
#[test]
fn j5_echo_broken_twice_is_never_a_checksum_mark() {
    const LATER: Duration = Duration::from_secs(3);
    let mut wrong = Vec::new();
    for stage in [Stage::PushMd5, Stage::PullMd5] {
        // 第一段停在標記的開頭、還沒換行；第二段補上標記的結尾。
        for first in ["uart rx\r\n", "", "USB S", "USB SW", "USB SW_", "USB SW_ft-"] {
            for (second, before) in [("42 usb\r\n", "$(("), ("_42 usb\r\n", "$(("), ("169.254.1.1 up\r\n", "$(("), ("=0\r\n", "=%s")] {
                for back in 0..32 {
                    let run = stage.run(BRCM, move |cmd, out| {
                        let end = cmd.rfind(before).expect("標記的結尾");
                        let start = end - back;
                        let echo = format!("{}{first}{}{second}{}", &cmd[..start], &cmd[start..end], &cmd[end..]);
                        script(&[(Duration::ZERO, format!("{echo}\r\n")), (LATER, out.to_string())])
                    });
                    if run.outcome != Ok(()) || run.sh.now_ns != ns(LATER) {
                        let what = format!("{stage:?} {first:?} 在 {before:?} 之前 {back} 字，再插進 {second:?}");
                        wrong.push(format!("{what}：{:?}，經過 {} ns", run.outcome, run.sh.now_ns));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} 種不符：\n{}", wrong.len(), wrong.join("\n"));
}

/// 上一項的實例（審查者的反例）：檔名像固定寫法的標記，兩段 log 都有換行。
#[test]
fn j5_echo_broken_around_the_result_mark_waits_for_the_output() {
    const LATER: Duration = Duration::from_secs(3);
    let (reply, sh) = transfer_named(true, "/etc/SW_XFER_MD5_42", "-md5", |cmd, out| {
        let (quote, end) = (cmd.rfind("echo ").expect("結果標記") + 5, cmd.rfind("$((").expect("結束碼"));
        // 緊接在 `echo ` 與它的引號（如果有）之後。
        let start = quote + usize::from(cmd[quote..].starts_with('"'));
        let echo = format!("{}uart rx\r\n{}42 usb\r\n{}", &cmd[..start], &cmd[start..end], &cmd[end..]);
        script(&[(Duration::ZERO, format!("{echo}\r\n")), (LATER, out.to_string())])
    });
    assert!(is_ok(&reply), "{reply:?}");
    assert_eq!(sh.now_ns, ns(LATER));
}

/// 結果標記被 log 從中間切斷：不知道命令做完了沒有，等到期限；已經收到的 digest 也不採用。
#[test]
fn j5_checksum_without_its_result_mark_is_not_used() {
    for stage in [Stage::PushMd5, Stage::PullMd5] {
        for cut in 1.."SW_eeeeeeee_42".len() {
            let run = stage.run(BRCM, move |cmd, out| {
                let (.., rest) = checksum_parts(out);
                let at = out.len() - rest.len() + cut;
                at_once(&[&format!("{cmd}\r\n{}{LOG}{}", &out[..at], &out[at..])])
            });
            run.assert(&format!("結果標記斷在第 {cut} 字"), Err("CHECKSUM_VERIFY_FAILED"), TIMEOUT);
        }
    }
}

/// 回顯完整之前、之中的 log 印出同一個路徑、格式正確的 digest：都不是這筆命令的輸出。
#[test]
fn j5_checksum_ignores_a_log_before_or_inside_the_echo() {
    for (stage, path) in [(Stage::PushMd5, "/tmp/.sw_upload_0123456789ab"), (Stage::PullMd5, "/etc/cfg#1.bin")] {
        for log in [format!("[worker] {OTHER}  {path}\r\n"), format!("{OTHER}  {path}\r\n"), format!("{OTHER}  -\r\n")] {
            let before = log.clone();
            let run = stage.run(BRCM, move |cmd, out| at_once(&[&format!("{before}# {cmd}\r\n{out}")]));
            run.assert(&format!("回顯之前的 {log:?}"), Ok(()), Duration::ZERO);
            // 在回顯的每個位置打斷，包含標記的各個部分之後。
            let cuts = Arc::new(std::sync::atomic::AtomicUsize::new(1));
            let mut at = 0;
            while at < cuts.load(std::sync::atomic::Ordering::SeqCst) {
                let (inside, len) = (log.clone(), Arc::clone(&cuts));
                let run = stage.run(BRCM, move |cmd, out| {
                    len.store(cmd.len(), std::sync::atomic::Ordering::SeqCst);
                    at_once(&[&format!("{}{inside}{}\r\n{out}", &cmd[..at], &cmd[at..])])
                });
                run.assert(&format!("在回顯第 {at} 字插進 {log:?}"), Ok(()), Duration::ZERO);
                at += 1;
            }
        }
    }
}

/// 遠端路徑不影響判讀：引號、空白、跳脫字元、換行，或檔名本身就是 32 個十六進位字元（回顯剛好在它前面折行）。
#[test]
fn j5_checksum_does_not_depend_on_the_remote_path() {
    const NAME: &str = "ffffffffffffffffffffffffffffffff";
    let plain = ["/etc/it's", "/etc/a b", "/etc/a\\b", "/etc/a\nb", "/etc/a!b", "/etc/a\"b", "/etc/a  -", "-rf"];
    let named = [format!("/etc/{NAME}"), format!("/etc/a {NAME} b"), format!("/etc/a={NAME}  -")];
    for remote in plain.map(str::to_string).iter().chain(&named) {
        let (reply, _) = transfer_named(true, remote, "-md5", |cmd, out| at_once(&[&format!("{cmd}\r\n{out}")]));
        assert!(is_ok(&reply), "{remote:?}：{reply:?}");
    }
    for remote in named {
        for fold in FOLDS {
            let (reply, _) = transfer_named(true, &remote, "-md5", move |cmd, out| {
                let (before, rest) = cmd.split_at(cmd.find(NAME).expect("命令裡的檔名"));
                at_once(&[&format!("{before}{fold}{rest}\r\n{out}")])
            });
            assert!(is_ok(&reply), "{remote}，折行 {fold:?}：{reply:?}");
        }
    }
}

/// 凍結的 Python golden 中，各種 md5sum 輸出（沒有標記）逐列從正式入口 `pull_file` 重放：一律不採用；同一段之後才有這筆命令
/// 自己的輸出時，讀到的是自己的。
#[test]
fn j5_golden_checksum_lines_without_the_mark_are_never_used() {
    let golden = include_str!("../../../contracts/golden/file_transfer.ndjson");
    let mut replayed = 0;
    for line in golden.lines() {
        let Ok(PyValue::Dict(row)) = sw_proto::pyjson::loads(line) else { panic!("{line}") };
        if row.get("fn").and_then(PyValue::as_str) != Some("remote_md5_from_output") {
            continue;
        }
        let Some(PyValue::List(args)) = row.get("args") else { panic!("{line}") };
        let [raw, python_cmd] = [0, 1].map(|at| args[at].as_str().expect("字串").to_string());
        let (alone, cmd) = (raw.clone(), python_cmd.clone());
        let (reply, _) =
            transfer_named(true, "/tmp/a", "-md5", move |sent, _| at_once(&[&alone.replacen(&cmd, sent, 1)]));
        assert_eq!(code(&reply).as_deref(), Some("CHECKSUM_VERIFY_FAILED"), "{line}：{reply:?}");
        let (reply, _) = transfer_named(true, "/tmp/a", "-md5", move |sent, out| {
            let before = raw.replacen(&python_cmd, sent, 1).replace(templates::MD5_SENTINEL, "");
            at_once(&[&format!("{before}{out}")])
        });
        assert!(is_ok(&reply), "{line}：{reply:?}");
        replayed += 1;
    }
    assert!(replayed >= 100, "golden 只有 {replayed} 列");
}

/// 終端折行時夾進回顯的文字。
const FOLDS: [&str; 4] = ["\r\n", " \r", "\x1b[K\r\n", "\r\n\x1b[J"];

/// 每 `width` 個字元折行一次的回顯。
fn folded(cmd: &str, width: usize, fold: &str) -> String {
    let chars: Vec<char> = cmd.chars().collect();
    chars.chunks(width).map(|line| line.iter().collect::<String>()).collect::<Vec<_>>().join(fold)
}

/// 探測沒有結果標記：只有這次探測的回顯之後的 shell 錯誤才是它的錯誤；回顯不一定是連續的一段。
#[test]
fn j5_shell_error_is_told_apart_by_a_broken_echo() {
    const LATE: &str = "sh: x: permission denied\r\n# ";
    const OWN: &str = "sh: syntax error: unexpected \"then\"\r\n# ";
    let echoes: [(&str, fn(&str) -> Vec<String>); 5] = [
        ("折行", |cmd| {
            let widths = [80, 33, 7];
            widths.iter().flat_map(|width| FOLDS.map(|fold| folded(cmd, *width, fold) + "\r\n")).collect()
        }),
        ("被 log 打斷", |cmd| {
            let cuts = [100, cmd.len() - 6];
            cuts.iter().map(|cut| format!("{}\r\n{LOG}{}\r\n", &cmd[..*cut], &cmd[*cut..])).collect()
        }),
        ("被截短", |cmd| vec![format!("{}\r\n", &cmd[..150])]),
        ("水平捲動，只剩結尾", |cmd| vec![format!("<{}\r\n", &cmd[200..])]),
        ("前一筆命令還在執行時先回顯一次", |cmd| {
            vec![format!("{cmd}\r\n{LATE}{cmd}\r\n"), format!("{cmd}\r\n{LATE}{}\r\n", &cmd[..150])]
        }),
    ];
    for stage in [Stage::PushProbe, Stage::PullProbe] {
        for (what, echo) in echoes {
            for variant in 0..echo(&"x".repeat(300)).len() {
                for (own, expect) in [("", "TRANSFER_TIMEOUT"), (OWN, "TRANSFER_PROBE_FAILED")] {
                    let run = stage.run(BRCM, move |cmd, _| at_once(&[LATE, &echo(cmd)[variant], own]));
                    run.assert(&format!("{what} #{variant}，自己的錯誤 {own:?}"), Err(expect), TIMEOUT);
                }
            }
        }
    }
}

/// 診斷訊息引用這次命令的開頭、結尾或整筆：那一行是錯誤，不是回顯。
#[test]
fn j5_shell_error_quoting_the_command_is_still_reported() {
    let quotes: [(&str, fn(&str) -> String); 13] = [
        ("開頭 32 字元", |cmd| format!("sh: syntax error near '{}'", &cmd[..32])),
        ("開頭 32 字元，錯誤在後面", |cmd| format!("sh: {}: bad substitution", &cmd[..32])),
        ("結尾 60 字元", |cmd| format!("sh: syntax error near '{}'", &cmd[cmd.len() - 60..])),
        ("整筆，有引號", |cmd| format!("sh: syntax error near '{cmd}'")),
        ("整筆，沒有引號", |cmd| format!("sh: syntax error: {cmd}")),
        ("整筆，後面還有別的字", |cmd| format!("sh: syntax error: {cmd} (line 1)")),
        ("錯誤的下一行才是整筆", |cmd| format!("bash: syntax error near unexpected token `fi'\r\nbash: `{cmd}'")),
        ("錯誤的下一行才是整筆，沒有引號", |cmd| format!("bash: syntax error near unexpected token `fi'\r\nbash: {cmd}")),
        // 引用之前剛好以 prompt 字元結尾：行首是 shell 的名稱，整行都是診斷。
        ("以 > 接開頭", |cmd| format!("sh: syntax error in command> {}", &cmd[..32])),
        ("以 # 接開頭", |cmd| format!("-sh: syntax error # {}", &cmd[..32])),
        ("以 $ 接開頭", |cmd| format!("/bin/sh: line 1: syntax error$ {}", &cmd[..32])),
        ("以 > 接開頭，還沒走完", |cmd| format!("-bash: bad substitution > {}", &cmd[..20])),
        ("以 > 接整筆", |cmd| format!("ash: syntax error in command> {cmd}")),
    ];
    let mut wrong = Vec::new();
    for stage in [Stage::PushProbe, Stage::PullProbe] {
        for prompt in [BRCM, TAIL, OPEN] {
            for (what, quote) in quotes {
                for (before, echo) in [("", false), ("# ", false), ("", true), ("# ", true)] {
                    let run = stage.run(prompt, move |cmd, _| {
                        let echo = if echo { format!("{cmd}\r\n") } else { String::new() };
                        at_once(&[&format!("{before}{echo}{}\r\n# ", quote(cmd))])
                    });
                    if run.outcome != Err("TRANSFER_PROBE_FAILED".into()) || run.sh.now_ns != ns(TIMEOUT) {
                        wrong.push(format!("{stage:?} {prompt} {what}，{before:?}，回顯 {echo}：{:?}", run.outcome));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} 種不符：\n{}", wrong.len(), wrong.join("\n"));
}

/// 目前目錄的名稱含有錯誤關鍵字：prompt 裡的不是診斷，後面的回顯照樣認得；診斷寫在 prompt 後面、同一行時仍是錯誤。
#[test]
fn j5_prompt_naming_an_error_is_not_a_shell_error() {
    const OWN: &str = "sh: syntax error: unexpected \"then\"\r\n";
    let rows: [(&str, fn(&str) -> String, &str); 9] = [
        ("完整回顯", |cmd| format!("{cmd}\r\n"), "TRANSFER_TIMEOUT"),
        ("折行", |cmd| folded(cmd, 80, "\r\n") + "\r\n", "TRANSFER_TIMEOUT"),
        ("被截短", |cmd| format!("{}\r\n", &cmd[..150]), "TRANSFER_TIMEOUT"),
        ("回顯之後有錯誤", |cmd| format!("{cmd}\r\n{OWN}"), "TRANSFER_PROBE_FAILED"),
        ("回顯之後的錯誤引用命令", |cmd| format!("{cmd}\r\nsh: syntax error: {cmd}\r\n"), "TRANSFER_PROBE_FAILED"),
        ("同一行是引用命令開頭的錯誤", |cmd| format!("sh: syntax error near '{}'\r\n", &cmd[..32]), "TRANSFER_PROBE_FAILED"),
        ("同一行是引用整筆命令的錯誤", |cmd| format!("sh: syntax error: {cmd}\r\n"), "TRANSFER_PROBE_FAILED"),
        ("同一行的錯誤以 > 接命令開頭", |cmd| format!("sh: syntax error in command> {}\r\n", &cmd[..32]), "TRANSFER_PROBE_FAILED"),
        ("下一行的錯誤以 > 接命令開頭", |cmd| format!("{cmd}\r\nsh: syntax error in command> {}\r\n", &cmd[..32]), "TRANSFER_PROBE_FAILED"),
    ];
    let mut wrong = Vec::new();
    for stage in [Stage::PushProbe, Stage::PullProbe] {
        // 最後兩種：出貨 passthrough profile 的樣式，以及只比對 prompt 開頭的樣式。
        for prompt in [BRCM, TAIL, OPEN, ".*", r"(?m)^root@t:"] {
            for shown in ["root@t:/tmp/permission denied# ", "log\r\nroot@t:/tmp/syntax error# "] {
                for (what, rest, expect) in rows {
                    let run = stage.run(prompt, move |cmd, _| at_once(&[&format!("{shown}{}", rest(cmd))]));
                    if run.outcome != Err(expect.into()) || run.sh.now_ns != ns(TIMEOUT) {
                        wrong.push(format!("{stage:?} {prompt} {shown:?} {what}：{:?}，應為 {expect}", run.outcome));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} 種不符：\n{}", wrong.len(), wrong.join("\n"));
}

/// 測試用的互動 shell。`--noediting`：沒有終端時 readline 會把輸入的命令再印一次。
#[cfg(all(test, unix))]
const SHELLS: [&[&str]; 2] = [&["sh", "-i"], &["bash", "--norc", "--noediting", "-i"]];

/// 在 `dir` 以互動 shell 執行 `script`，回它的輸出；`stderr`：連同 prompt、錯誤訊息與 `set -x` 的追蹤，照印出的順序。
#[cfg(all(test, unix))]
fn interactive(shell: &[&str], dir: &std::path::Path, script: &str, stderr: bool) -> String {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    // setsid：從終端執行測試時，互動 shell 不得接管那個終端。HOME：沒有設定時 bash 會自己查出使用者的家目錄，結束時把這些
    // 命令寫進 `~/.bash_history` 並截短它。
    let mut child = Command::new("setsid")
        .args(["sh", "-c", if stderr { "exec \"$@\" 2>&1" } else { "exec \"$@\" 2>/dev/null" }, "sh"])
        .args(shell)
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("PS1", "# ")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("{shell:?}：{error}"));
    // shell 提早退出時寫入會失敗，由呼叫端的檢查指出是哪一筆命令。
    let _ = child.stdin.take().expect("stdin").write_all(script.as_bytes());
    String::from_utf8(child.wait_with_output().expect("shell 結束").stdout).expect("UTF-8")
}

/// 真的互動 shell 開了 `set -e`：命令失敗時照樣印出失敗標記，shell 不退出，下一行照常執行。checksum 命令另外核對讀到的
/// digest：檔案在時就是它的內容，與路徑、md5sum 印出的分隔與檔名都無關；不存在、是目錄，或沒有 md5sum 時讀不到。
#[cfg(all(test, unix))]
#[test]
fn j5_failed_command_does_not_end_an_errexit_shell() {
    use sw_core::file_transfer::result_mark::{Mark, ResultMarks, PULL_MARKS};
    use sw_core::file_transfer::rx_match::checksum_in;

    let dir = tempfile::tempdir().expect("暫存目錄");
    std::fs::create_dir(dir.path().join("dir")).unwrap();
    let marked = |template: String, prefixes: &[&'static str]| {
        (templates::with_status(&template), prefixes.iter().map(|prefix| Mark::Status(prefix)).collect::<Vec<_>>())
    };
    let decoder = || marked(templates::decoder_probe_command(), &["SW_XFER_DECODER_B64_", "SW_XFER_DECODER_OPENSSL_"]);
    let encoder = || marked(templates::encoder_probe_command(), &["SW_XFER_ENCODER_B64_", "SW_XFER_ENCODER_OPENSSL_"]);
    let chunk = |op, path| marked(templates::chunk_command("QUJD", "base64", op, path).unwrap(), &["SW_XFER_CHUNK_"]);
    const ID: &str = "ft-0123abcd";
    let md5 = |path| (templates::checksum_command(path, ID), vec![]);
    let mv = |from, to| marked(templates::mv_command(from, to), &["SW_XFER_MV_"]);
    let cleanup = |path| marked(templates::cleanup_command(path), &["SW_XFER_CLEANUP_"]);
    let pull = |path| (templates::pull_command(path, "base64").unwrap(), PULL_MARKS.to_vec());
    // `(先執行的設定, (命令, 它的標記), 是否成功)`；同一個 shell 依序執行，前面留下的檔案給後面用。
    let mut steps = vec![
        ("", decoder(), true),
        ("", encoder(), true),
        ("", chunk(">", "a"), true),
        ("", chunk(">>", "a"), true),
        ("", md5("a"), true),
        ("", pull("a"), true),
        ("", mv("a", "b"), true),
        ("", cleanup("b"), true),
        ("", chunk(">", "missing/a"), false),
        ("", md5("missing"), false),
        ("", md5("dir"), false),
        ("", pull("missing"), false),
        ("", mv("missing", "b"), false),
        ("", cleanup("dir"), false),
    ];
    // 最後兩個檔名：像 checksum，以及像固定寫法的結果標記。
    let names = ["it's", "a b", "a\\b", "a\nb", "a!b", "a\"b", "a  -", "$(x)", "*"];
    for path in names.into_iter().chain(["ffffffffffffffffffffffffffffffff", "SW_XFER_MD5_42"]) {
        let written = [chunk(">", path), chunk(">>", path), md5(path), pull(path), mv(path, "moved")];
        steps.extend(written.map(|step| ("", step, true)));
        steps.push(("", md5(path), false));
    }
    // `mv` 會把 `-` 開頭的檔名當成選項，這裡只看讀取。
    steps.extend([chunk(">", "-rf"), chunk(">>", "-rf"), md5("-rf"), pull("-rf")].map(|step| ("", step, true)));
    for step in [decoder(), encoder(), md5("moved")] {
        steps.push(("PATH=/nonexistent", step, false));
    }
    // 各種 md5sum 讀 stdin 時的輸出。
    let digest = templates::md5_hex(b"ABCABC");
    let formats = ["", "  -", " *-", "  "].map(|name| format!("md5sum() {{ printf '%s\\n' '{digest}{name}'; }}"));
    steps.extend(formats.iter().map(|setup| (setup.as_str(), md5("moved"), true)));
    for shell in SHELLS {
        let mut script = String::from("set -e\n");
        for (at, (setup, (cmd, _), _)) in steps.iter().enumerate() {
            script.push_str(&format!("{setup}\n{cmd}\nprintf '%s\\n' ALIVE-{at}\n"));
        }
        let output = interactive(shell, dir.path(), &script, false);
        let mut rest = output.as_str();
        for (at, (_, (cmd, marks), ok)) in steps.iter().enumerate() {
            let Some((own, after)) = rest.split_once(&format!("ALIVE-{at}\n")) else {
                panic!("{shell:?}：執行 `{cmd}` 之後 shell 已退出：{rest}")
            };
            let is_md5 = cmd.contains("md5sum");
            let marks = if is_md5 { ResultMarks::checksum(ID) } else { ResultMarks::new(cmd, marks) };
            assert_eq!(marks.find(own).map(|found| found.ok), Some(*ok), "{shell:?}：{cmd}：{own}");
            if is_md5 {
                assert_eq!(checksum_in(own, ID), ok.then(|| digest.clone()), "{shell:?}：{cmd}：{own}");
            }
            rest = after;
        }
    }
}

/// 操作者的 shell 可能已有的狀態（選項、唯讀變數、`IFS`）與 md5sum 可能的輸出格式，都不影響 checksum：真的 shell 印出的
/// 內容交給正式入口 `pull_file`，而且結果標記一到就要讀得到（後面的輸出晚 2 秒才來）；shell 也要能繼續執行下一行。檔名像固定
/// 寫法的結果標記時也一樣。
#[cfg(all(test, unix))]
#[test]
fn j5_checksum_does_not_depend_on_the_state_of_the_shell() {
    let dir = tempfile::tempdir().expect("暫存目錄");
    let remotes = ["a b", templates::MD5_SENTINEL, "SW_XFER_MD5_64BIT"].map(|name| {
        std::fs::write(dir.path().join(name), DATA).unwrap();
        dir.path().join(name).to_str().expect("UTF-8").to_string()
    });
    let prints = |text: &str| {
        let text = text.replace("{d}", &templates::md5_hex(DATA)).replace("{other}", OTHER);
        format!("md5sum() {{ printf '{text}'; }}")
    };
    let readable = [
        "",
        "set -e",
        "set -ex",
        "set -eu",
        "set -ev",
        "set -e; readonly s=keep",
        "set -f",
        "set -e; readonly IFS",
        "set -e; readonly IFS=:",
        "readonly IFS=0123456789abcdef",
        "IFS=:",
        "IFS=_",
        "IFS=",
        "IFS=0123456789abcdef",
        &prints("{d}  -\\n"),
        &prints("{d} *-\\n"),
        &prints("{d}\\t-\\n"),
        &prints("{d}\\n"),
        &prints("{d}"),
        &prints("  {d}  -\\n"),
        &prints("md5sum 1.0\\n{d}  -\\n"),
        &prints("build {other}\\n{d}  -\\n"),
        &prints("tool: SW_XFER_MD5_MODE=stdin\\n{d}  -\\n"),
        &prints("{d}  -\\ntool: SW_XFER_MD5_64BIT=1\\n"),
        &prints("SW_XFER_MD5_43\\n{d}  -\\nSW_XFER_MD5_42\\n"),
        &prints("\\\\{d}  a\\n"),
        &prints("{d}  -\\n{d}  -\\n"),
    ];
    // 沒有 checksum 的那一行（別的欄位剛好是同一個 digest 也不算），或不知道是哪一個。
    let unreadable = [
        &prints("tool build {d}\\n"),
        &prints("{d}: build\\n"),
        &prints("{d}  -\\n{other}  -\\n"),
        &prints("{other}  -\\n{d}  -\\n"),
        &prints(""),
    ];
    let unreadable = unreadable.map(|setup| (setup.as_str(), Some("CHECKSUM_VERIFY_FAILED")));
    let mut wrong = Vec::new();
    for (shell, remote) in SHELLS.iter().flat_map(|shell| remotes.iter().map(move |remote| (*shell, remote))) {
        for (setup, expect) in readable.map(|setup| (setup, None)).into_iter().chain(unreadable) {
            let output = Arc::new(std::sync::Mutex::new(String::new()));
            let (seen, script, dir) = (Arc::clone(&output), setup.to_string(), dir.path().to_path_buf());
            let (reply, _) = transfer_named(true, remote, "-md5", move |cmd, _| {
                let out = interactive(shell, &dir, &format!("{script}\n{cmd}\necho ALIVE\n"), true);
                let mark = out.find("SW_eeeeeeee_42").unwrap_or(out.len());
                let cut = out[mark..].find('\n').map_or(out.len(), |at| mark + at + 1);
                seen.lock().unwrap().push_str(&out);
                RxScript {
                    segments: vec![
                        (Duration::ZERO, format!("{cmd}\r\n{}", &out[..cut])),
                        (Duration::from_secs(2), out[cut..].to_string()),
                    ],
                    after_first_hit: None,
                }
            });
            let output = output.lock().unwrap();
            let alive = output.lines().any(|line| line.trim_start_matches("# ") == "ALIVE");
            if is_ok(&reply) != expect.is_none() || code(&reply).as_deref() != expect || !alive {
                wrong.push(format!(
                    "{shell:?} {remote} {setup:?}：{reply:?}，應為 {expect:?}，下一行照常執行：{alive}\n{output}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{} 種不符：\n{}", wrong.len(), wrong.join("\n"));
}

/// 凍結的 Python golden 中每一種 md5sum 輸出，由真的 shell 上的 checksum 命令印出：Python 讀得到的要讀到同一個，讀不到的
/// 一樣讀不到。唯一的差別是有兩個以上不同的 digest 時，Python 取第一個，這裡不猜。
#[cfg(all(test, unix))]
#[test]
fn j5_board_reads_the_golden_md5sum_output() {
    use sw_core::file_transfer::rx_match::{checksum_in, remote_md5_from_output, runtime_sentinel_seen, strip_command_echo};

    const ID: &str = "ft-0123abcd";
    let golden = include_str!("../../../contracts/golden/file_transfer.ndjson");
    let dir = tempfile::tempdir().expect("暫存目錄");
    let (mut expect, mut differ) = (std::collections::BTreeMap::new(), 0);
    for line in golden.lines() {
        let Ok(PyValue::Dict(row)) = sw_proto::pyjson::loads(line) else { panic!("{line}") };
        if row.get("fn").and_then(PyValue::as_str) != Some("remote_md5_from_output") {
            continue;
        }
        let Some(PyValue::List(args)) = row.get("args") else { panic!("{line}") };
        let [raw, cmd] = [0, 1].map(|at| args[at].as_str().expect("字串"));
        let output = strip_command_echo(raw, Some(cmd)).split(templates::MD5_SENTINEL).next().unwrap();
        if runtime_sentinel_seen(raw, templates::MD5_SENTINEL, Some(cmd)) {
            let python = row.get("out").and_then(PyValue::as_str).map(str::to_string);
            // Python 的規則逐行套用時，每一行各讀到什麼。
            let each = output.split('\n').filter_map(|line| {
                remote_md5_from_output(&format!("{line}\n{}\n", templates::MD5_SENTINEL), "")
            });
            let distinct = each.collect::<std::collections::BTreeSet<_>>().len();
            differ += usize::from(distinct > 1);
            expect.insert(output.to_string(), python.filter(|_| distinct == 1));
        }
    }
    assert!(expect.len() >= 30 && expect.values().flatten().count() >= 20, "golden 只有 {} 種", expect.len());
    assert!(differ > 0, "golden 有兩個不同 digest 的輸出");
    let mut script = String::new();
    for (at, output) in expect.keys().enumerate() {
        std::fs::write(dir.path().join(at.to_string()), output).unwrap();
        let cmd = templates::checksum_command("/dev/null", ID);
        script.push_str(&format!("md5sum() {{ cat {at}; }}\n{cmd}\necho ALIVE-{at}\n"));
    }
    for shell in SHELLS {
        let output = interactive(shell, dir.path(), &script, false);
        let mut rest = output.as_str();
        let mut wrong = Vec::new();
        for (at, (printed, digest)) in expect.iter().enumerate() {
            let (own, after) = rest.split_once(&format!("ALIVE-{at}\n")).expect("下一行照常執行");
            if checksum_in(own, ID) != *digest {
                wrong.push(format!("{printed:?}：應為 {digest:?}：{own}"));
            }
            rest = after;
        }
        assert!(wrong.is_empty(), "{shell:?}：{} 種不符：\n{}", wrong.len(), wrong.join("\n"));
    }
}

/// 傳輸速度：每筆命令只等一次，1 MB 推送的送出次數與等待次數不變（探測、每個 chunk、md5、mv 各一次）。
#[test]
fn g1_push_1m_keeps_one_round_trip_per_command() {
    let data: Vec<u8> = (0u8..=255).cycle().take(1024 * 1024).collect();
    let chunks = data.len().div_ceil(512);
    for (ack_mode, prompt) in [("auto", BRCM), ("none", OPEN)] {
        let mut caps = ShellCaps::busybox_base64();
        caps.rx_max_chars = Some(8192);
        let mut sh = FakeShell::new(caps);
        let reply = push_file(
            &mut sh,
            &MemFiles::with("/host/a.bin", &data),
            &mut FixedIds::new(&["0123456789ab", "bbbbbbbb"]),
            &PushParams {
                local_path: "/host/a.bin".into(),
                remote_path: "/tmp/out#1.bin".into(),
                chunk_size: 512,
                timeout: TIMEOUT,
                prompt_regex: prompt.into(),
                source: "agent".into(),
                ack_mode: ack_mode.into(),
                echo_slice_size: 64,
                echo_timeout: Duration::from_secs(5),
                max_console_line_chars: None,
            },
        )
        .expect("傳輸不應中止");
        assert!(is_ok(&reply), "{reply:?}");
        assert_eq!(sh.file("/tmp/out#1.bin").as_deref(), Some(data.as_slice()));
        assert_eq!((sh.send_attempts(), sh.wait_calls, sh.now_ns), (chunks + 3, chunks + 3, 0));
    }
}

/// 真實的 actor、OpRunner 與 `RxShared`：遲到的 prompt 在回顯之前抵達，引擎處理完之後才放行回顯。
#[test]
fn g2_push_over_uart_ignores_late_prompt() {
    let x = XferRig::ready_with_controlled_clock(SHELL_PROFILE, ShellCaps::busybox_base64());
    let local = x.tmp.write("input.bin", DATA);
    x.peer.hold_now();
    let reply = x.transfer_async(push_req(&local, "/tmp/g2.bin"));
    wait_until("探測命令送達、還沒有回顯", || x.peer.holding_with_input());
    x.rig.clock.settle("引擎等待探測結果");
    x.peer.emit(b"root@t:/# ");
    x.rig.clock.settle("引擎處理完遲到的 prompt");
    assert!(reply.try_recv().is_err(), "還沒有探測結果，不得先回覆");
    assert_eq!(x.peer.tx_len(), templates::with_status(&templates::decoder_probe_command()).len() + 1, "只送出探測命令");

    x.peer.release_hold();
    let reply = reply.recv_timeout(XFER_WAIT).expect("傳輸應回覆").expect("傳輸不應中止");
    assert!(is_ok(&reply), "{reply:?}");
    assert_eq!(x.peer.file("/tmp/g2.bin").as_deref(), Some(DATA));
}

/// 同上，停在 mv（push）與 pull 本體的回顯中的 `#`。
#[test]
fn g1_transfer_over_uart_survives_echo_paused_at_prompt_char() {
    let profile = SHELL_PROFILE.replace(r"(?m)^root@t:.*# ", BRCM);
    assert_ne!(profile, SHELL_PROFILE, "前置：已換成 brcm 的 prompt 樣式");
    let remote = "/tmp/out#1.bin";
    for pull in [false, true] {
        let x = XferRig::ready_with_controlled_clock(&profile, ShellCaps::busybox_base64());
        let local = x.tmp.write("input.bin", DATA);
        // push 的第 4 行是 mv（探測、chunk、md5 之後）；pull 的第 2 行是本體（探測之後）。
        let (lines, cmd) = if pull {
            x.peer.put_file(remote, DATA);
            (1, templates::pull_command(remote, "base64").expect("固定 encoder"))
        } else {
            (3, templates::with_status(&templates::mv_command("/tmp/.sw_upload_0123456789ab", remote)))
        };
        x.peer.hold_at_line(lines, cmd.find("#1.bin").expect("路徑") + 1);
        let out = x.tmp.join("out.bin");
        let reply = x.transfer_async(if pull { pull_req(remote, Some(&out)) } else { push_req(&local, remote) });
        wait_until("回顯停在 `#`", || x.peer.holding_with_input());
        x.rig.clock.settle("引擎處理完停在 `#` 的回顯");
        assert!(reply.try_recv().is_err(), "命令還沒做完，不得先回覆");
        assert_eq!(x.peer.dut_lines().len(), lines, "沒有送出下一筆命令");

        x.peer.release_hold();
        let reply = reply.recv_timeout(XFER_WAIT).expect("傳輸應回覆").expect("傳輸不應中止");
        assert!(is_ok(&reply), "pull={pull}：{reply:?}");
        let got = if pull { std::fs::read(&out).ok() } else { x.peer.file(remote) };
        assert_eq!(got.as_deref(), Some(DATA));
    }
}
