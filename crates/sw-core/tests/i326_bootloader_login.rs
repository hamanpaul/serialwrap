//! issue 326（BC-37）：板子停在 bootloader 時不得判為 READY——登入狀態機層的情況表。
//!
//! 規則：rulings v053「issue 326」U1～U8。「bootloader 尾行」＝目前視窗最後一個非空行符合該 profile 的
//! `bootloader_prompts`；沒有設定時用 `UBOOT_FALLBACK_PROMPTS`（`^=> $`、`^U-Boot> $`、`^CFE> $`）。
//! 出貨清單（U7 改版 L9 起）：brcm＝`^CFE> $`、`^=> $`、`^BCM\d+>> $`、`^U-Boot> $`；prpl＝`^=> $`、`^U-Boot> $`、
//! `^CFE> $`；op3 未設定（用預設清單）。
//!
//! 全部用 `LoginRig` 的虛擬時鐘，不等實際時間；`{nonce}` 由測試台換成本次 nonce（預設 `deadbeef`）。
#![cfg(feature = "test-fakes")]

mod common;
#[path = "common/login_rig.rs"]
mod login_rig;

use common::p7::{default_templates, session_profile_for};
use login_rig::{LoginRig, LoginRigBuilder};
use sw_core::login_fsm::*;
use sw_core::session_auth::{AuthResolution, SessionAuth};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;
use sw_pal::fakes::FakeEnv;
use sw_pal::traits::{CmdOutput, CmdOutputRaw, PalResult, SysEnv};
use sw_proto::config_types::SessionProfile;

const STUCK: &str = "BOOTLOADER_STUCK";
const TIMEOUT_S: f64 = 2.0;
const READY_TX: &str = "echo __READY__deadbeef\n";

fn prof(name: &str) -> SessionProfile {
    let mut sp = session_profile_for(name);
    sp.template.timeout_s = TIMEOUT_S;
    sp
}

fn auth() -> SessionAuth {
    SessionAuth {
        username: Some("root".into()),
        password: Some("pw".into()),
        console_unlock: None,
    }
}

fn probe(rig: &LoginRig, sp: &SessionProfile) -> LoginOutcome {
    probe_ready(&rig.io(), sp)
}

fn login(rig: &LoginRig, sp: &SessionProfile) -> LoginOutcome {
    ensure_ready(&rig.io(), sp, &auth(), &FakeEnv::default())
}

fn tx(rig: &LoginRig) -> Vec<String> {
    rig.sent_payloads()
        .into_iter()
        .map(|p| String::from_utf8(p).expect("測試 TX 為 UTF-8"))
        .collect()
}

fn stuck_probe() -> LoginOutcome {
    LoginOutcome::NotReady(STUCK.into())
}

fn stuck_login() -> LoginOutcome {
    LoginOutcome::Failed(STUCK.into())
}

/// 一種 bootloader 畫面：初次 probe 的回應、`sh` 的回應、ready probe 的回應。
struct Screen {
    name: &'static str,
    /// 畫面的 bootloader prompt（`=> `、`U-Boot> `、`CFE> `）。
    prompt: &'static str,
    probe: &'static str,
    sh: &'static str,
    ready: &'static str,
}

/// 五種 bootloader 畫面（brief 指定的變體）。
fn screens() -> Vec<Screen> {
    vec![
        // issue 326 的轉錄：U-Boot old hush 把 type-ahead 的 `echo` 吃掉一段，nonce 只在回顯裡。
        Screen {
            name: "cho（issue 原始轉錄）",
            prompt: "=> ",
            probe: "\r\n=> ",
            sh: "sh\r\nHUSH_VERSION=0.01\r\n=> ",
            ready: "echo __READY__{nonce}\r\n=> cho __READY__{nonce}\r\nUnknown command 'cho' - try 'help'\r\n=> ",
        },
        // U3：U-Boot 自己有 `echo`，nonce 完整行真的印出。
        Screen {
            name: "echo 正常執行並印出 nonce",
            prompt: "=> ",
            probe: "\r\n=> ",
            sh: "sh\r\nUnknown command 'sh' - try 'help'\r\n=> ",
            ready: "echo __READY__{nonce}\r\n__READY__{nonce}\r\n=> ",
        },
        Screen {
            name: "多行歷史後 `=> `",
            prompt: "=> ",
            probe: "\r\n=> printenv bootdelay\r\nbootdelay=3\r\n=> md 0x0 1\r\n00000000: deadbeef    ....\r\n=> ",
            sh: "sh\r\nUnknown command 'sh' - try 'help'\r\n=> ",
            ready: "echo __READY__{nonce}\r\n__READY__{nonce}\r\n=> ",
        },
        Screen {
            name: "`U-Boot> `",
            prompt: "U-Boot> ",
            probe: "\r\nU-Boot> ",
            sh: "sh\r\nUnknown command 'sh' - try 'help'\r\nU-Boot> ",
            ready: "echo __READY__{nonce}\r\n__READY__{nonce}\r\nU-Boot> ",
        },
        Screen {
            name: "`CFE> `",
            prompt: "CFE> ",
            probe: "\r\nCFE> ",
            sh: "sh\r\nInvalid command: sh\r\nCFE> ",
            ready: "echo __READY__{nonce}\r\n__READY__{nonce}\r\nCFE> ",
        },
    ]
}

fn screen_rig(s: &Screen) -> LoginRigBuilder {
    LoginRig::new()
        .on_eq("", s.probe)
        .on_eq("sh", s.sh)
        .on_eq(
            "root",
            &format!(
                "root\r\nUnknown command 'root' - try 'help'\r\n{}",
                s.prompt
            ),
        )
        .on_prefix("echo __READY__", s.ready)
}

/// 該 profile 的 bootloader 清單是否涵蓋這個畫面的 prompt（依出貨 `default.yaml`）。U7 改版 L9：出貨的可執行命令
/// profile 至少含內建三式（`=> `、`U-Boot> `、`CFE> `），三種出貨 profile 都涵蓋全部畫面。
fn listed(profile: &str, prompt: &str) -> bool {
    match profile {
        "brcm-template" | "prpl-template" => matches!(prompt, "=> " | "U-Boot> " | "CFE> "),
        // 未設定 bootloader_prompts：用預設清單。
        "op3-template" => true,
        other => panic!("未列入的 profile {other}"),
    }
}

// ---------------------------------------------------------------------------
// U1／U2／U3：三種出貨 profile × 五種 bootloader 畫面 × probe／完整登入兩條路
// ---------------------------------------------------------------------------

/// U2：第一個 probe 就看到 bootloader 尾行 → BOOTLOADER_STUCK，之後零 TX（不送 `sh`、帳號、ready probe）。
///
/// brcm 的寬鬆 prompt_regex 會命中 `=> `／`CFE> `（U1：不採用該次命中、立即收斂，不等滿逾時）；op3、prpl 的
/// prompt_regex 不命中，probe 等到逾時後依尾行收斂（U5：與自動重探同一個 last_error）。
///
/// 不在該 profile 清單內的畫面依規則不是 bootloader 尾行：brcm×`U-Boot> ` 與 prpl×`CFE> ` 的結果另見
/// [`i326_screen_outside_profile_list_follows_profile`]。
#[test]
fn i326_u2_first_probe_at_bootloader_sends_nothing_more() {
    // 逐格記錄後一次判定：失敗訊息列出每一格的實際結果（`--nocapture` 另印整張表）。
    let mut failed = Vec::new();
    for profile in ["brcm-template", "op3-template", "prpl-template"] {
        for s in screens() {
            if !listed(profile, s.prompt) {
                continue;
            }
            let sp = prof(profile);
            let rig = screen_rig(&s).build();
            let probe_got = probe(&rig, &sp);
            let probe_tx = tx(&rig);
            let probe_elapsed = rig.virtual_elapsed_s();
            let rig = screen_rig(&s).build();
            let login_got = login(&rig, &sp);
            let login_tx = tx(&rig);
            let login_elapsed = rig.virtual_elapsed_s();
            let mut why = Vec::new();
            if probe_got != stuck_probe() {
                why.push(format!("probe 結果 {probe_got:?}"));
            }
            if probe_tx != ["\n"] {
                why.push(format!("probe TX {probe_tx:?}（U2 之後不得再送任何 TX）"));
            }
            // brcm 的 prompt_regex 命中 bootloader prompt：U1 立即收斂，不等滿逾時。
            if profile == "brcm-template" && probe_elapsed >= TIMEOUT_S {
                why.push(format!("probe 等了 {probe_elapsed} s"));
            }
            if login_got != stuck_login() {
                why.push(format!("登入結果 {login_got:?}"));
            }
            // 完整登入的第一步就是同一個 probe：看到 bootloader 尾行即結束，不再等登入 prompt（U2）。
            if login_elapsed > probe_elapsed + 1e-6 {
                why.push(format!(
                    "登入等了 {login_elapsed} s，比 probe 的 {probe_elapsed} s 多"
                ));
            }
            if login_tx != ["\n"] {
                why.push(format!(
                    "登入 TX {login_tx:?}（帳號、post_login_cmd、ready probe 都不得送進 bootloader）"
                ));
            }
            let cell = format!("{profile} × {}", s.name);
            if why.is_empty() {
                println!("格 {cell}：綠");
            } else {
                println!("格 {cell}：紅：{}", why.join("；"));
                failed.push(format!("{cell}：{}", why.join("；")));
            }
        }
    }
    assert!(failed.is_empty(), "紅格：\n{}", failed.join("\n"));
}

/// 清單由 profile 決定（未設定才用預設清單）：不在清單內的畫面不是 bootloader 尾行，結果照舊；清單含該 prompt 即收斂。
///
/// U7 改版 L9 定案原本的 SPEC-GAP：出貨 brcm 補 `^U-Boot> $`、prpl 補 `^CFE> $`，出貨清單下 brcm×`U-Boot> ` 與
/// prpl×`CFE> ` 都收斂為 BOOTLOADER_STUCK（改版前 brcm×`U-Boot> ` 走完 READY 驗證、prpl×`CFE> ` 記 PROMPT_UNAVAILABLE）。
/// 「清單是唯一依據」改以自訂清單（拿掉該項）驗證。
///
/// 出貨清單少了 L9 的任一項即紅（前兩格）。
#[test]
fn i326_screen_list_is_only_basis() {
    let screens = screens();
    let uboot = screens.iter().find(|s| s.prompt == "U-Boot> ").unwrap();
    let cfe = screens.iter().find(|s| s.prompt == "CFE> ").unwrap();

    // 出貨清單（L9）：prpl×`CFE> `（prompt_regex 不命中，逾時後依尾行收斂）與 brcm×`U-Boot> ` 都只送一個空行。
    let rig = screen_rig(cfe).build();
    assert_eq!(probe(&rig, &prof("prpl-template")), stuck_probe());
    assert_eq!(tx(&rig), ["\n"]);
    let rig = screen_rig(uboot).build();
    assert_eq!(probe(&rig, &prof("brcm-template")), stuck_probe());
    assert_eq!(tx(&rig), ["\n"]);

    // 自訂清單拿掉 `^CFE> $`：prpl×`CFE> ` 尾行不在清單 → PROMPT_UNAVAILABLE。
    let mut sp = prof("prpl-template");
    sp.template.bootloader_prompts.retain(|p| p != "^CFE> $");
    let rig = screen_rig(cfe).build();
    assert_eq!(
        probe(&rig, &sp),
        LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into())
    );
    assert_eq!(tx(&rig), ["\n"]);

    // 自訂清單拿掉 `^U-Boot> $`：brcm×`U-Boot> ` 依規則照舊走完 READY 驗證。
    let mut sp = prof("brcm-template");
    sp.template.bootloader_prompts.retain(|p| p != "^U-Boot> $");
    let rig = screen_rig(uboot).build();
    assert_eq!(probe(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(tx(&rig), ["\n", "sh\n", READY_TX]);
}

/// U7 改版 L9：出貨的每個可執行命令 profile（非 passthrough），實際生效的 bootloader 清單（未設定時為內建三式）至少含
/// `^=> $`、`^U-Boot> $`、`^CFE> $`，原有項目保留。op3-template 未設清單、用內建三式。
///
/// 出貨 `default.yaml` 拿掉任一項即紅。
#[test]
fn i326_l9_shipped_command_profiles_include_builtin_three() {
    use sw_core::template_patterns::TemplatePatterns;
    for (name, own) in [
        ("brcm-template", vec!["^CFE> $", "^=> $", "^BCM\\d+>> $"]),
        ("prpl-template", vec!["^=> $", "^U-Boot> $"]),
        ("op3-template", vec![]),
        ("smart4R-profile", vec!["(?m)^CFE>\\s*$"]),
    ] {
        let sp = prof(name);
        let patterns = TemplatePatterns::for_template(&sp.template);
        let effective: Vec<&str> = patterns
            .bootloader_or_fallback()
            .iter()
            .map(|p| p.pattern())
            .collect();
        for required in ["^=> $", "^U-Boot> $", "^CFE> $"].into_iter().chain(own) {
            assert!(
                effective.contains(&required),
                "{name} 的生效清單缺 {required}：{effective:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// U1：每一步的 prompt 命中都要看尾行
// ---------------------------------------------------------------------------

/// U1（post_login 步）：probe 看到 shell，`sh` 之後落到 `=> `。命中不採用，不送 ready probe。
#[test]
fn i326_u1_post_login_prompt_at_bootloader() {
    let rig = LoginRig::new()
        .on_eq("", "\r\n# ")
        .on_eq("sh", "sh\r\n=> ")
        .on_prefix(
            "echo __READY__",
            "echo __READY__{nonce}\r\n__READY__{nonce}\r\n# ",
        )
        .build();
    assert_eq!(probe(&rig, &prof("brcm-template")), stuck_probe());
    assert_eq!(tx(&rig), ["\n", "sh\n"]);
    assert!(rig.virtual_elapsed_s() < TIMEOUT_S, "不等滿逾時");
}

/// U1（nonce 步）／U3：nonce 完整行與 `=> ` 在同一次發布；nonce 命中當下尾行就是 bootloader 尾行。
#[test]
fn i326_u1_u3_nonce_step_at_bootloader() {
    let rig = LoginRig::new()
        .on_eq("", "\r\n# ")
        .on_eq("sh", "sh\r\n# ")
        .on_prefix(
            "echo __READY__",
            "echo __READY__{nonce}\r\n__READY__{nonce}\r\n=> ",
        )
        .build();
    assert_eq!(probe(&rig, &prof("brcm-template")), stuck_probe());
    assert_eq!(tx(&rig), ["\n", "sh\n", READY_TX]);
    assert!(rig.virtual_elapsed_s() < TIMEOUT_S, "不等滿逾時");
    let steps: Vec<&str> = rig.rx.take_login_matches().iter().map(|m| m.step).collect();
    assert!(
        !steps.contains(&"ready_prompt"),
        "nonce 步命中時就收斂，不得再進 READY 的 prompt 步：{steps:?}"
    );
}

/// U1（READY 步）／U3：nonce 先以回顯命中（尾行是回顯），之後 U-Boot 的 `echo` 印出 nonce 行並回 `=> `。
///
/// prpl 不列入：其 prompt_regex 沒有行尾錨點，READY 步在 `=> ` 到達前就以回顯所在的 prompt 行命中（BC-26 既有副作用），
/// 命中當下尾行不是 bootloader 尾行。
#[test]
fn i326_u1_u3_ready_prompt_step_at_bootloader() {
    for profile in ["brcm-template", "op3-template"] {
        let sp = prof(profile);
        let shell = match profile {
            "brcm-template" => "# ",
            _ => "root@op3:~# ",
        };
        let rig = LoginRig::new()
            .on_eq("", &format!("\r\n{shell}"))
            .on_eq("sh", &format!("sh\r\n{shell}"))
            .on_prefix("echo __READY__", "echo __READY__{nonce}\r\n")
            .rx_after(0.5, "__READY__deadbeef\r\n=> ")
            .build();
        assert_eq!(probe(&rig, &sp), stuck_probe(), "{profile}");
        let expected: &[&str] = if sp.template.post_login_cmd.is_empty() {
            &["\n", READY_TX]
        } else {
            &["\n", "sh\n", READY_TX]
        };
        assert_eq!(tx(&rig), expected, "{profile}");
        if profile == "brcm-template" {
            assert!(
                rig.virtual_elapsed_s() < TIMEOUT_S,
                "brcm 命中 `=> ` 即收斂"
            );
        }
    }
}

/// U1（登入等待）：password 提示與 `=> ` 同一次發布——不送密碼。
#[test]
fn i326_u1_login_wait_at_bootloader_does_not_send_secret() {
    let rig = LoginRig::new()
        .on_eq("", "\r\nlogin: ")
        .on_eq("root", "root\r\nPassword: \r\n=> ")
        .on_secret("\r\n# ")
        .build();
    assert_eq!(login(&rig, &prof("brcm-template")), stuck_login());
    assert_eq!(tx(&rig), ["\n", "root\n"], "密碼不得送進 bootloader");
}

/// 讀到密碼環境變數的當下，讓 RX 出現 `=> `（登入步驟命中之後、送出之前的空檔）；登入只用到 `var`。
struct EnvThenBootloader {
    clock: std::sync::Arc<login_rig::ScriptClock>,
}

impl SysEnv for EnvThenBootloader {
    fn var(&self, k: &str) -> Option<String> {
        if k != "I326_PASS" {
            return None;
        }
        self.clock.append_now("\r\n=> ");
        Some("pw".into())
    }
    fn vars(&self) -> Vec<(String, String)> {
        unimplemented!()
    }
    fn system_config_dir(&self) -> String {
        unimplemented!()
    }
    fn current_user_home(&self) -> Option<String> {
        unimplemented!()
    }
    fn user_home(&self, _: &str) -> Option<String> {
        unimplemented!()
    }
    fn current_exe(&self) -> PalResult<PathBuf> {
        unimplemented!()
    }
    fn realpath(&self, _: &Path) -> PalResult<PathBuf> {
        unimplemented!()
    }
    fn terminal_columns(&self) -> Option<u16> {
        unimplemented!()
    }
    fn stdout_is_terminal(&self) -> bool {
        unimplemented!()
    }
    fn errno_name(&self, _: i32) -> Option<&'static str> {
        unimplemented!()
    }
    fn pid(&self) -> u32 {
        unimplemented!()
    }
    fn run(&self, _: &[String], _: Option<Duration>) -> PalResult<CmdOutput> {
        unimplemented!()
    }
    fn run_raw(
        &self,
        _: &[String],
        _: Option<&[(OsString, OsString)]>,
        _: Option<Duration>,
    ) -> PalResult<CmdOutputRaw> {
        unimplemented!()
    }
    fn which(&self, _: &str) -> Option<PathBuf> {
        unimplemented!()
    }
    fn which_all(&self, _: &str) -> Vec<PathBuf> {
        unimplemented!()
    }
    fn has_systemd(&self) -> bool {
        unimplemented!()
    }
    fn is_wsl(&self) -> bool {
        unimplemented!()
    }
    fn user_in_group(&self, _: &str) -> bool {
        unimplemented!()
    }
    fn user_identity(&self) -> String {
        unimplemented!()
    }
    fn local_appdata(&self) -> Option<PathBuf> {
        unimplemented!()
    }
}

/// U2（送出前再看一次，PR 439 審查）：上一步命中時尾行還是 shell prompt，送出 ready probe 之前 `=> ` 才到
/// （板子在這個空檔重開並停在 U-Boot）——不送 probe。
///
/// 拿掉 ready probe 送出前的檢查即紅：TX 多出 `echo __READY__…`。
#[test]
fn i326_u2_bootloader_arrives_just_before_ready_probe_not_sent() {
    for profile in ["brcm-template", "prpl-template", "op3-template"] {
        let sp = prof(profile);
        let shell = match profile {
            "prpl-template" => "\r\nroot@prplOS:~# ",
            _ => "\r\nroot@board:~# ",
        };
        let rig = LoginRig::new()
            .on_eq("", shell)
            .on_eq("sh", &format!("sh{shell}"))
            .on_prefix("echo __READY__", "echo __READY__{nonce}\r\n__READY__{nonce}\r\n=> ")
            .build();
        let nonce = || {
            rig.clock.append_now("\r\n=> ");
            "deadbeef".to_string()
        };
        let mut io = rig.io();
        io.nonce = &nonce;
        assert_eq!(probe_ready(&io, &sp), stuck_probe(), "{profile}");
        let expected: &[&str] = if sp.template.post_login_cmd.is_empty() {
            &["\n"]
        } else {
            &["\n", "sh\n"]
        };
        assert_eq!(tx(&rig), expected, "{profile}：ready probe 不得送進 bootloader");
    }
}

/// U2（送出前再看一次）：password 提示命中之後、送出密碼之前 `=> ` 才到——不送密碼。
///
/// 拿掉密碼送出前的檢查即紅：TX 多出密碼。
#[test]
fn i326_u2_bootloader_arrives_just_before_password_not_sent() {
    let mut sp = prof("brcm-template");
    sp.template.pass_env = Some("I326_PASS".into());
    let rig = LoginRig::new()
        .on_eq("", "\r\nlogin: ")
        .on_eq("root", "root\r\nPassword: ")
        .on_secret("\r\n=> ")
        .build();
    let no_password = SessionAuth {
        username: Some("root".into()),
        password: None,
        console_unlock: None,
    };
    let outcome = ensure_ready(&rig.io(), &sp, &no_password, &EnvThenBootloader { clock: rig.clock.clone() });
    assert_eq!(outcome, stuck_login());
    assert_eq!(tx(&rig), ["\n", "root\n"], "密碼不得送進 bootloader");
}

/// 視窗尾行是半行：`=>` 已到、尾端空白還沒到。寬鬆的 brcm prompt_regex 已命中 `=>`，不得當成 shell prompt。
#[test]
fn i326_half_line_bootloader_prompt_not_taken_as_shell() {
    let rig = LoginRig::new()
        .on_eq("", "\r\n=>")
        .rx_after(0.5, " ")
        .on_eq("sh", "sh\r\nUnknown command 'sh' - try 'help'\r\n=> ")
        .on_prefix(
            "echo __READY__",
            "echo __READY__{nonce}\r\n__READY__{nonce}\r\n=> ",
        )
        .build();
    assert_eq!(probe(&rig, &prof("brcm-template")), stuck_probe());
    assert_eq!(tx(&rig), ["\n"]);
}

// ---------------------------------------------------------------------------
// U6 與正常尾行守門：沒有 bootloader 輸出時結果不變
// ---------------------------------------------------------------------------

fn normal_rig(prompt: &str, history: &str) -> LoginRig {
    LoginRig::new()
        .on_eq("", &format!("\r\n{history}{prompt}"))
        .on_eq("sh", &format!("sh\r\n{prompt}"))
        .on_prefix(
            "echo __READY__",
            &format!("echo __READY__{{nonce}}\r\n__READY__{{nonce}}\r\n{prompt}"),
        )
        .build()
}

fn normal_tx(sp: &SessionProfile) -> Vec<String> {
    let mut out = vec!["\n".to_string()];
    if !sp.template.post_login_cmd.is_empty() {
        out.push(format!("{}\n", sp.template.post_login_cmd));
    }
    out.push(READY_TX.to_string());
    out
}

/// 每種出貨 profile 至少 5 個正常尾行：照舊 READY、TX 不變。
#[test]
fn i326_normal_shell_tails_still_ready() {
    let cases: [(&str, &[&str]); 3] = [
        (
            "brcm-template",
            &[
                "# ",
                "> ",
                "CM> ",
                " > ",
                "root@bcm:~# ",
                "bcm# ",
                "BusyBox:/# ",
            ],
        ),
        (
            "op3-template",
            &[
                "root@orangepi3:~# ",
                "orangepi@orangepi3:~$ ",
                "$ ",
                "# ",
                "root@op3:/tmp# ",
                "user@host:/srv/a=>b$ ",
            ],
        ),
        (
            "prpl-template",
            &[
                "root@prplOS:~# ",
                "root@prplOS:/# ",
                "root@prplOS:/tmp# ",
                "root@prplOS:/etc/config# ",
                "root@prplOS:/a=>b# ",
            ],
        ),
    ];
    for (profile, prompts) in cases {
        let sp = prof(profile);
        for prompt in prompts {
            let rig = normal_rig(prompt, "");
            assert_eq!(
                probe(&rig, &sp),
                LoginOutcome::Ready,
                "{profile} 尾行 {prompt:?}"
            );
            assert_eq!(tx(&rig), normal_tx(&sp), "{profile} 尾行 {prompt:?}");
        }
    }
}

/// others-template（passthrough，prompt_regex `.*`）：5 個正常尾行與 3 種 bootloader 畫面的結果、TX 完全一致——U8 不套用
/// BC-37（改壞 `at_bootloader` 的 passthrough 排除即紅）。
#[test]
fn i326_others_template_tails_unchanged() {
    let sp = prof("others-template");
    let tails = [
        "# ",
        "$ ",
        "root@host:~# ",
        "> ",
        "login: ",
        "=> ",
        "U-Boot> ",
        "CFE> ",
    ];
    let seen: Vec<_> = tails
        .iter()
        .map(|tail| {
            let rig = normal_rig(tail, "");
            (tail, probe(&rig, &sp), tx(&rig))
        })
        .collect();
    // passthrough 在 session 層不跑登入（SC-35）；函式層的結果（空 ready_probe → READY_NONCE_TIMEOUT）照舊，只要求一致。
    let (_, first, first_tx) = &seen[0];
    assert_ne!(*first, stuck_probe(), "{seen:?}");
    for (tail, got, sent) in &seen {
        assert_eq!(got, first, "尾行 {tail:?}");
        assert_eq!(sent, first_tx, "尾行 {tail:?}");
    }
}

/// U6：shell 輸出中間曾出現 `=> `（含 MOTD、檔名），尾行是正常 prompt → 照舊 READY。
#[test]
fn i326_u6_bootloader_text_in_middle_tail_normal_prompt_ready() {
    let histories = [
        "=> \r\n",
        "=> boot\r\nStarting kernel ...\r\n",
        "MOTD: use => to select\r\n",
        "ls\r\na=>b.txt  CFE> notes\r\n",
        "U-Boot> \r\nCFE> \r\n=> \r\n",
    ];
    for (profile, prompt) in [
        ("brcm-template", "# "),
        ("op3-template", "root@op3:~# "),
        ("prpl-template", "root@prplOS:~# "),
    ] {
        let sp = prof(profile);
        for history in histories {
            let rig = normal_rig(prompt, history);
            assert_eq!(
                probe(&rig, &sp),
                LoginOutcome::Ready,
                "{profile} 歷史 {history:?} 後尾行 {prompt:?}"
            );
            assert_eq!(tx(&rig), normal_tx(&sp), "{profile} 歷史 {history:?}");
        }
    }
}

/// prompt 後立刻接 log 的行（尾行是 log）不是 bootloader 尾行：失敗碼照舊，不改成 BOOTLOADER_STUCK。
#[test]
fn i326_prompt_followed_by_log_is_not_bootloader() {
    let rig = LoginRig::new()
        .on_eq("", "\r\n=> [    5.0] eth0: link up\r\n")
        .build();
    assert_eq!(
        probe(&rig, &prof("brcm-template")),
        LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into())
    );
    assert_eq!(tx(&rig), ["\n"]);
}

/// 自訂 `bootloader_prompts` 與 shell prompt 重疊：清單是唯一依據，重疊的尾行一律當 bootloader 尾行（profile 設定錯誤；
/// 文件已註明清單不得涵蓋 shell prompt）。
#[test]
fn i326_custom_bootloader_list_overlapping_shell_prompt_follows_list() {
    let mut sp = prof("prpl-template");
    sp.template.bootloader_prompts = vec!["# $".into()];
    let rig = normal_rig("root@prplOS:~# ", "");
    assert_eq!(probe(&rig, &sp), stuck_probe());
    assert_eq!(tx(&rig), ["\n"]);
}

// ---------------------------------------------------------------------------
// U4：detect_template
// ---------------------------------------------------------------------------

/// U4：`detect_template` 時尾行是 bootloader 尾行 → 不選任何 template。
#[test]
fn i326_u4_detect_template_at_bootloader_selects_none() {
    let tpls = default_templates();
    for screen in [
        "\r\n=> ",
        "\r\nU-Boot> ",
        "\r\nCFE> ",
        "\r\nbootdelay=3\r\n=> ",
    ] {
        let rig = LoginRig::new().on_eq("", screen).build();
        let got = detect_template(&rig.io(), &tpls, 3.0).expect("detect 不應中止");
        assert!(
            got.is_none(),
            "{screen:?}：不得選到 {:?}",
            got.map(|t| t.profile_name.clone())
        );
    }
    // 守門：正常 prompt 照舊選到 template。
    let rig = LoginRig::new().on_eq("", "\r\nroot@prplOS:/# ").build();
    let got = detect_template(&rig.io(), &tpls, 3.0).expect("detect 不應中止");
    assert_eq!(got.map(|t| t.profile_name.as_str()), Some("prpl-template"));
}

// ---------------------------------------------------------------------------
// U8：passthrough 不變
// ---------------------------------------------------------------------------

/// U8：passthrough（含出貨 others-template、uboot-template）不登入、不 probe，計畫不變。
#[test]
fn i326_u8_passthrough_plan_unchanged() {
    for name in ["others-template", "uboot-template"] {
        let sp = session_profile_for(name);
        let (plan, err) = choose_login_plan(
            &sp,
            true,
            (
                SessionAuth::default(),
                AuthResolution {
                    reason: "not_configured",
                    env_file_path: None,
                },
            ),
            false,
        );
        assert!(matches!(plan, LoginPlan::None), "{name}");
        assert_eq!(err, None, "{name}");
    }
}

/// U8：passthrough 的 profile 直接跑登入狀態機（golden `login_fsm_scenarios:050` 的入口）時，prompt 本身就是 bootloader
/// prompt 的 `uboot-template` 照舊：`=> ` 命中後送 ready probe，`echo` 印出 nonce 即 READY，不改成 BOOTLOADER_STUCK。
#[test]
fn i326_u8_passthrough_profile_login_fsm_unchanged() {
    let mut sp = session_profile_for("uboot-template");
    sp.template.timeout_s = TIMEOUT_S;
    let rig = LoginRig::new()
        .on_eq("", "\r\n=> ")
        .on_prefix(
            "echo __READY__",
            "echo __READY__{nonce}\r\n__READY__{nonce}\r\n=> ",
        )
        .build();
    assert_eq!(probe(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(tx(&rig), ["\n", READY_TX]);
}

/// U7 改版 L3：鎖定期間的解除判斷（純函式）在三種出貨 profile 上的正、反例。
///
/// 反例＝板子仍在 bootloader（prompt 重畫、banner／倒數、命令回顯與輸出、進度、用法行、打到一半而含 `名稱@名稱` 的命令）
/// 或只以 `#`／`$`／`>` 結尾而沒有 `名稱@名稱`（L7：這種板子由手動 recover 確認）——都不得解除。正例＝kernel 開機訊息
/// （行首，可先有時間戳）、login／boot_done 尾行、`名稱@名稱` 的 shell prompt——都要解除。另驗一行被切成多塊時以累積的
/// 文字判斷（呼叫端傳入的是自上一行開頭起的文字）。
///
/// 改壞 `bootloader_exit_evidence` 的任一分支即紅：kernel 行首錨點、(b)、(c) 的 `名稱@名稱`、命令回顯的排除、bootloader
/// 尾行的排除（單獨拿掉時由 op3 的半行 `=>` 列轉紅：沒有尾端空白，命令回顯的排除接不住），以及兩者排在 kernel 訊息判斷
/// 之前的順序（V053-6705151-1 的五列：兩者一起移回 kernel 判斷之後五列都紅；只移命令回顯由 `=> n`、`=> nand erase.chip`
/// 兩列轉紅；只移 bootloader 尾行由 op3 半行 `=>` 那列轉紅）。
#[test]
fn i326_l3_exit_evidence_shipped_profiles() {
    use sw_core::quiet_gate::{bootloader_exit_evidence, BootloaderExit};
    use sw_core::template_patterns::TemplatePatterns;
    use BootloaderExit::*;

    fn ev(profile: &str, text: &str) -> Option<BootloaderExit> {
        let sp = prof(profile);
        let patterns = TemplatePatterns::for_template(&sp.template);
        bootloader_exit_evidence(text, &patterns, patterns.bootloader_or_fallback())
    }

    let not_evidence: &[(&str, &str)] = &[
        ("brcm-template", "\r\n=> "),
        (
            "brcm-template",
            "\r\nU-Boot 2024.04 (Nov 19 2026)\r\nHit any key to stop autoboot:  3 ",
        ),
        ("brcm-template", "Loading: #################\r\n\t #"),
        ("brcm-template", "gpio <input|set|clear|toggle> <pin>\r\n"),
        ("brcm-template", "=> echo root@x #"),
        (
            "brcm-template",
            "printenv\r\nbootcmd=run boot; echo Starting kernel\r\n=> ",
        ),
        ("brcm-template", "printenv user\r\nuser=root@host\r\n=> "),
        ("brcm-template", "\r\nCFE> "),
        ("brcm-template", "\r\nBCM63138>> "),
        ("brcm-template", "\r\nBusyBox v1.36\r\n# "),
        ("prpl-template", "\r\nU-Boot> "),
        (
            "prpl-template",
            "printenv ver\r\nver=U-Boot 2024.04 (Nov 19 2026)\r\n=> ",
        ),
        ("prpl-template", "=> nand erase.chip"),
        ("prpl-template", "sf erase 0 +0x2000000\r\n"),
        ("prpl-template", "\r\nCFE> "),
        ("prpl-template", "\r\n/ # "),
        ("op3-template", "\r\n=> "),
        ("op3-template", "Loading: ######################\r\n#### "),
        ("op3-template", "=> setenv bootargs root@x# "),
        ("op3-template", "\r\nU-Boot> "),
        (
            "op3-template",
            "  Starting kernel ... (indented by a script)\r\n=> ",
        ),
        ("op3-template", "\r\n$ "),
        // 審查 V053-6705151-1：同一段文字裡先有 kernel 訊息，尾行卻仍是 bootloader 尾行（U-Boot 的 `echo` 印出、開到一半
        // 又重開機回到 bootloader）或 bootloader prompt 之後的命令回顯（負載高時 human 的第一個按鍵已進視窗）——板子此刻
        // 仍在 bootloader，不得解除。
        (
            "brcm-template",
            "echo Starting kernel\r\nStarting kernel\r\n=> ",
        ),
        ("brcm-template", "Starting kernel ...\r\n=> n"),
        (
            "prpl-template",
            "boot\r\nStarting kernel ...\r\n\r\nU-Boot 2024.04 (Nov 19 2026)\r\nU-Boot> ",
        ),
        (
            "prpl-template",
            "[    0.000000] Booting Linux on physical CPU 0x0\r\n=> nand erase.chip",
        ),
        (
            "op3-template",
            "Linux version 6.1.0 (gcc 12)\r\n\r\nU-Boot 2024.04 (Nov 19 2026)\r\n=>",
        ),
    ];
    let mut wrong = Vec::new();
    for (profile, text) in not_evidence {
        if let Some(kind) = ev(profile, text) {
            wrong.push(format!("{profile} {text:?} 不得解除，卻判為 {kind:?}"));
        }
    }
    let evidence: &[(&str, &str, BootloaderExit)] = &[
        ("brcm-template", "Starting kernel ...\r\n", KernelMessage),
        (
            "brcm-template",
            "[    0.000000] Booting Linux on physical CPU 0x0\r\n",
            KernelMessage,
        ),
        (
            "brcm-template",
            "Linux version 4.19.0 (gcc 8.4)\r\n",
            KernelMessage,
        ),
        ("brcm-template", "\r\n(none) login: ", LoginPrompt),
        ("brcm-template", "\r\nroot@OpenWrt:~# ", UserAtHostPrompt),
        (
            "prpl-template",
            "[    2.345678] random: crng init done\r\n",
            KernelMessage,
        ),
        (
            "prpl-template",
            "\r\nPlease press Enter to activate this console.\r\n",
            BootDone,
        ),
        ("prpl-template", "\r\nroot@prplOS:/# ", UserAtHostPrompt),
        ("prpl-template", "\r\nlogin: ", LoginPrompt),
        (
            "op3-template",
            "[    1.234567] usb 1-1: new high-speed USB device\r\n",
            KernelMessage,
        ),
        ("op3-template", "\r\norangepi3 login: ", LoginPrompt),
        ("op3-template", "\r\nroot@orangepi3:~# ", UserAtHostPrompt),
        // 一行被切成兩塊：前一塊只到 `Starting ker`，後一塊到達時呼叫端傳入同一行累積的文字。
        ("op3-template", "Starting kernel ...", KernelMessage),
    ];
    for (profile, text, expected) in evidence {
        let got = ev(profile, text);
        if got != Some(*expected) {
            wrong.push(format!(
                "{profile} {text:?} 應判為 {expected:?}，實得 {got:?}"
            ));
        }
    }
    assert_eq!(
        ev("op3-template", "Starting ker"),
        None,
        "半個 kernel 訊息還不是證據"
    );
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}
