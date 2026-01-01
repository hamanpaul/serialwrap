// issue 485／492／493／495／499：以固定種子隨機交錯「打字、寫入結果、換人、離線、命令、agent lease、self-test、確認探測、寫入端暫時
// 擋下、密碼提示、lease 過期、輸入作廢（開機 banner、recovery、`reboot`）、agent 的 interactive-send、TCP console、一次貼上多行」，
// 每一步檢查：
// - 確認探測、命令執行、agent lease 期間不寫入主控台輸入；有命令執行中時寫入端的輸入閘門一定關著。
// - 密碼提示期間打的那一行，送出時完整遮蔽、不回顯、不留在命令紀錄；其他行不遮。
// - 寫入端擋下的輸入不會在沒有其他事件時一再重送。
// 全部靜止後檢查：每個人打的字依原順序恰好一次，不是送出就是留下紀錄；送出的每一行都是他打的某一行，不會少了前半或後半。
// 輸入作廢過的那幾趟，還在線的人的字只有合計的 WARNING，所以改比對合計；整行命令仍不得缺後半。
#![cfg(feature = "test-fakes")]
mod support;

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use support::{agent_submit, CoreHarness};
use sw_core::deferred::InvalidateReason;
use sw_core::human_console::out_ring::OutItem;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::ControlEvent;
use sw_core::op_runner::{OpOutcome, OpSpec};
use sw_core::session_core::{Effect, SessionRequest};
use sw_core::tx_writer::{Fence, FenceReject, OpId};
use sw_pal::traits::TxOutcome;
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyValue};

const PROFILE: &str = r#"profiles:
  r:
    platform: shell
    prompt_regex: '(?m)^root@prplOS:.*# '
    login_regex: '(?mi)^login:\s*$'
    password_regex: 'Password: ?$'
    timeout_s: 2.0
targets:
  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}
"#;

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

/// xorshift64：同一個種子每次都走同一條路。
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// 這一趟額外加入的干擾。
#[derive(Clone, Copy, Debug, Default)]
struct Extra {
    rejects: bool,
    password: bool,
    expiry: bool,
    /// 輸入作廢（開機 banner、recovery）與真的 reboot 命令。
    invalidate: bool,
    /// agent 的 interactive-send 在途。
    send: bool,
    tcp: bool,
    paste: bool,
    /// 集中走確認探測期間的打字、換人與 reboot。
    focus: bool,
    /// 集中走排在 agent 命令後面的整行，其中有互動程式、也有逾時升格的。直接打進程式的字不核對去向。
    program: bool,
}

struct Walk {
    h: CoreHarness,
    extra: Extra,
    log: Vec<String>,
    live: Vec<(String, bool)>,
    typed: BTreeMap<String, String>,
    sent: BTreeMap<String, String>,
    seen: HashSet<String>,
    ops: Vec<OpId>,
    lease: Option<String>,
    self_test: Option<bool>,
    probing: bool,
    /// 寫入端接下來還會擋下幾筆（升級交接凍結期間）。
    rejects_left: usize,
    ever_rejected: bool,
    password_prompt: bool,
    /// 密碼提示期間開始的一行還沒打完的人，與打字時的輸入世代：輸入作廢過就重新判定。
    password_line: BTreeMap<String, u64>,
    /// 寫入端對在途那一筆的判定；還沒回報給 core。
    verdict: Option<Option<FenceReject>>,
    next_console: usize,
    next_token: usize,
    bad: Vec<String>,
    /// 直接呼叫 core 的步驟回傳的 META（harness 不收）。
    direct_metas: Vec<PyDict>,
    metas_seen: usize,
    /// 還連著的人在這一行（第幾行）丟過半行而且有紀錄。
    cut_lines: HashSet<(String, usize)>,
    line_cmds: Vec<(String, String)>,
    secret_lines: HashSet<(String, usize)>,
    sending: Option<OpId>,
    /// 從 human 整行起跑的 op：（誰打的, 是不是互動程式）。
    human_ops: BTreeMap<u64, (String, bool)>,
    /// 執行中的互動程式（或逾時升格的命令）的 lease。
    program_lease: Option<String>,
}

fn human_txs(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::HumanTx { payload, .. } => Some(String::from_utf8_lossy(payload).into_owned()),
            _ => None,
        })
        .collect()
}

impl Walk {
    fn new(extra: Extra) -> Walk {
        let mut h = CoreHarness::new(PROFILE);
        h.to_ready();
        h.set_auto_complete_human_tx(false);
        h.clock.advance(secs(1));
        Walk {
            h,
            extra,
            log: vec![],
            live: vec![],
            typed: BTreeMap::new(),
            sent: BTreeMap::new(),
            seen: HashSet::new(),
            ops: vec![],
            lease: None,
            self_test: None,
            probing: false,
            rejects_left: 0,
            ever_rejected: false,
            password_prompt: false,
            password_line: BTreeMap::new(),
            verdict: None,
            next_console: 0,
            next_token: 0,
            bad: vec![],
            direct_metas: vec![],
            metas_seen: 0,
            cut_lines: HashSet::new(),
            line_cmds: vec![],
            secret_lines: HashSet::new(),
            sending: None,
            human_ops: BTreeMap::new(),
            program_lease: None,
        }
    }

    /// 每個事件之後：收集效果並檢查隨時都要成立的條件。
    fn absorb(&mut self, what: String, fx: Vec<Effect>) {
        let o = &self.h.core.human_console().ownership;
        if o.pending_owner.is_some() && [&o.interactive_owner, &o.suspended_owner].contains(&&o.pending_owner) {
            self.bad.push("已經有輸入權的人還列在等候中".into());
        }
        let was_running = !self.ops.is_empty();
        for effect in &fx {
            match effect {
                Effect::StartOp { spec: OpSpec::InteractiveSend { .. }, grant } => self.sending = Some(grant.op_id),
                Effect::StartOp { spec, grant } => {
                    match spec {
                        OpSpec::InteractiveOpenCmd { owner, .. } => _ = self.human_ops.insert(grant.op_id.0, (owner.clone(), true)),
                        OpSpec::Command(command) if command.req.source.starts_with("human:") => {
                            self.human_ops.insert(grant.op_id.0, (command.req.source.clone(), false));
                            let lease = self.h.core.active_lease().map(|lease| &lease.interactive_id);
                            if lease.is_some() && lease == self.program_lease.as_ref() {
                                self.bad.push(format!("排隊的整行 {:?} 送進執行中的互動程式", command.req.command));
                            }
                        }
                        _ => {}
                    }
                    self.ops.push(grant.op_id);
                }
                Effect::HumanTx { permit, payload, .. } => {
                    let masked = permit
                        .secret_tx
                        .as_ref()
                        .filter(|secret| secret.window_active_for_test())
                        .map_or(0, |secret| secret.masked_len_for_test().min(payload.len()));
                    if payload[masked..].contains(&b'S') {
                        self.bad.push(format!("密碼明文 {:?}（只遮 {masked}）", String::from_utf8_lossy(payload)));
                    }
                }
                Effect::ConsoleOut { item: OutItem::Display { bytes, .. }, .. } if bytes.contains(&b'S') => {
                    self.bad.push(format!("密碼回顯 {:?}", String::from_utf8_lossy(bytes)));
                }
                _ => {}
            }
        }
        // 行模式整行送出的命令，依開始執行的順序（受理後可能排在已暫存的輸入後面）。
        for record in self.h.reg.records_for_test() {
            let field = |key: &str| record.get(key).and_then(PyValue::as_str).unwrap_or_default().to_string();
            if let Some(console) = field("source").strip_prefix("human:") {
                let cmd_id = field("cmd_id");
                // 命令紀錄不得留下密碼；實際內容另外核對。
                if field("command").contains('S') {
                    self.bad.push(format!("命令紀錄出現密碼 {:?}", field("command")));
                }
                if !field("started_at").is_empty() && self.seen.insert(cmd_id.clone()) {
                    let line = self.h.reg.submitted_command_for_test(&cmd_id).expect("受理過的命令");
                    let secret = self.typed.get(console).is_some_and(|typed| {
                        typed.split('\r').enumerate().any(|(i, text)| text.ends_with(line.as_str()) && self.secret_lines.contains(&(console.to_string(), i)))
                    });
                    if !line.is_empty() && !secret && field("command") != line {
                        self.bad.push(format!("非密碼行被遮：{line:?} 紀錄={:?}", field("command")));
                    }
                    self.sent.entry(console.to_string()).or_default().push_str(&format!("{line}\r"));
                    self.line_cmds.push((console.to_string(), format!("{line}\r")));
                }
            }
        }
        let metas = self.h.wal_meta_events();
        let mut fresh: Vec<_> = metas[self.metas_seen..].to_vec();
        self.metas_seen = metas.len();
        if DIRECT.iter().any(|d| what.starts_with(d)) {
            for effect in &fx {
                if let Effect::WalMeta { meta, .. } = effect {
                    self.direct_metas.push(meta.clone());
                    fresh.push(meta.clone());
                }
            }
        }
        for meta in fresh {
            let text = |key: &str| meta.get(key).and_then(PyValue::as_str).unwrap_or_default().to_string();
            let client = text("client_id");
            if text("reason") == "client_gone_fragment" && self.live.iter().any(|(id, _)| *id == client) {
                let line = self.typed.get(&client).map_or(0, |t| t.matches('\r').count());
                self.cut_lines.insert((client, line));
            }
        }
        let txs = human_txs(&fx);
        if !txs.is_empty() {
            if self.probing {
                self.bad.push(format!("確認途中送出 {txs:?}"));
            }
            if was_running && what != "命令結束" && !self.ops.is_empty() {
                self.bad.push(format!("命令執行中送出 {txs:?}"));
            }
            if self.lease.is_some() {
                self.bad.push(format!("agent lease 期間送出 {txs:?}"));
            }
        }
        if !self.ops.is_empty() && !self.h.fence.with(|f| f.human_admission_blocked) {
            self.bad.push("有命令執行中，寫入端的輸入閘門卻開著".into());
        }
        self.log.push(format!("{what} -> tx={txs:?} 執行中={}", self.ops.len()));
    }

    fn key(&mut self, console: &str, text: &str) {
        // 算密碼的字以大寫 S 標示，方便在送出與回顯的內容裡找。一次貼上多行時，密碼提示只屬於第一行。
        let epoch = self.h.core.generations().input_epoch;
        let secret = self.password_prompt || self.password_line.get(console) == Some(&epoch);
        let first_line = text.find('\r').map_or(text.len(), |end| end + 1);
        let (head, tail) = text.split_at(first_line);
        let text = if secret { head.replace(['<', '>'], "S") + tail } else { text.to_string() };
        if secret && !head.ends_with('\r') {
            self.password_line.insert(console.to_string(), epoch);
        } else {
            self.password_line.remove(console);
        }
        let typed = self.typed.entry(console.to_string()).or_default();
        if secret {
            // 只要有一段（含 Enter）在提示期間打，整行都算密碼（BC-62）。
            self.secret_lines.insert((console.to_string(), typed.matches('\r').count()));
        }
        typed.push_str(&text);
        let fx = self.h.input(console, text.as_bytes());
        self.absorb(format!("{console} 打 {text:?}"), fx);
    }

    /// 寫入端此刻對在途那一筆的判定。
    fn judge(&mut self) {
        if self.verdict.is_none() && self.h.core.human_console().lane.in_flight().is_some() {
            let permit = self.h.last_human_permit().expect("在途那一筆");
            let mut verdict = self.h.fence.with(|st| Fence::admit(st, &permit).err());
            if verdict.is_none() && self.rejects_left > 0 {
                self.rejects_left -= 1;
                self.ever_rejected = true;
                verdict = Some(FenceReject::Frozen);
            }
            if verdict.is_none() {
                let class = permit.class;
                if !self.ops.is_empty() {
                    self.bad.push(format!("命令執行中寫入端放行 {class:?}"));
                }
                if self.lease.is_some() {
                    self.bad.push(format!("agent lease 期間寫入端放行 {class:?}"));
                }
                if self.probing {
                    self.bad.push(format!("確認途中寫入端放行 {class:?}"));
                }
            }
            self.verdict = Some(verdict);
        }
    }

    fn finish_send(&mut self) {
        if let Some(op_id) = self.sending.take() {
            let epoch = self.h.epoch();
            let fx = self.h.feed(ControlEvent::OpFinished { epoch, op_id, outcome: OpOutcome::Sent { bytes: 1 }, after_rx_seq: None });
            self.absorb("send 結束".into(), fx);
        }
    }

    fn report(&mut self) {
        self.judge();
        let Some(verdict) = self.verdict.take() else { return };
        let (_, source, payload) = self.h.human_tx().last().cloned().expect("在途那一筆");
        let fx = match verdict {
            None => {
                let console = source.strip_prefix("human:").expect("human 來源").to_string();
                self.sent.entry(console).or_default().push_str(&String::from_utf8_lossy(&payload));
                self.h.complete_human_tx(TxOutcome::Completed(payload.len()), None)
            }
            Some(why) => self.h.complete_human_tx(TxOutcome::NotSubmitted, Some(why)),
        };
        self.absorb(format!("寫入結果 {verdict:?}"), fx);
    }

    fn probe_end(&mut self) {
        if std::mem::take(&mut self.probing) {
            self.h.fence.with(|f| f.login_probe_guard = None);
            let fx = self.h.login_probe_ended();
            self.absorb("確認結束".into(), fx);
        }
    }

    fn finish_op(&mut self) {
        if self.ops.is_empty() {
            return;
        }
        let op_id = self.ops.remove(0);
        let epoch = self.h.epoch();
        let (source, program) = self.human_ops.get(&op_id.0).cloned().unzip();
        let (outcome, runs_on) = match program {
            Some(true) => (OpOutcome::Sent { bytes: 1 }, true),
            Some(false) if self.extra.program && op_id.0 % 5 == 0 => {
                (OpOutcome::PromptTimeout { stdout: String::new(), last_rx_wal_seq: None }, true)
            }
            _ => (OpOutcome::CommandResult(pydict! { "ok" => true, "status" => "ok", "stdout" => "" }), false),
        };
        let fx = self.h.feed(ControlEvent::OpFinished { epoch, op_id, outcome, after_rx_seq: None });
        if runs_on {
            self.program_lease = self.h.core.active_lease().filter(|lease| Some(&lease.owner) == source.as_ref()).map(|lease| lease.interactive_id.clone());
        }
        self.absorb("命令結束".into(), fx);
    }

    fn close_lease(&mut self) {
        if let Some(interactive_id) = self.lease.take() {
            let (_, fx) = self.h.rpc_full(SessionRequest::InteractiveClose { interactive_id });
            self.absorb("lease 關閉".into(), fx);
        }
    }

    fn self_test_end(&mut self) {
        if let Some(suspended) = self.self_test.take() {
            let fx = self.h.human_suspend_end(suspended);
            self.absorb("self-test 結束".into(), fx);
        }
    }

    fn step(&mut self, r: &mut Rng) {
        let idle = self.ops.is_empty() && !self.probing && self.self_test.is_none() && self.sending.is_none();
        let pick = if self.extra.focus {
            const FOCUS: [u64; 16] = [0, 0, 0, 0, 0, 60, 66, 75, 75, 75, 117, 117, 48, 48, 85, 85];
            FOCUS[r.below(FOCUS.len() as u64) as usize]
        } else if self.extra.program {
            const PROGRAM: [u64; 16] = [0, 0, 0, 0, 130, 130, 130, 80, 80, 85, 85, 85, 60, 66, 48, 71];
            PROGRAM[r.below(PROGRAM.len() as u64) as usize]
        } else {
            r.below(130)
        };
        match pick {
            114..=116 if self.extra.invalidate && self.self_test.is_none() => {
                let reason = if r.below(2) == 0 { InvalidateReason::BootBanner } else { InvalidateReason::Recovery };
                let fx = self.h.invalidate(reason);
                self.absorb(format!("作廢 {reason:?}"), fx);
            }
            117..=119 if self.extra.invalidate && !self.live.is_empty() => {
                let console = self.live[r.below(self.live.len() as u64) as usize].0.clone();
                self.key(&console, "reboot\r");
            }
            123..=125 if self.extra.send && self.lease.is_some() && idle => {
                let id = self.lease.clone().unwrap();
                let (_rx, fx) = self.h.rpc_deferred(SessionRequest::InteractiveSend { interactive_id: id, data: "q".into(), encoding: "plain".into() });
                self.absorb("send 開始".into(), fx);
            }
            126..=129 if self.sending.is_some() => self.finish_send(),
            0..=39 if !self.live.is_empty() => {
                let console = self.live[r.below(self.live.len() as u64) as usize].0.clone();
                self.next_token += 1;
                let text = match r.below(if self.extra.paste { 6 } else { 4 }) {
                    4 => format!("<{}>\r<{}a>", self.next_token, self.next_token),
                    5 => format!("<{}>\r<{}a>\r", self.next_token, self.next_token),
                    0 => "\r".to_string(),
                    1 => format!("<{}>\r", self.next_token),
                    _ => format!("<{}>", self.next_token),
                };
                self.key(&console, &text);
            }
            130 if !self.live.is_empty() => {
                let console = self.live[r.below(self.live.len() as u64) as usize].0.clone();
                self.next_token += 1;
                let text = format!("vi {}\r", self.next_token);
                self.key(&console, &text);
            }
            40..=47 => self.judge(),
            48..=59 => self.report(),
            60..=65 if self.live.len() < 3 => {
                self.next_console += 1;
                let console = format!("c{}", self.next_console);
                let pty = r.below(2) == 0;
                if pty {
                    let reply = self.h.attach_pty_console(&console, true);
                    if reply.get("ok") != Some(&PyValue::Bool(true)) {
                        // lease 到期後還在結算時，新的連線回可重試的忙碌。
                        assert_eq!(reply.get("error_code").and_then(PyValue::as_str), Some("SESSION_INTERACTIVE_BUSY"), "{reply:?}");
                        self.absorb(format!("{console} 連線被拒：忙碌"), vec![]);
                        return;
                    }
                } else {
                    let kind = if self.extra.tcp && r.below(2) == 0 { ConsoleTransportKind::TcpTelnet } else { ConsoleTransportKind::Com0com };
                    self.h.connect_stream_console(&console, kind);
                }
                self.live.push((console.clone(), pty));
                self.absorb(format!("{console} 連上 pty={pty}"), vec![]);
            }
            66..=70 if !self.live.is_empty() => {
                let (console, pty) = self.live.remove(r.below(self.live.len() as u64) as usize);
                let fx = if pty && r.below(2) == 0 {
                    self.h.rpc_full(SessionRequest::ConsoleDetach { client_id: console.clone() }).1
                } else {
                    self.h.disconnect(&console)
                };
                self.absorb(format!("{console} 離線"), fx);
            }
            71..=74 => {
                let fx = self.h.scan(None);
                self.absorb("hub 掃描".into(), fx);
            }
            75..=79 if self.probing => self.probe_end(),
            75..=79 if idle => {
                // 產品在主控台輸入都結算完才起跑確認探測。
                let console = self.h.core.human_console();
                let settled = console.lane.in_flight().is_none()
                    && console.lane.backlog_is_empty()
                    && console.replay_hold.as_ref().is_none_or(|hold| hold.revoked);
                if settled {
                    let guard = (self.h.epoch(), self.h.core.generations().fsm_gen);
                    self.h.fence.with(|f| f.login_probe_guard = Some(guard));
                    self.probing = true;
                    self.log.push("確認開始".into());
                }
            }
            80..=84 if self.lease.is_none() && self.self_test.is_none() => {
                let (_, fx) = self.h.rpc_full(SessionRequest::Submit(agent_submit("uptime")));
                self.absorb("agent 命令".into(), fx);
            }
            85..=90 => self.finish_op(),
            // issue 503：走訪本來就讓 com0com（沒有 human lease 的直接輸入者，見上面的連線分支）與 agent lease 隨機交錯；lease 開啟時
            // 暫停他的輸入、結束時還原補送，由同一組「恰一次、順序不變、lease 期間不寫入」的檢查涵蓋。
            91..=93 if idle && self.lease.is_none() => {
                self.h.clock.advance(secs(65));
                let (opened, fx) = self.h.rpc_full(SessionRequest::InteractiveOpen {
                    owner: "agent:a".into(),
                    timeout_s: 600.0,
                    command: String::new(),
                    allow_attached: false,
                });
                let id = opened.ok().and_then(|reply| {
                    reply.get("interactive_id").and_then(PyValue::as_str).map(str::to_string)
                });
                self.absorb(format!("lease 開啟 {}", id.is_some()), fx);
                self.lease = id;
            }
            94..=96 => self.close_lease(),
            97..=98 if idle => {
                let (suspended, fx) = self.h.human_suspend_begin();
                self.self_test = Some(suspended);
                self.absorb("self-test 開始".into(), fx);
            }
            99 => self.self_test_end(),
            100..=102 if self.lease.is_none() => {
                let mut req = agent_submit("date");
                req.trusted_human = true;
                req.source = "human".into();
                let (_, fx) = self.h.rpc_full(SessionRequest::Submit(req));
                self.absorb("可信 human 的 CLI 命令".into(), fx);
            }
            103..=106 if self.extra.rejects => {
                self.rejects_left = 1 + r.below(6) as usize;
                self.log.push(format!("寫入端接下來擋下 {} 筆", self.rejects_left));
            }
            107..=111 if self.extra.password => {
                self.password_prompt = !self.password_prompt;
                let text: &[u8] = if self.password_prompt {
                    b"\r\nPassword: "
                } else {
                    b"\r\nLogin timed out\r\nroot@prplOS:~# "
                };
                self.h.rx.observe_password_prompt_bytes(text);
                self.log.push(format!("密碼提示={}", self.password_prompt));
            }
            112..=113 if self.extra.expiry && idle => {
                self.h.clock.advance(secs(25 * 3600));
                let fx = self.h.advance(secs(1));
                self.lease = None;
                self.absorb("過了 25 小時".into(), fx);
            }
            _ => {}
        }
    }

    /// 結束所有進行中的事，直到沒有東西在途。
    fn settle(&mut self) {
        // 寫入端一直擋著、沒有其他事件：每一筆各試一次之後就要停下來等，不能不斷重送。
        if self.rejects_left > 0 {
            self.rejects_left = 1000;
            for _ in 0..60 {
                self.report();
            }
            if self.h.core.human_console().lane.in_flight().is_some() {
                self.bad.push("被擋下的輸入一再重送".into());
            }
            self.rejects_left = 0;
        }
        for _ in 0..200 {
            self.finish_send();
            self.self_test_end();
            self.probe_end();
            self.close_lease();
            if self.h.core.human_console().lane.in_flight().is_some() {
                self.report();
            } else if !self.ops.is_empty() {
                self.finish_op();
            } else {
                return;
            }
        }
        self.bad.push("200 步之後還有東西在途".into());
    }

    fn check_everything_accounted_for(&mut self) {
        self.settle();
        let console = self.h.core.human_console();
        if console.replay_hold.is_some() || !console.lane.backlog_is_empty() {
            self.bad.push("靜止後還有回放或排隊".into());
        }
        for (console, _) in self.live.clone() {
            let left = self.h.deferred_len(&console);
            // 被寫入端擋下而放回暫存的，等下一個回放點或下一次按鍵。
            if left > 0 && !self.ever_rejected {
                self.bad.push(format!("{console} 靜止後暫存還有 {left} bytes"));
            }
        }
        for (console, _) in self.live.clone() {
            self.key(&console, "\r");
            self.settle();
        }
        let fx = self.h.advance(secs(31));
        self.absorb("過了 31 秒".into(), fx);
        self.settle();
        if self.extra.program {
            return;
        }

        // META 與 WARNING（每人一筆的、以及作廢時合計的）。
        let mut recorded: BTreeMap<String, usize> = BTreeMap::new();
        let mut also_a_command: BTreeMap<String, usize> = BTreeMap::new();
        for meta in self.h.wal_meta_events().into_iter().chain(self.direct_metas.clone()) {
            let text = |key: &str| meta.get(key).and_then(PyValue::as_str).unwrap_or_default().to_string();
            if text("event") == "console_input_rejected" {
                let bytes = meta.get("bytes").and_then(PyValue::as_i64).unwrap_or(0) as usize;
                // 只有真的受理過的孤兒整行才會「命令紀錄＋丟棄紀錄」各一筆；作廢時排隊中的整行也是。
                if matches!(text("reason").as_str(), "line_rejected" | "client_gone_expired") || self.extra.invalidate {
                    *also_a_command.entry(text("client_id")).or_default() += bytes;
                }
                *recorded.entry(text("client_id")).or_default() += bytes;
            }
        }
        // 沒有開始就結束的命令（被拒、恢復時清掉）：命令紀錄本身就是說明。
        for record in self.h.reg.records_for_test() {
            let field = |key: &str| record.get(key).and_then(PyValue::as_str).unwrap_or_default().to_string();
            if let Some(console) = field("source").strip_prefix("human:").filter(|_| !self.seen.contains(&field("cmd_id"))) {
                let line = self.h.reg.submitted_command_for_test(&field("cmd_id")).expect("受理過的命令");
                *recorded.entry(console.to_string()).or_default() += line.len() + 1;
            }
        }
        // 燒錄、連線中斷、超過上限時，在線的人被丟的字只有 WARNING（每人每原因每世代一筆，D-19），沒有 META：這種人的 bytes 對不齊，只要求有紀錄。
        let meta_keys: Vec<(String, String, i64)> = self
            .h
            .wal_meta_events()
            .into_iter()
            .chain(self.direct_metas.clone())
            .filter(|m| m.get("event").and_then(PyValue::as_str) == Some("console_input_rejected"))
            .map(|m| {
                let text = |key: &str| m.get(key).and_then(PyValue::as_str).unwrap_or_default().to_string();
                (text("client_id"), text("reason"), m.get("bytes").and_then(PyValue::as_i64).unwrap_or(0))
            })
            .collect();
        let mut warn_only: HashSet<String> = HashSet::new();
        let mut left = meta_keys.clone();
        for warn in self.h.warns() {
            let field = |key: &str| {
                let rest = &warn[warn.find(key)? + key.len()..];
                Some(rest[..rest.find([' ', '）']).unwrap_or(rest.len())].to_string())
            };
            if let (Some(client), Some(reason), Some(bytes)) = (field("client_id="), field("reason="), field("bytes=").and_then(|b| b.parse::<i64>().ok())) {
                match left.iter().position(|k| *k == (client.clone(), reason.clone(), bytes)) {
                    Some(i) => drop(left.remove(i)),
                    None => drop(warn_only.insert(client)),
                }
            }
        }
        let mut unexplained = 0usize;
        for (console, typed) in self.typed.clone() {
            let sent = self.sent.get(&console).cloned().unwrap_or_default();
            let dropped = recorded.get(&console).copied().unwrap_or(0);
            let extra = also_a_command.get(&console).copied().unwrap_or(0);
            if sent.len() + dropped > typed.len() + extra {
                self.bad.push(format!("{console} 多記或重送：打 {typed:?}，送 {sent:?}，紀錄 {dropped} bytes"));
                continue;
            }
            if !warn_only.contains(&console) {
                unexplained += typed.len().saturating_sub(sent.len() + dropped);
                if !self.extra.invalidate && extra == 0 && sent.len() + dropped != typed.len() {
                    self.bad.push(format!("{console} 無聲消失：打 {typed:?}，送 {sent:?}，紀錄 {dropped} bytes"));
                    continue;
                }
            }
            let mut rest = typed.chars();
            if !sent.chars().all(|c| rest.any(|t| t == c)) {
                self.bad.push(format!("{console} 順序不對：打 {typed:?}，送 {sent:?}"));
            }
            let lines: Vec<&str> = typed.split_inclusive('\r').collect();
            let allowed = |line: &str| {
                lines.contains(&line)
                    || self.cut_lines.iter().filter(|(id, _)| *id == console).any(|(_, n)| {
                        lines.get(*n).is_some_and(|whole| {
                            let mut rest = whole.chars();
                            line.chars().all(|c| rest.any(|t| t == c))
                        })
                    })
            };
            let mut bad = Vec::new();
            if self.extra.invalidate {
                // 作廢後只留後半段可以（前半已記錄）；行命令缺後半不行。
                for (_, line) in self.line_cmds.iter().filter(|(id, _)| *id == console) {
                    if !allowed(line) && !lines.iter().any(|whole| whole.ends_with(line.as_str())) {
                        bad.push(format!("{console} 執行了缺後半的一行 {line:?}：打 {typed:?}，送 {sent:?}"));
                    }
                }
            } else {
                for line in sent.split_inclusive('\r').filter(|line| line.ends_with('\r')) {
                    if !allowed(line) {
                        bad.push(format!("{console} 送出不完整的一行 {line:?}：打 {typed:?}，送 {sent:?}"));
                    }
                }
            }
            self.bad.append(&mut bad);
        }
        // 作廢清掉的字每人都有紀錄（issue 484），合計警告不能代替。
        if unexplained > 0 {
            self.bad.push(format!("無聲消失 {unexplained} bytes"));
        }
    }
}

/// 直接呼叫 core 的步驟（不經 mailbox）。
const DIRECT: [&str; 3] = ["確認結束", "self-test", "作廢"];

fn walk(extra: Extra) {
    let env = |key: &str, default: u64| std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let (first, seeds, steps) = (env("WALK_FIRST", 1), env("WALK_SEEDS", 250), env("WALK_STEPS", 45));
    let mut failures = 0;
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut shortest: Option<(usize, String)> = None;
    for seed in first..first + seeds {
        for steps in [steps / 3, steps] {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut w = Walk::new(extra);
            for _ in 0..steps {
                w.step(&mut rng);
                if !w.bad.is_empty() {
                    break;
                }
            }
            if w.bad.is_empty() {
                w.check_everything_accounted_for();
            }
            if !w.bad.is_empty() {
                failures += 1;
                for bad in &w.bad {
                    let kind: String = bad.chars().filter(|c| !c.is_ascii_alphanumeric()).take(14).collect();
                    *kinds.entry(kind).or_default() += 1;
                }
                if shortest.as_ref().is_none_or(|(len, _)| w.log.len() < *len) {
                    let text = format!("seed={seed} steps={steps}\n  {}\n  => {:#?}", w.log.join("\n  "), w.bad);
                    shortest = Some((w.log.len(), text));
                }
            }
        }
    }
    if let Some((_, text)) = shortest {
        panic!("{extra:?}：{failures} 趟不符 {kinds:?}，最短的一趟：{text}");
    }
}

macro_rules! walks {
    ($($name:ident { $($field:ident),* })*) => {$(
        #[test]
        fn $name() {
            walk(Extra { $($field: true,)* ..Extra::default() });
        }
    )*};
}

walks! {
    i485_walk_plain {}
    i485_walk_with_writer_rejects { rejects }
    i485_walk_with_password_prompts { password }
    i485_walk_with_expired_leases { expiry }
    i485_walk_with_pastes_and_tcp { paste, tcp, expiry }
    i485_walk_with_invalidation { invalidate }
    i485_walk_with_invalidation_and_rejects { invalidate, rejects, paste }
    i485_walk_with_reboot_during_confirmation { focus, invalidate }
    i485_walk_with_agent_send { send, rejects, tcp }
    i499_walk_with_programs { program, tcp }
    i485_walk_with_everything { rejects, password, expiry, invalidate, send, tcp, paste }
}
