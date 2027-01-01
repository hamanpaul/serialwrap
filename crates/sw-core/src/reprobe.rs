//! Readiness reprobe 與 bootloader 證據（P7 Task 5；`reconcile_readiness`、`_prepare_reprobe_locked`、
//! `_finish_probe_reprobe`、`_reprobe_target_still_valid_locked`、`_bootloader_evidence`，05 §6）。

use sw_proto::config_types::SessionProfile;

use crate::quiet_gate::{boot_quiet_blocks_probe, QuietState};
use crate::template_patterns::TemplatePatterns;
use crate::Mono;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReprobeState {
    pub attempts: u32,
    pub next_reprobe_at: Option<Mono>,
    pub exhausted: bool,
    pub inflight: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReprobeAction {
    Probe,
    Attach,
}

pub struct ReprobeInput<'a> {
    pub state: &'a str,
    pub by_id: &'a str,
    pub released: bool,
    pub device_present: bool,
    pub last_error: Option<&'a str>,
    pub last_rx_mono: Option<Mono>,
    pub human_active: bool,
    pub has_bridge: bool,
    pub profile: &'a SessionProfile,
}

/// `_reprobe_target_still_valid_locked` 的輸入。
pub struct ValidInput<'a> {
    pub same_bridge: bool,
    pub by_id: &'a str,
    pub released: bool,
    pub device_present: bool,
    pub state: &'a str,
    pub last_error: Option<&'a str>,
    pub human_active: bool,
    pub rx_tail_512: &'a str,
    pub profile: &'a SessionProfile,
}

/// `REPROBE_RX_IDLE_S`（3 s）。
const REPROBE_RX_IDLE_NS: Mono = 3_000_000_000;
/// `REPROBE_BACKOFF_S`（2 s）。
const REPROBE_BACKOFF_S: f64 = 2.0;
/// `REPROBE_MAX_INTERVAL_S`（15 s）。
const REPROBE_MAX_INTERVAL_S: f64 = 15.0;
/// `REPROBE_MAX_ATTEMPTS`。
pub const REPROBE_MAX_ATTEMPTS: u32 = 10;
/// R361-4（BC-33）：log 不停時的重探，RX 未曾靜默且持續至少這麼久（`T_busy = max(30 s, timeout_s)` 的下限）。
pub const REPROBE_BUSY_MIN_S: f64 = 30.0;
/// R361-4：同一段連續失敗最多幾次不等靜默的重探（`N_busy`，計入 `REPROBE_MAX_ATTEMPTS`）。
pub const REPROBE_BUSY_MAX_ATTEMPTS: u32 = 3;
/// `UBOOT_FALLBACK_PROMPTS`。
pub const UBOOT_FALLBACK_PROMPTS: [&str; 3] = ["^=> $", "^U-Boot> $", "^CFE> $"];

/// R361-4（issue 361，BC-33）：log 不停時重探的進度。
///
/// 一段連續失敗從第一次失敗起算，到 READY 或 RX 靜默滿 3 s 為止；失敗碼換成集合內的另一個碼仍算同一段。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BusyReprobe {
    /// `T_busy` 的起點：最近一次失敗，或失敗之後 RX 靜默滿 3 s 再恢復的時刻。
    since: Option<Mono>,
    /// 本段已經用掉的非靜默重探次數。
    used: u32,
    /// 最近一次規劃走的是這條路徑，且還沒有結果。
    planned: bool,
}

impl BusyReprobe {
    pub(crate) fn next_deadline(&self, profile: &SessionProfile, state: &str, error: Option<&str>) -> Option<Mono> {
        (state == "ATTACHED" && matches!(error, Some("READY_PROMPT_TIMEOUT" | "POST_LOGIN_CMD_TIMEOUT"
            | "BCM_PROMPT_TIMEOUT" | "SHELL_PROMPT_TIMEOUT" | "PRPL_PROMPT_TIMEOUT"
            | "LOGIN_PROMPT_TIMEOUT" | "PROMPT_UNAVAILABLE"))
            && profile.template.console_unlock_env.as_deref().is_none_or(str::is_empty)
            && self.used < REPROBE_BUSY_MAX_ATTEMPTS)
            .then(|| self.since.map(|at| at.saturating_add(secs_ns(
                profile.template.timeout_s.max(REPROBE_BUSY_MIN_S)))))
            .flatten()
    }

    /// 登入或重探失敗：重新計滿 `T_busy`，次數不重給。
    pub fn note_failure(&mut self, now: Mono) {
        self.since = Some(now);
        self.planned = false;
    }

    /// 目前規劃中的重探略過了 RX 靜默閘。
    pub fn planned(&self) -> bool {
        self.planned
    }

    /// 規劃之後沒有送出任何 TX 就取消：退回次數，`T_busy` 不重新計滿。
    pub fn cancel_planned(&mut self) {
        if std::mem::take(&mut self.planned) {
            self.used = self.used.saturating_sub(1);
        }
    }

    /// 收到 RX；`last_rx` 為前一次 RX。兩次相隔滿 3 s 即結束這一段，之後另起一段。
    pub fn on_rx(&mut self, last_rx: Option<Mono>, now: Mono) {
        if rx_idle_enough(last_rx, now) {
            self.used = 0;
            self.since = self.since.map(|_| now);
        }
    }

    /// 可略過靜默閘：ATTACHED、失敗碼在集合內、本段還有次數，且 RX 未曾靜默已滿 `T_busy`。
    ///
    /// console unlock profile 不適用（OD-121 D6 a）：解鎖流程要求 RX 靜默，在 log 中重探只會落到不可重探的
    /// `CONSOLE_UNLOCK_IDLE_TIMEOUT`，反而失去原本靜默後的自動恢復。
    fn eligible(&self, inp: &ReprobeInput, now: Mono) -> bool {
        let template = &inp.profile.template;
        let t_busy = secs_ns(template.timeout_s.max(REPROBE_BUSY_MIN_S));
        busy_candidate(inp)
            && template.console_unlock_env.as_deref().is_none_or(str::is_empty)
            && self.used < REPROBE_BUSY_MAX_ATTEMPTS
            && self.since.is_some_and(|since| now.saturating_sub(since) >= t_busy)
    }
}

/// R361-4 的適用狀態與失敗碼（OD-121 D2 b）。`RX_FLOOD` 保留靜默閘；`READY_NONCE_TIMEOUT`（issue 480）只走 RX 靜默後的重探，不納入 log 不停時的路徑。
fn busy_candidate(inp: &ReprobeInput) -> bool {
    inp.state == "ATTACHED"
        && matches!(
            inp.last_error,
            Some(
                "READY_PROMPT_TIMEOUT"
                    | "POST_LOGIN_CMD_TIMEOUT"
                    | "BCM_PROMPT_TIMEOUT"
                    | "SHELL_PROMPT_TIMEOUT"
                    | "PRPL_PROMPT_TIMEOUT"
                    | "LOGIN_PROMPT_TIMEOUT"
                    | "PROMPT_UNAVAILABLE"
            )
        )
}

fn secs_ns(s: f64) -> Mono {
    (s * 1_000_000_000.0).round() as Mono
}

/// `min(REPROBE_BACKOFF_S * 2**max(exp, 0), REPROBE_MAX_INTERVAL_S)`。
fn backoff(exp: u32) -> Mono {
    let factor = 2f64.powi(exp.min(16) as i32);
    secs_ns((REPROBE_BACKOFF_S * factor).min(REPROBE_MAX_INTERVAL_S))
}

/// `_is_reprobe_prompt_error`：ATTACHED 的 prompt 類失敗（含 RX_FLOOD／TRANSPORT_STALL）與 DETACHED 的逾時類失敗才可重探。
///
/// DF-27（OD-81）：另精確納入 `POST_LOGIN_CMD_TIMEOUT`（ATTACHED 與 DETACHED 皆可）。Python 基線
/// （`origin/main:sw_core/session_manager.py:2112-2136`）不含此碼，登入後命令逾時即永久停在 DETACHED；擁有者裁決 Rust
/// 以既有退避重探（Python 依 OD-75 不改）。只納入此一碼，不泛化為所有 `_TIMEOUT`（其餘 `_TIMEOUT` 照舊）。
/// issue 480：ATTACHED 另精確納入 `READY_NONCE_TIMEOUT`（探測連回顯都沒有；issue 467 之後「有回顯沒結果」已是
/// `READY_PROMPT_TIMEOUT`，兩者對使用者沒有差別）。DETACHED 不變；不泛化為所有 `_TIMEOUT`。
/// BC-12（OD-111）：DETACHED 另只接受精確的 `ATTACH_FAILED:FileNotFoundError`，沿用同一預算與退避；其他開埠錯誤不重試。
pub fn is_reprobe_prompt_error(state: &str, last_error: Option<&str>) -> bool {
    let Some(e) = last_error.filter(|e| !e.is_empty()) else {
        return false;
    };
    let timeout_like = e == "PROMPT_TIMEOUT"
        || e.ends_with("_PROMPT_TIMEOUT")
        || e == "RX_FLOOD"
        || e == "TRANSPORT_STALL"
        || e == "POST_LOGIN_CMD_TIMEOUT";
    match state {
        "ATTACHED" => e == "PROMPT_UNAVAILABLE" || e == "READY_NONCE_TIMEOUT" || timeout_like,
        "DETACHED" => timeout_like || e == "ATTACH_FAILED:FileNotFoundError",
        _ => false,
    }
}

fn rx_idle_enough(last_rx_mono: Option<Mono>, now: Mono) -> bool {
    match last_rx_mono {
        None => true,
        Some(last) => now.saturating_sub(last) >= REPROBE_RX_IDLE_NS,
    }
}

/// `_prepare_reprobe_locked` 13 步，不含 log 不停時的重探（Python 基線）。
pub fn prepare(
    r: &mut ReprobeState,
    q: &mut QuietState,
    inp: &ReprobeInput,
    now: Mono,
) -> Option<ReprobeAction> {
    prepare_with_busy(r, q, inp, &mut BusyReprobe::default(), &|| false, now)
}

/// `_prepare_reprobe_locked` 13 步，另帶 log 不停時的重探進度（R361-4：只略過 RX 靜默這一道，其餘守門不變）。
/// `console_in_use` 回報 console 是否有人在用（human 行或半行在途、agent 的 interactive lease 未到期）：只有 log 不停的
/// 路徑會問，成立就不規劃，也不留任何進度痕跡。RX 靜默後的既有重探不看它（半行在 ATTACHED 期間可能一直清不掉，看了會讓
/// session 到不了 READY），未結束的行改由 `inp.human_active` 延後，最多到最後一次送出後 60 秒（issue 483）。
/// `Attach` 時呼叫端負責 `state=ATTACHING`、`last_error=None`（本函式已記一次 attempt）；`Probe` 時設 `inflight`
/// （single-flight）與下次時間。
pub fn prepare_with_busy(
    r: &mut ReprobeState,
    q: &mut QuietState,
    inp: &ReprobeInput,
    busy: &mut BusyReprobe,
    console_in_use: &dyn Fn() -> bool,
    now: Mono,
) -> Option<ReprobeAction> {
    if inp.by_id.is_empty() || inp.released || !inp.device_present {
        return None;
    }
    if matches!(
        inp.state,
        "RELEASED" | "FLASHING" | "ATTACHING" | "RECOVERING"
    ) {
        return None;
    }
    if inp.profile.template.platform == "passthrough" && matches!(inp.state, "ATTACHED" | "READY") {
        return None;
    }
    if inp.state == "READY" {
        q.expire(now, false);
    }
    let blocks = boot_quiet_blocks_probe(q, inp.profile, now);
    let ready_reconfirm = inp.state == "READY" && q.pending && !blocks;
    if inp.state == "READY" && !ready_reconfirm {
        return None;
    }
    if inp.last_error == Some("CREDENTIALS_UNRESOLVED") {
        return None;
    }
    if r.exhausted || r.attempts >= REPROBE_MAX_ATTEMPTS {
        r.exhausted = true;
        r.next_reprobe_at = None;
        if ready_reconfirm {
            q.expire(now, true);
        }
        return None;
    }
    if r.next_reprobe_at.is_some_and(|next| now < next) {
        return None;
    }
    if blocks {
        return None;
    }
    // 非同步 reboot 的舊 shell 仍可能回應 nonce：等 banner 或寬限到期（`session_manager.py:2218-2223`）。
    // 與 quiet 守衛同語意：不排 backoff、不設 inflight、不記 attempt；到期後下一個 tick 恢復原規劃。
    if q.boot_evidence_wait_active(now) {
        return None;
    }
    if !ready_reconfirm && !is_reprobe_prompt_error(inp.state, inp.last_error) {
        return None;
    }
    let via_busy = !rx_idle_enough(inp.last_rx_mono, now);
    if via_busy && !busy.eligible(inp, now) {
        return None;
    }
    if inp.human_active {
        return None;
    }
    match inp.state {
        "ATTACHED" | "READY" => {
            if !inp.has_bridge || r.inflight {
                return None;
            }
            if via_busy && console_in_use() {
                return None;
            }
            r.next_reprobe_at = Some(now.saturating_add(backoff(r.attempts)));
            r.inflight = true;
            busy.planned = via_busy;
            busy.used += u32::from(via_busy);
            Some(ReprobeAction::Probe)
        }
        "DETACHED" => {
            record_attempt(r, now);
            Some(ReprobeAction::Attach)
        }
        _ => None,
    }
}

/// `_record_reprobe_attempt_locked`：attempts+=1；>=10 → exhausted；否則 next=now+min(2*2^(attempts-1),15)。
pub fn record_attempt(r: &mut ReprobeState, now: Mono) {
    r.attempts = r.attempts.saturating_add(1);
    if r.attempts >= REPROBE_MAX_ATTEMPTS {
        r.exhausted = true;
        r.next_reprobe_at = None;
        return;
    }
    r.next_reprobe_at = Some(now.saturating_add(backoff(r.attempts.saturating_sub(1))));
}

/// `reset_reprobe_progress`（READY 轉移點）。
pub fn reset(r: &mut ReprobeState) {
    r.attempts = 0;
    r.next_reprobe_at = None;
    r.exhausted = false;
}

/// 取消等待中的重探而保留已消耗預算；用於 release、shutdown、拔除與改綁。
pub fn cancel_pending(r: &mut ReprobeState) {
    r.next_reprobe_at = None;
    r.inflight = false;
}

/// `session_manager.py:2133-2177`；READY＋bootloader 尾行 → force expire、回 false、`last_error` 不動（D1）。
pub fn target_still_valid(
    r: &ReprobeState,
    q: &mut QuietState,
    inp: &ValidInput,
    now: Mono,
) -> bool {
    if !inp.same_bridge {
        return false;
    }
    if inp.by_id.is_empty() || inp.released || !inp.device_present {
        return false;
    }
    if !matches!(inp.state, "ATTACHED" | "READY") {
        return false;
    }
    if inp.profile.template.platform == "passthrough" {
        return false;
    }
    if inp.state == "READY" {
        q.expire(now, false);
        if !q.pending {
            return false;
        }
        if bootloader_evidence(inp.rx_tail_512, inp.profile).is_some() {
            q.expire(now, true);
            return false;
        }
    }
    if r.exhausted {
        return false;
    }
    if inp.state == "ATTACHED" && !is_reprobe_prompt_error(inp.state, inp.last_error) {
        return false;
    }
    if boot_quiet_blocks_probe(q, inp.profile, now) {
        return false;
    }
    // 收集後、寫入前才開始的證據等待（例如 reboot 剛送出）同樣擋下（`session_manager.py:2339-2340`）。
    if q.boot_evidence_wait_active(now) {
        return false;
    }
    !inp.human_active
}

/// `_finish_probe_reprobe` 的 session 欄位變更；`last_error`／`last_error_detail` 為 `None` 表示不變。
pub struct ProbeFinish {
    pub new_state: String,
    pub last_error: Option<String>,
    pub last_error_detail: Option<String>,
}

/// `_finish_probe_reprobe`：`became_ready`（session 或 probe 結果為 READY）→ reset、回 `None`；否則記 attempt，
/// pending 中再確認失敗累加 `q.attempts` 並評估終態；`bootloader_match` → `BOOTLOADER_STUCK`＋exhausted＋force expire。
/// 失敗時 probe 已把 session 收斂成 ATTACHED，`new_state` 恆為 `"ATTACHED"`。
pub fn finish_probe(
    r: &mut ReprobeState,
    q: &mut QuietState,
    became_ready: bool,
    bootloader_match: Option<String>,
    now: Mono,
) -> Option<ProbeFinish> {
    r.inflight = false;
    if became_ready {
        reset(r);
        return None;
    }
    record_attempt(r, now);
    if q.pending {
        q.attempts = q.attempts.saturating_add(1);
        q.expire(now, false);
    }
    let mut fin = ProbeFinish {
        new_state: "ATTACHED".to_string(),
        last_error: None,
        last_error_detail: None,
    };
    if let Some(matched) = bootloader_match {
        fin.last_error = Some("BOOTLOADER_STUCK".to_string());
        fin.last_error_detail = Some(format!("matched_prompt={matched}"));
        r.exhausted = true;
        r.next_reprobe_at = None;
        q.expire(now, true);
    }
    Some(fin)
}

/// `_bootloader_evidence`：`clean_text(rx_tail(512))` 尾行命中 `bootloader_prompts`（空時 `UBOOT_FALLBACK_PROMPTS`）；
/// 判斷本身為 issue 326 的共用函式 [`crate::quiet_gate::bootloader_tail`]。
///
/// 計畫 C2：樣式取自 template 已編好的版本（[`TemplatePatterns`]），不再每次編譯。
pub fn bootloader_evidence(rx_tail_512: &str, sp: &SessionProfile) -> Option<String> {
    let patterns = TemplatePatterns::for_template(&sp.template);
    crate::quiet_gate::bootloader_tail(rx_tail_512, patterns.bootloader_or_fallback())
}
