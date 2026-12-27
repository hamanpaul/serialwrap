//! 0.5.3 候選凍結前的既有缺陷，收尾（final-bugs2）：每一項先列情況表，再逐列測試。
//!
//! 本檔只有檔案傳輸（G1、G2）；TCP listener、輸入屏障與釋出紀錄補寫（G4～G6）沿用 `v053_final_bugs.rs` 的測試台，放在該檔。
//!
//! 等待一律以事件或虛擬時鐘為準，不以實際經過的時間判定。
//!
//! G1「檔案傳輸各階段把命令回顯裡的字元當成 prompt」、G2「前一筆命令的 prompt 遲到」。每個階段（工具探測、chunk、md5、
//! mv、清理、pull 本體）都是「送出一筆命令，等它做完」，共用同一套判定。每筆命令成功時最後都會印出結果標記
//! （`…_42` 或 pull 的結束標記），標記只有命令執行之後才會出現；失敗時沒有標記，只能靠 prompt 判斷命令已經做完：
//!
//! | 命中 prompt 時的 RX | 之後 | 預期 |
//! |---|---|---|
//! | 結果標記與它之後的 prompt | — | 立即完成，不看回顯（不回顯的板子也一樣） |
//! | 結果標記，prompt 剛好被 log 蓋住 | — | 照舊立即採用結果 |
//! | 結果標記，但命中的 prompt 都在標記之前 | prompt 到齊 | 等到 prompt 才完成，不提早送下一筆 |
//! | 同上 | prompt 一直沒有出現（例如和 log 黏在一起） | 至多再等 1 秒就採用結果，不等到期限 |
//! | 命令失敗的 prompt 之後來了 log，頭幾個字剛好和命令開頭相同 | log 的其餘部分 | 不當成回顯重新開始；照失敗回覆 |
//! | 停在回顯中的 prompt 字元（`>`、`#`、`'…'$`），含該處折行而之後每次都命中 | 回顯走完、結果到齊 | 照常傳輸，不提早送下一筆 |
//! | 同上 | 命令失敗，只有 prompt | 該階段原有的失敗碼，立即回覆 |
//! | 同上 | 不再有輸出 | 該階段原有的逾時碼，期限不重新起算 |
//! | 只有遲到的 prompt（可能連著前一筆命令的輸出），還沒有回顯 | 回顯開始 | 不算數；等這筆命令自己的結果 |
//! | 遲到的 prompt 與回顯的開頭一起到 | 其餘回顯與結果 | 同上 |
//! | 只有 prompt、沒有回顯，也沒有結果 | 1 秒內沒有回顯（板子不回顯） | 滿 1 秒就當作命令做完；期間的 log 不延長、也不會讓它一直等 |
//!
//! 最後一列是 G2 的必要代價：只收到一個 prompt 時，「遲到的 prompt」和「不回顯的板子已經做完」看起來完全相同，只能看
//! 接下來有沒有回顯。只影響不回顯的板子而且命令失敗的時候。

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
/// 只看結尾字元的常見寫法；命令裡的 `'…_'$((6*7))` 停在 `$` 時會命中。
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

    /// 這個階段的命令失敗（沒有結果標記）時的錯誤碼。
    fn failed(self) -> &'static str {
        match self {
            Stage::PushProbe => "TARGET_DECODER_MISSING",
            Stage::Chunk | Stage::Cleanup => "TARGET_DECODER_FAILED",
            Stage::PushMd5 | Stage::PullMd5 => "CHECKSUM_VERIFY_FAILED",
            Stage::Mv => "MOVE_FAILED",
            Stage::PullProbe => "TARGET_ENCODER_MISSING",
            Stage::PullBody => "PULL_PARSE_FAILED",
        }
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
    // 每筆命令都以 `'SW_XFER_…_'$((6*7))` 這類標記結尾。
    let mut found = vec![(TAIL, cmd.rfind("'$((").expect("結果標記") + 2)];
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

/// 對每個階段、回顯中每個會命中的位置跑一次。`timeline` 收到 `(停住前的回顯, 其餘回顯, 輸出與 prompt)`。
fn each_pause(
    what: &str,
    stages: &[Stage],
    timeline: fn(&str, &str, &str) -> RxScript,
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
                        timeline(&cmd[..cut], &cmd[cut..], out)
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
        |head, rest, out| at_once(&[head, &format!("{rest}\r\n{out}")]),
        normal,
    );
    each_pause(
        "停住之後逐段抵達",
        &Stage::ALL,
        |head, rest, out| {
            let (a, b) = out.split_at(out.len() / 2);
            at_once(&[head, &format!("{rest}\r\n"), a, b])
        },
        normal,
    );
    // 在 prompt 字元之後以 `\n` 折行：`(?m)` 的樣式之後每次比對都會命中這一行。
    each_pause(
        "停住處折行",
        &Stage::ALL,
        |head, rest, out| {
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
        |head, rest, out| {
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
        |head, rest, _| at_once(&[head, &format!("{rest}\r\nsh: failed\r\n# ")]),
        |stage| (Err(stage.failed()), Duration::ZERO),
    );
}

/// 停在回顯的時間算在期限內，之後的回顯不重新起算（pull 本體的時限是「多久沒有進展」，回顯不算進展）。
#[test]
fn g1_echo_paused_forever_times_out_with_the_stage_code() {
    each_pause(
        "停住之後不再有結果",
        &Stage::ALL,
        |head, rest, _| script(&[(Duration::ZERO, head.into()), (Duration::from_secs(6), rest[..3].into())]),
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

/// 遲到的 prompt 之後命令真的失敗：以自己的 prompt 為準，立即回覆。
#[test]
fn g2_failure_after_late_prompt_is_reported_at_once() {
    for stage in Stage::ALL {
        for prompt in [BRCM, OPEN] {
            let run = stage.run(prompt, |cmd, _| {
                at_once(&["permission denied\r\n# ", cmd, "\r\nsh: failed\r\n", "# "])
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

/// 不回顯的板子：命令失敗時滿 1 秒回覆原有的失敗碼；期間的 log 不延長，也不會讓它一直等。
#[test]
fn g2_board_without_echo_reports_failure_after_the_echo_wait() {
    for stage in Stage::ALL {
        for prompt in [BRCM, OPEN] {
            let run = stage.run(prompt, |_, _| at_once(&["sh: failed\r\n# "]));
            run.assert("不回顯而且失敗", Err(stage.failed()), ECHO_WAIT);
            let run = stage.run(prompt, |_, _| {
                let step = Duration::from_millis(400);
                script(&[
                    (Duration::ZERO, "sh: failed\r\n# ".into()),
                    (step, LOG.into()),
                    (step, LOG.into()),
                ])
            });
            run.assert("不回顯而且失敗，之後有 log", Err(stage.failed()), ECHO_WAIT);
        }
    }
}

/// 命令失敗的 prompt 之後，log 的頭幾個字剛好和命令開頭相同：不得當成回顯重新開始而等到期限。只有不看行尾的樣式
/// 在 log 接上來之後仍命中那個 prompt。
#[test]
fn g2_log_resembling_the_echo_start_does_not_block() {
    for stage in Stage::ALL {
        let run = stage.run(OPEN, |cmd, _| {
            let mut script = at_once(&[&format!("{cmd}\r\nsh: failed\r\n# "), "x: ready\r\n"]);
            script.after_first_hit = Some(cmd[..2].into());
            script
        });
        run.assert("失敗之後的 log 像回顯的開頭", Err(stage.failed()), Duration::ZERO);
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
    assert_eq!(x.peer.tx_len(), templates::decoder_probe_command().len() + 1, "只送出探測命令");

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
            (3, templates::mv_command("/tmp/.sw_upload_0123456789ab", remote))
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
