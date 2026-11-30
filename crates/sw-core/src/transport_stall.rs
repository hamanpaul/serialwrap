//! Transport stall 精煉（P7 Task 6；`transport_stall.py`、`_refine_probe_failure`，05 §8.4、10 G-09）。
//! 另含自 attach 起零 RX 的 probe 失敗提示（`is_never_rx_probe_failure`／`never_rx_hint`）。

use sw_pal::traits::UsbTopology;
use sw_proto::pycompat::{clean_text, py_round};
use sw_proto::pyfmt::py_repr_float;
use sw_proto::pyjson::{PyDict, PyValue};

use crate::login_fsm::LOGIN_FSM_DETAIL_ERRORS;

use crate::Mono;

/// `TRANSPORT_STALL_MIN_RX_AGE_S`（30 s）。
const TRANSPORT_STALL_MIN_RX_AGE_NS: Mono = 30_000_000_000;
pub const PASSIVE_RX_QUIET_NS: Mono = 60_000_000_000;
pub const PASSIVE_TX_WAIT_NS: Mono = 10_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassiveTransportStatus {
    RxQuiet,
    StallSuspected,
}

impl PassiveTransportStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RxQuiet => "rx_quiet",
            Self::StallSuspected => "stall_suspected",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassiveTransportInput {
    pub last_rx_mono: Option<Mono>,
    pub first_unanswered_tx_mono: Option<Mono>,
    pub now: Mono,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PassiveTransportHealth {
    pub status: PassiveTransportStatus,
    pub rx_age_s: f64,
    pub tx_wait_s: Option<f64>,
}

/// 被動診斷：曾有 RX 且靜默 ≥ 60 秒才標記；確認 TX 後再等待 ≥ 10 秒且仍無 RX，才升為疑似停流。
pub fn classify_passive_transport(
    input: PassiveTransportInput,
) -> Option<PassiveTransportHealth> {
    let last_rx = input.last_rx_mono?;
    if input.now < last_rx || input.now.saturating_sub(last_rx) < PASSIVE_RX_QUIET_NS {
        return None;
    }
    let rx_age_s = input.now.saturating_sub(last_rx) as f64 / 1_000_000_000.0;
    let tx_wait_s = input.first_unanswered_tx_mono.and_then(|tx| {
        if input.now < tx || input.now.saturating_sub(tx) < PASSIVE_TX_WAIT_NS {
            return None;
        }
        Some(input.now.saturating_sub(tx) as f64 / 1_000_000_000.0)
    });
    Some(PassiveTransportHealth {
        status: if tx_wait_s.is_some() {
            PassiveTransportStatus::StallSuspected
        } else {
            PassiveTransportStatus::RxQuiet
        },
        rx_age_s,
        tx_wait_s,
    })
}

/// BC-21 的被動提示：未做 kernel／USB 佐證；Windows 不輸出 Linux `sysfs` 復原指令。
pub fn passive_transport_hint(
    health: PassiveTransportHealth,
    busid: Option<&str>,
    windows: bool,
) -> String {
    let rx_age = py_repr_float(py_round(health.rx_age_s, 1));
    match health.status {
        PassiveTransportStatus::RxQuiet => format!(
            "本 bridge 世代已連續 {rx_age} 秒無 RX；尚未有已滿 10 秒觀測窗的有效確認 TX witness，僅標記 RX 靜默，未宣稱 transport 故障。"
        ),
        PassiveTransportStatus::StallSuspected => {
            let tx_wait = py_repr_float(py_round(health.tx_wait_s.unwrap_or(0.0), 1));
            let base = format!(
                "觀測到本 bridge 世代 {rx_age} 秒無 RX，既有已確認 TX 完成後 {tx_wait} 秒仍無 RX；\
                 疑似 transport stall，但未收集 kernel／USB 佐證，尚未證實故障原因。亦可能是 DUT 斷電、當機或程式停止回覆。"
            );
            if windows {
                return format!(
                    "{base} 請先檢查 DUT 電源、COM 裝置與 USB 連線；需要復原時以 Windows 裝置管理方式重新連接裝置。"
                );
            }
            match busid.filter(|busid| !busid.is_empty()) {
                Some(busid) => format!(
                    "{base} 請先以 dmesg 核對 host USB／usbip 證據，再視情況人工執行：sudo sh -c \
                     'echo 0 > /sys/bus/usb/devices/{busid}/authorized; echo 1 > /sys/bus/usb/devices/{busid}/authorized'\
                     （usbip 環境亦可 detach/attach 後重新連接）。"
                ),
                None => format!(
                    "{base} 請先以 dmesg 核對 host USB／usbip 證據，並依實際裝置身分選擇人工重新列舉方式。"
                ),
            }
        }
    }
}

/// `PROMPT_UNAVAILABLE`、`LOGIN_PROMPT_TIMEOUT`、`*_PROMPT_TIMEOUT`。
pub fn is_transport_refinable_error(err: &str) -> bool {
    err == "PROMPT_UNAVAILABLE" || err == "LOGIN_PROMPT_TIMEOUT" || err.ends_with("_PROMPT_TIMEOUT")
}

/// `classify_probe_failure`：可精煉碼＋probe 全程零 RX＋曾有 RX（`last_rx_mono` 非 None）＋RX 凍結 ≥ 30 s → `(TRANSPORT_STALL, true)`。
pub fn classify_probe_failure(
    err: &str,
    rx_delta: u64,
    last_rx_mono: Option<Mono>,
    now: Mono,
) -> (String, bool) {
    if err.is_empty() || !is_transport_refinable_error(err) || rx_delta != 0 {
        return (err.to_string(), false);
    }
    let Some(last) = last_rx_mono else {
        return (err.to_string(), false);
    };
    if now.saturating_sub(last) < TRANSPORT_STALL_MIN_RX_AGE_NS || now < last {
        return (err.to_string(), false);
    }
    ("TRANSPORT_STALL".to_string(), true)
}

/// `is_never_rx_probe_failure`：probe 失敗時本 session 是否自 attach 起從未收到任何 RX。
///
/// 與 [`classify_probe_failure`] 互補：那邊以條件 3（`last_rx_mono` 為 `None`）排除「從未活過」的 session，
/// 維持 `PROMPT_UNAVAILABLE`、不翻成 `TRANSPORT_STALL`；這裡只認出這一類，供呼叫端補 detail，last_error 不變。
/// 條件：`err == "PROMPT_UNAVAILABLE"`（login FSM 的 `*_PROMPT_TIMEOUT` 家族已有 rx tail detail，#174）、
/// probe 全程零 RX、`last_rx_mono` 為 `None`（Python `last_rx_mono <= 0.0`）。
pub fn is_never_rx_probe_failure(err: &str, rx_delta: u64, last_rx_mono: Option<Mono>) -> bool {
    err == "PROMPT_UNAVAILABLE" && rx_delta == 0 && last_rx_mono.is_none()
}

/// `never_rx_hint` 逐字：自 attach 起零 RX 的 probe 失敗 detail，提示先分收發方向再決定動哪一層。
/// `real_path` 為空或 `None` 時不帶括號（Python `f"（{real_path}）" if real_path else ""`）。
pub fn never_rx_hint(real_path: Option<&str>) -> String {
    let place = match real_path.filter(|p| !p.is_empty()) {
        Some(path) => format!("（{path}）"),
        None => String::new(),
    };
    format!(
        "自 attach 起未收到任何 RX 位元組{place}；本次 probe 的 host TX 寫入已完成，\
         但未觀察到 DUT TX 回傳位元組。請分別檢查 host TX → DUT RX、DUT TX → host RX 與共地，\
         也檢查 DUT 電源、console 埠和鮑率設定。零 RX 無法單獨判定接線、鮑率或 USB 問題；\
         host 已完成寫入不代表 DUT 已收到。Linux／WSL 可另查 dmesg 的 USB／usbip 錯誤；\
         Windows 可檢查裝置與 USB 連線狀態。"
    )
}

/// 10 G-09 逐字（`transport_stall_hint`；busid 由呼叫端以 `UsbTopology` 解析）。
pub fn transport_stall_hint(busid: Option<&str>, rx_age_s: f64) -> String {
    let base = format!(
        "零 RX {} 秒且 probe 期間連 echo 都無：疑似 USB/usbip read-endpoint stall（dmesg 常見 `urb stopped: -32`）；\
         serialwrap 的 recover/release+attach 無法自復，需 host 層 USB re-enumeration。\
         亦可能為 DUT 斷電/當機，請先以 dmesg 佐證再動作。",
        py_repr_float(py_round(rx_age_s, 1))
    );
    match busid.filter(|b| !b.is_empty()) {
        Some(busid) => format!(
            "{base} 復原指令：sudo sh -c 'echo 0 > /sys/bus/usb/devices/{busid}/authorized; \
             echo 1 > /sys/bus/usb/devices/{busid}/authorized'（usbip 環境亦可 usbipd detach/attach 後重新 attach）。"
        ),
        None => format!(
            "{base} 復原方式：對該 USB 裝置做 authorized 0→1 toggle\
             （/sys/bus/usb/devices/<busid>/authorized）或 usbipd detach/attach 後重新 attach。"
        ),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Refined {
    pub err: String,
    pub detail: Option<String>,
    pub stall_warning: Option<StallWarning>,
}

/// `{"event":"transport_stall_suspected","real_path":…,"rx_age_s":round1}`。
#[derive(Clone, Debug, PartialEq)]
pub struct StallWarning {
    pub log_line: String,
    pub wal_meta: PyDict,
}

/// `already_warned` 為呼叫端傳入的 `session.transport_stall_warned`；本函式只決定是否產生 warning，
/// 去重狀態由 actor 在套用 outcome 時寫回（Task 7）。
#[allow(clippy::too_many_arguments)]
pub fn refine_probe_failure(
    err: String,
    rx_before: Option<u64>,
    rx_after: Option<u64>,
    last_rx_mono: Option<Mono>,
    now: Mono,
    real_path: Option<&str>,
    usb: &dyn UsbTopology,
    already_warned: bool,
    rx_tail_4096: &str,
    com: &str,
) -> Refined {
    refine_probe_failure_with_evidence(
        err,
        rx_before,
        rx_after,
        last_rx_mono,
        now,
        real_path,
        usb,
        already_warned,
        rx_tail_4096,
        com,
        true,
    )
}

/// 以呼叫端保存的原始 outcome 判斷是否真的有 probe 失敗。
/// `probe_failed_after_tx` 僅授權 never-RX detail；STALL 與 login RX tail 沿用原優先序。
#[allow(clippy::too_many_arguments)]
pub fn refine_probe_failure_with_evidence(
    err: String,
    rx_before: Option<u64>,
    rx_after: Option<u64>,
    last_rx_mono: Option<Mono>,
    now: Mono,
    real_path: Option<&str>,
    usb: &dyn UsbTopology,
    already_warned: bool,
    rx_tail_4096: &str,
    com: &str,
    probe_failed_after_tx: bool,
) -> Refined {
    let (Some(before), Some(after)) = (rx_before, rx_after) else {
        return Refined {
            err,
            detail: None,
            stall_warning: None,
        };
    };
    // Python `rx_after - rx_before` 可為負（計數倒退）→ 非零、不翻轉；不可飽和截成 0。
    let rx_delta = after.checked_sub(before).unwrap_or(1);
    let (refined, flipped) = classify_probe_failure(&err, rx_delta, last_rx_mono, now);
    if !flipped {
        // Python `_refine_probe_failure` 未翻轉分支：login FSM 失敗碼帶 rx tail（#174）；自 attach 起零 RX 的
        // PROMPT_UNAVAILABLE 帶 `never_rx_hint`（last_error 不變、不寫 WAL META、不加 log）；其餘 None。
        let detail = if LOGIN_FSM_DETAIL_ERRORS.contains(&err.as_str()) {
            rx_tail_detail(rx_tail_4096)
        } else if probe_failed_after_tx
            && before == 0
            && after == 0
            && is_never_rx_probe_failure(&err, rx_delta, last_rx_mono)
        {
            Some(never_rx_hint(real_path))
        } else {
            None
        };
        return Refined {
            err,
            detail,
            stall_warning: None,
        };
    }
    let last = last_rx_mono.unwrap_or(0);
    let rx_age_s = now.saturating_sub(last) as f64 / 1_000_000_000.0;
    let busid = real_path.and_then(|p| usb.usb_busid(p));
    let detail = transport_stall_hint(busid.as_deref(), rx_age_s);
    let stall_warning = (!already_warned).then(|| {
        let mut wal_meta = PyDict::new();
        wal_meta.insert("event", PyValue::from("transport_stall_suspected"));
        wal_meta.insert("real_path", PyValue::from(real_path.unwrap_or("")));
        wal_meta.insert("rx_age_s", PyValue::Float(py_round(rx_age_s, 1)));
        StallWarning {
            log_line: format!(
                "session {com} 疑似 transport stall（零 RX {rx_age_s:.1}s、probe 全程無 echo，real_path={}）：{detail}",
                real_path.filter(|p| !p.is_empty()).unwrap_or("-")
            ),
            wal_meta,
        }
    });
    Refined {
        err: refined,
        detail: Some(detail),
        stall_warning,
    }
}

/// `_login_fsm_rx_tail_detail`：`clean_text(rx_tail)` 最後 300 字元；空 → None。
fn rx_tail_detail(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let cleaned = clean_text(raw);
    let count = cleaned.chars().count();
    let tail: String = cleaned.chars().skip(count.saturating_sub(300)).collect();
    (!tail.is_empty()).then_some(tail)
}
