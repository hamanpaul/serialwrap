// issue 485／492／493／495：以固定種子隨機交錯「打字、寫入結果、換人、離線、命令、agent lease、self-test、確認探測、寫入端暫時擋下、
// 密碼提示、lease 過期」，每一步檢查：
// - 確認探測、命令執行、agent lease 期間不寫入主控台輸入；有命令執行中時寫入端的輸入閘門一定關著。
// - 密碼提示期間打的那一行，送出時完整遮蔽、不回顯。
// - 寫入端擋下的輸入不會在沒有其他事件時一再重送。
// 全部靜止後檢查：每個人打的字依原順序恰好一次，不是送出就是留下紀錄；送出的每一行都是他打的某一行，不會少了前半或後半。
#![cfg(feature = "test-fakes")]
mod support;

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use support::{agent_submit, CoreHarness};
use sw_core::human_console::out_ring::OutItem;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::ControlEvent;
use sw_core::op_runner::OpOutcome;
use sw_core::session_core::{Effect, SessionRequest};
use sw_core::tx_writer::{Fence, FenceReject, OpId};
use sw_pal::traits::TxOutcome;
use sw_proto::pydict;
use sw_proto::pyjson::PyValue;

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
#[derive(Clone, Copy, PartialEq, Debug)]
enum Extra {
    None,
    WriterRejects,
    Password,
    LeaseExpiry,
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
    /// 密碼提示期間開始的一行還沒打完的人。
    password_line: HashSet<String>,
    /// 寫入端對在途那一筆的判定；還沒回報給 core。
    verdict: Option<Option<FenceReject>>,
    next_console: usize,
    next_token: usize,
    bad: Vec<String>,
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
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
            password_line: HashSet::new(),
            verdict: None,
            next_console: 0,
            next_token: 0,
            bad: vec![],
        }
    }

    /// 每個事件之後：收集效果並檢查隨時都要成立的條件。
    fn absorb(&mut self, what: String, fx: Vec<Effect>) {
        let was_running = !self.ops.is_empty();
        for effect in &fx {
            match effect {
                Effect::StartOp { grant, .. } => self.ops.push(grant.op_id),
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
                    self.sent.entry(console.to_string()).or_default().push_str(&format!("{line}\r"));
                }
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
        // 算密碼的字以大寫 S 標示，方便在送出與回顯的內容裡找。
        let secret = self.password_prompt || self.password_line.contains(console);
        let text = if secret { text.replace(['<', '>'], "S") } else { text.to_string() };
        if text.ends_with('\r') {
            self.password_line.remove(console);
        } else if secret {
            self.password_line.insert(console.to_string());
        }
        self.typed.entry(console.to_string()).or_default().push_str(&text);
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
            self.verdict = Some(verdict);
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
        let fx = self.h.feed(ControlEvent::OpFinished {
            epoch,
            op_id,
            outcome: OpOutcome::CommandResult(pydict! { "ok" => true, "status" => "ok", "stdout" => "" }),
            after_rx_seq: None,
        });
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
        let idle = self.ops.is_empty() && !self.probing && self.self_test.is_none();
        match r.below(114) {
            0..=39 if !self.live.is_empty() => {
                let console = self.live[r.below(self.live.len() as u64) as usize].0.clone();
                self.next_token += 1;
                let text = match r.below(4) {
                    0 => "\r".to_string(),
                    1 => format!("<{}>\r", self.next_token),
                    _ => format!("<{}>", self.next_token),
                };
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
                        self.log.push(format!("{console} 連線被拒：忙碌"));
                        return;
                    }
                } else {
                    self.h.connect_stream_console(&console, ConsoleTransportKind::Com0com);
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
            103..=106 if self.extra == Extra::WriterRejects => {
                self.rejects_left = 1 + r.below(6) as usize;
                self.log.push(format!("寫入端接下來擋下 {} 筆", self.rejects_left));
            }
            107..=111 if self.extra == Extra::Password => {
                self.password_prompt = !self.password_prompt;
                let text: &[u8] = if self.password_prompt {
                    b"\r\nPassword: "
                } else {
                    b"\r\nLogin timed out\r\nroot@prplOS:~# "
                };
                self.h.rx.observe_password_prompt_bytes(text);
                self.log.push(format!("密碼提示={}", self.password_prompt));
            }
            112..=113 if self.extra == Extra::LeaseExpiry && idle => {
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

        let mut recorded: BTreeMap<String, usize> = BTreeMap::new();
        // 已進命令佇列又因離線逾時或被拒而丟棄的整行，命令紀錄與丟棄紀錄各有一筆。
        let mut also_a_command: BTreeMap<String, usize> = BTreeMap::new();
        // 還連著的人因 lease 過期而丟掉半行（SC-31(b)，有紀錄）：他接著打的那一行必然不完整。
        let mut lost_half_line: HashSet<String> = HashSet::new();
        for meta in self.h.wal_meta_events() {
            let text = |key: &str| meta.get(key).and_then(PyValue::as_str).unwrap_or_default().to_string();
            if text("event") == "console_input_rejected" {
                let bytes = meta.get("bytes").and_then(PyValue::as_i64).unwrap_or(0) as usize;
                if matches!(text("reason").as_str(), "line_rejected" | "client_gone_expired") {
                    *also_a_command.entry(text("client_id")).or_default() += bytes;
                }
                if self.extra == Extra::LeaseExpiry && text("reason") == "client_gone_fragment" {
                    lost_half_line.insert(text("client_id"));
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
        for (console, typed) in self.typed.clone() {
            let sent = self.sent.get(&console).cloned().unwrap_or_default();
            let dropped = recorded.get(&console).copied().unwrap_or(0);
            let total = sent.len() + dropped;
            if total < typed.len() || total > typed.len() + also_a_command.get(&console).copied().unwrap_or(0) {
                self.bad.push(format!("{console} 打 {typed:?}，送 {sent:?}，紀錄 {dropped} bytes"));
                continue;
            }
            let mut rest = typed.chars();
            if !sent.chars().all(|c| rest.any(|t| t == c)) {
                self.bad.push(format!("{console} 順序不對：打 {typed:?}，送 {sent:?}"));
            }
            let lines: Vec<&str> = typed.split_inclusive('\r').collect();
            for line in sent.split_inclusive('\r').filter(|line| line.ends_with('\r')) {
                if !lines.contains(&line) && !lost_half_line.contains(&console) {
                    self.bad.push(format!("{console} 送出不完整的一行 {line:?}：打 {typed:?}，送 {sent:?}"));
                }
            }
        }
    }
}

fn walk(extra: Extra) {
    let env = |key: &str, default: u64| std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let (first, seeds, steps) = (env("WALK_FIRST", 1), env("WALK_SEEDS", 250), env("WALK_STEPS", 45));
    let mut failures = 0;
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
                if shortest.as_ref().is_none_or(|(len, _)| w.log.len() < *len) {
                    let text = format!("seed={seed} steps={steps}\n  {}\n  => {:#?}", w.log.join("\n  "), w.bad);
                    shortest = Some((w.log.len(), text));
                }
            }
        }
    }
    if let Some((_, text)) = shortest {
        panic!("{extra:?}：{failures} 趟不符，最短的一趟：{text}");
    }
}

#[test]
fn i485_walk_plain() {
    walk(Extra::None);
}

#[test]
fn i485_walk_with_writer_rejects() {
    walk(Extra::WriterRejects);
}

#[test]
fn i485_walk_with_password_prompts() {
    walk(Extra::Password);
}

#[test]
fn i485_walk_with_expired_leases() {
    walk(Extra::LeaseExpiry);
}
