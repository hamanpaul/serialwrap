//! P6 Task 9：按鍵至回顯延遲與輸入洪流下的 control 延遲（`ActorRig`＋ConsoleHub＋FakeSerial loopback）。
//!
//! 規格 §1.2 SLO 的 in-process 回歸門檻；實體 115200 loopback 屬 BLOCKED-OWNER #7。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use support::*;
use sw_core::resources::MAILBOX_DATA_CHUNKS_CAP;
use sw_core::session_core::SessionRequest;
use sw_pal::fakes::serial::FakeWriteStep;
use sw_proto::constants::CONSOLE_HUB_PENDING_EVENTS;
use sw_proto::pyjson::PyValue;

/// 本檔的實時延遲測試串行執行，避免 1 MiB/s 輸入洪流測試與 10 ms 按鍵回顯 SLO 測試在同一 binary 內互搶 CPU。
static LATENCY_SERIAL: Mutex<()> = Mutex::new(());

/// 一般 CI（非插樁）下輸入洪流期間的 `get_state` p99 延遲門檻（一毫秒都不改；2026-12-25 編排者裁決 1／T9）。
const CONTROL_FLOOD_P99_LIMIT: Duration = Duration::from_millis(20);
/// 單筆控制要求等待回應的硬性逾時上限。
const CONTROL_FLOOD_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// 覆蓋率量測執行端（`scripts/rust/coverage_v053/runner.py`）設定的環境變數；一般 CI 不設。
const COVERAGE_INSTRUMENTED_ENV: &str = "SW_COVERAGE_INSTRUMENTED";

fn is_coverage_instrumented_val(val: Option<&str>) -> bool {
    val == Some("1")
}

fn is_coverage_instrumented() -> bool {
    is_coverage_instrumented_val(std::env::var(COVERAGE_INSTRUMENTED_ENV).ok().as_deref())
}

fn latency_summary(mut v: Vec<Duration>) -> (Duration, Duration, Duration, Duration) {
    v.sort();
    let at = |num: usize, den: usize| v[(v.len() * num / den).min(v.len() - 1)];
    (at(50, 100), at(95, 100), at(99, 100), *v.last().unwrap())
}

/// T9 滿載背壓與控制優先權交握觀測（V053-e4151c9-6）：
/// 必須同時證明已達 `data == CAP` 與 `pending == CAP`，且之後 hub 至少再完成兩輪迴圈（讓超額 32 塊有機會被讀取）。
#[derive(Debug, Clone)]
struct SaturatedCheck {
    data_backlog: usize,
    hub_pending: u64,
    reached_cap: bool,
    extra_hub_loops: u64,
    ctrl_witness: u64,
    ctrl_backlog: usize,
}

#[derive(Debug, Clone)]
struct FloodControlObservation {
    latencies: Vec<Duration>,
    expected_requests: usize,
    responded_requests: usize,
    timed_out_requests: usize,
    max_data_while_waiting: u64,
    max_data_backlog: usize,
    max_hub_pending: u64,
    max_tx_in_flight: u64,
    flood_chunks_sent: u64,
    enqueued_bytes: u64,
    /// 啟動洪流前 READY 握手已送出的裝置 TX 基準位移（V053-e4151c9-1：不可計入洪流 TX）。
    tx_before_flood: usize,
    /// 啟動洪流後實際送抵 UART 的洪流 payload（`b'f'`）位元組數。
    flood_tx_bytes: usize,
    /// 覆蓋率量測模式（T9）：在 data lane 滿載＋ConsoleHub pending 達上限下的確定性背壓與控制優先權觀測。
    saturated_check: Option<SaturatedCheck>,
}

const FLOOD_PAYLOAD_BYTE: u8 = b'f';

/// 按鍵到回顯的路徑上會被注入延遲的執行緒（規則甲的登記範圍；event matcher 不在路徑上）。
const KEYSTROKE_PATH_POINTS: [sw_pal::fakes::settle::DelayPoint; 4] = [
    sw_pal::fakes::settle::DelayPoint::Actor,
    sw_pal::fakes::settle::DelayPoint::Reader,
    sw_pal::fakes::settle::DelayPoint::Tx,
    sw_pal::fakes::settle::DelayPoint::Hub,
];

fn count_flood_payload_bytes(tx_after_flood: &[u8]) -> usize {
    tx_after_flood.iter().filter(|&&b| b == FLOOD_PAYLOAD_BYTE).count()
}

/// 依 2026-12-25 編排者裁決 1（T9）判定輸入洪流下的控制回應結果：
/// - 一般建置（`instrumented == false`）：照舊以絕對毫秒門檻（`p99 <= p99_limit`）與每筆成功回應判定。
/// - 覆蓋率量測建置（`instrumented == true`，由量測工具設 `SW_COVERAGE_INSTRUMENTED=1`）：
///   改判可計數事實（每筆控制要求都有回應、零逾時、`data_while_waiting <= 1` 保有控制優先權、
///   在途洪流項目數受產品有界上限節制、滿載洪流下控制要求仍不被 data 搶先且洪流確實經過 hub→actor→TX），
///   延遲數字照印。
fn evaluate_flood_control_verdict(
    obs: &FloodControlObservation,
    instrumented: bool,
    p99_limit: Duration,
) -> Result<String, String> {
    if obs.responded_requests != obs.expected_requests || obs.timed_out_requests > 0 {
        return Err(format!(
            "輸入洪流期間控制要求未全數回應：responded={}/{} timed_out={}",
            obs.responded_requests, obs.expected_requests, obs.timed_out_requests
        ));
    }
    if obs.latencies.len() != obs.expected_requests {
        return Err(format!(
            "延遲樣本筆數不符：{} != {}",
            obs.latencies.len(),
            obs.expected_requests
        ));
    }
    let (p50, p95, p, max) = latency_summary(obs.latencies.clone());
    let summary = format!(
        "輸入洪流下 get_state p99={p:?}（p50={p50:?} p95={p95:?} max={max:?}；responded={}/{} timed_out={} \
         max_data_while_waiting={} max_data_backlog={}/{} max_hub_pending={}/{} max_tx_in_flight={}/1 \
         flood_chunks={} enqueued_bytes={} tx_before_flood={} flood_tx_bytes={} saturated={:?}）",
        obs.responded_requests,
        obs.expected_requests,
        obs.timed_out_requests,
        obs.max_data_while_waiting,
        obs.max_data_backlog,
        MAILBOX_DATA_CHUNKS_CAP,
        obs.max_hub_pending,
        CONSOLE_HUB_PENDING_EVENTS,
        obs.max_tx_in_flight,
        obs.flood_chunks_sent,
        obs.enqueued_bytes,
        obs.tx_before_flood,
        obs.flood_tx_bytes,
        obs.saturated_check,
    );
    if !instrumented {
        if p > p99_limit {
            return Err(format!("{summary}；超過一般建置門檻 {p99_limit:?}"));
        }
        return Ok(summary);
    }
    // 覆蓋率插樁模式：驗證可計數產品不變量，不放寬一般 CI 的毫秒門檻。
    if obs.enqueued_bytes > 0 && obs.flood_tx_bytes == 0 {
        return Err(format!("輸入洪流已入列但未實際送達 UART（入列後遺失）：{summary}"));
    }
    if obs.flood_chunks_sent == 0 || obs.enqueued_bytes == 0 || obs.flood_tx_bytes == 0 {
        return Err(format!("輸入洪流未實際送達 UART 管線：{summary}"));
    }
    if obs.max_data_while_waiting > 1 {
        return Err(format!(
            "控制要求在 mailbox 等待期間遭超過 1 筆 data 超越（control 優先權退化）：{summary}"
        ));
    }
    if obs.max_data_backlog > MAILBOX_DATA_CHUNKS_CAP {
        return Err(format!(
            "mailbox data lane 積壓超過產品上限 {MAILBOX_DATA_CHUNKS_CAP}：{summary}"
        ));
    }
    if obs.max_hub_pending > CONSOLE_HUB_PENDING_EVENTS as u64 {
        return Err(format!(
            "ConsoleHub pending 超過產品上限 {CONSOLE_HUB_PENDING_EVENTS}：{summary}"
        ));
    }
    if obs.max_tx_in_flight > 1 {
        return Err(format!(
            "human TX pump 在途筆數超過單筆上限 1：{summary}"
        ));
    }
    let Some(sat) = obs.saturated_check.as_ref() else {
        return Err(format!("量測模式缺少滿載背壓與控制優先權驗證：{summary}"));
    };
    if !sat.reached_cap {
        return Err(format!(
            "滿載驗證交握逾時，未達 data={} 且 pending={}（最後計數 data={} pending={} extra_loops={}）：{summary}",
            MAILBOX_DATA_CHUNKS_CAP,
            CONSOLE_HUB_PENDING_EVENTS,
            sat.data_backlog,
            sat.hub_pending,
            sat.extra_hub_loops,
        ));
    }
    if sat.extra_hub_loops < 2 {
        return Err(format!(
            "滿載驗證交握逾時，達上限後 hub 僅完成 {} 輪（須至少 2 輪以證明超額輸入受背壓阻擋；最後計數 data={} pending={}）：{summary}",
            sat.extra_hub_loops,
            sat.data_backlog,
            sat.hub_pending,
        ));
    }
    if sat.data_backlog != MAILBOX_DATA_CHUNKS_CAP {
        return Err(format!(
            "滿載洪流應恰好填滿 data lane（{MAILBOX_DATA_CHUNKS_CAP}），實測 {}：{summary}",
            sat.data_backlog
        ));
    }
    if sat.hub_pending != CONSOLE_HUB_PENDING_EVENTS as u64 {
        return Err(format!(
            "滿載洪流下 ConsoleHub pending 須恰好停在產品上限 {CONSOLE_HUB_PENDING_EVENTS}（實測 {}）：{summary}",
            sat.hub_pending
        ));
    }
    if sat.ctrl_witness > 1 {
        return Err(format!(
            "滿載洪流下控制要求遭 {} 筆 data 超越（control 優先權失效）：{summary}",
            sat.ctrl_witness
        ));
    }
    if sat.ctrl_backlog < 100 {
        return Err(format!(
            "滿載驗證的控制要求未在 data lane 深度積壓下分派（backlog={}）：{summary}",
            sat.ctrl_backlog
        ));
    }
    Ok(summary)
}

/// 洪流按鍵的遞送方式。`DropKeystrokes` 供負對照：在**同一個**已 READY、已進入洪流迴圈的測試台上
/// 把每一筆洪流按鍵於送進 console 之前丟棄（V053-e4151c9-1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FloodDelivery {
    Deliver,
    DropKeystrokes,
    /// 按鍵照常入列（`enqueued_bytes > 0`），但裝置端丟棄洪流 byte、不記入 TX：
    /// 模擬「已入列、未送抵 UART」，證明取樣以送達為準而非以入列為準。
    DropAtUart,
    /// 固定扣住第一筆 TX，直到控制要求與洪流都停止才放行。
    HoldUntilLoadStops,
}

fn run_console_input_flood_probe(rounds: usize, include_saturated_check: bool) -> FloodControlObservation {
    run_console_input_flood_probe_with(rounds, include_saturated_check, FloodDelivery::Deliver)
}

fn run_console_input_flood_probe_with(
    rounds: usize,
    include_saturated_check: bool,
    delivery: FloodDelivery,
) -> FloodControlObservation {
    let rig = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let c1 = rig.attach_pty_console("c1");
    let instrumented = is_coverage_instrumented();
    // 插樁只縮小每個事件搬運的位元組數；仍透過真正的 hub→mailbox→TX，容量與判準不變。
    let chunk_bytes = if instrumented { 8 } else { 8192 };
    if instrumented {
        c1.set_read_limit(chunk_bytes);
    }
    let hub_status = rig.hub_status();
    let probe = rig.actor_probe();
    let req_before = probe.entries("Request").len();
    // V053-e4151c9-1：啟動洪流前記下 READY 握手的 TX 位移，避免把握手 probe 誤算成洪流已送抵 UART。
    let tx_before_flood = rig.dev.tx_len();
    if delivery == FloodDelivery::DropAtUart {
        rig.dev.drop_tx_byte(Some(FLOOD_PAYLOAD_BYTE));
    }

    if delivery == FloodDelivery::HoldUntilLoadStops {
        rig.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    }

    let stop = Arc::new(AtomicBool::new(false));
    let flood_chunks = Arc::new(AtomicU64::new(0));
    let flood = {
        let c1 = c1.clone();
        let stop = stop.clone();
        let flood_chunks = flood_chunks.clone();
        std::thread::spawn(move || {
            // 一般模式約 1 MiB/s；插樁模式以相同週期送出較小批次。
            let chunk = vec![FLOOD_PAYLOAD_BYTE; chunk_bytes];
            while !stop.load(Ordering::Relaxed) {
                if delivery != FloodDelivery::DropKeystrokes {
                    c1.push_input(&chunk);
                }
                flood_chunks.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(8));
            }
        })
    };

    let mut lat = Vec::with_capacity(rounds);
    let mut responded = 0usize;
    let mut timed_out = 0usize;
    let mut max_data_backlog = 0usize;
    let mut max_hub_pending = 0u64;
    let mut max_tx_in_flight = 0u64;

    let mut requests = 0;
    let flood_tx_bytes = std::thread::scope(|scope| {
        // 插樁時，獨立的控制產生器須等 UART 取樣完成才停止，避免最後一筆回覆後才排空也過關。
        struct StopLoad<'a>(&'a AtomicBool);
        impl Drop for StopLoad<'_> {
            fn drop(&mut self) { self.0.store(true, Ordering::Relaxed); }
        }
        let _stop_on_unwind = StopLoad(&stop);
        let keep_controls = instrumented.then(|| scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                let response = rig.request_async(SessionRequest::GetState)
                    .recv_timeout(CONTROL_FLOOD_REPLY_TIMEOUT)
                    .expect("持續控制負載必須回覆").expect("持續控制負載不得回錯");
                let state = response.get("session").and_then(|v| match v {
                    PyValue::Dict(d) => d.get("state").and_then(PyValue::as_str),
                    _ => None,
                });
                assert_eq!(state, Some("READY"));
                std::thread::sleep(Duration::from_millis(10));
            }
        }));
        let progress_deadline = Instant::now() + sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
        while requests < rounds
            || (instrumented && delivery == FloodDelivery::Deliver
                && count_flood_payload_bytes(&rig.dev.tx_since(tx_before_flood)) == 0
                && Instant::now() < progress_deadline)
        {
            requests += 1;
            let t = Instant::now();
            let rx = rig.request_async(SessionRequest::GetState);
            match rx.recv_timeout(CONTROL_FLOOD_REPLY_TIMEOUT) {
                Ok(Ok(resp)) => {
                    let state = resp
                        .get("session")
                        .and_then(|v| match v {
                            PyValue::Dict(d) => d.get("state").and_then(PyValue::as_str),
                            _ => None,
                        });
                    assert_eq!(state, Some("READY"), "洪流期間 GetState 回應狀態須為 READY：{resp:?}");
                    lat.push(t.elapsed());
                    responded += 1;
                }
                Ok(Err(err)) => panic!("洪流期間 GetState 回傳錯誤：{err:?}"),
                Err(_) => {
                    timed_out += 1;
                }
            }
            max_data_backlog = max_data_backlog.max(rig.data_backlog());
            max_hub_pending = max_hub_pending.max(hub_status.pending.load(Ordering::Acquire));
            max_tx_in_flight = max_tx_in_flight.max(hub_status.human_tx_pump_in_flight.load(Ordering::Acquire));
            std::thread::sleep(Duration::from_millis(10));
        }

        // 必須在產生器與控制負載結束前取樣；結束後排空的資料不能證明競爭期間有進展。
        let flood_tx_bytes = count_flood_payload_bytes(&rig.dev.tx_since(tx_before_flood));
        stop.store(true, Ordering::Relaxed);
        if delivery == FloodDelivery::HoldUntilLoadStops {
            // 負對照：負載一停就放行，而且等 UART 真的收到才往下走。取樣若被移到停止之後，這裡必定讀到正值而轉紅。
            rig.dev.release_pause();
            let deadline = Instant::now() + sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
            while count_flood_payload_bytes(&rig.dev.tx_since(tx_before_flood)) == 0 {
                assert!(Instant::now() < deadline, "負對照放行後 UART 必須收到 payload");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        flood.join().unwrap();
        if let Some(controls) = keep_controls { controls.join().unwrap(); }
        flood_tx_bytes
    });

    let entries = probe.entries("Request");
    let flood_entries = &entries[req_before.min(entries.len())..];
    assert!(
        flood_entries.len() >= responded,
        "探針紀錄的 Request 筆數（{}）少於已完成筆數（{responded}）",
        flood_entries.len()
    );
    let max_data_while_waiting = flood_entries
        .iter()
        .map(|entry| entry.data_while_waiting)
        .max()
        .unwrap_or(0);
    let enqueued_bytes = hub_status.console_input_bytes_enqueued.load(Ordering::Acquire);

    // T9 量測模式：暫停 actor 後灌入超過 data lane＋hub pending 總和的洪流，確定性驗證：
    // (1) ConsoleHub 在 pending 達 CONSOLE_HUB_PENDING_EVENTS 時暫停讀取（不超限）；
    // (2) Mailbox::recv_next 在 data lane 1024/1024 滿載時仍優先分派控制請求（data_while_waiting <= 1）。
    let saturated_check = if include_saturated_check {
        let pause = rig.pause_before_event("Request");
        let hold_rx = rig.request_async(SessionRequest::GetState);
        pause
            .entered
            .recv_timeout(sw_pal::fakes::settle::SETTLE_HARD_LIMIT)
            .expect("actor 須於安全網內進入 Request 暫停點");

        // 以替身每次 read 的批次推入足夠填滿 1024（data lane）＋64（hub pending）＋32（超額）塊。
        let burst_chunks = MAILBOX_DATA_CHUNKS_CAP + CONSOLE_HUB_PENDING_EVENTS + 32;
        c1.push_input(&vec![b'g'; chunk_bytes * burst_chunks]);

        // V053-e4151c9-6：data == CAP、pending == CAP 與之後 hub 至少再跑完兩輪皆為必須完成的交握，
        // 任一項逾時即以精確計數記錄並於判定端失敗，絕不以尚未完成的快照判過。
        let wait_limit = Instant::now() + sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
        let mut reached_cap = false;
        while Instant::now() < wait_limit {
            if rig.data_backlog() >= MAILBOX_DATA_CHUNKS_CAP
                && hub_status.pending.load(Ordering::Acquire) >= CONSOLE_HUB_PENDING_EVENTS as u64
            {
                reached_cap = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let loops_at_full = hub_status.loops.load(Ordering::Acquire);
        let extra_hub_loops = if reached_cap {
            let settle_loop_limit = Instant::now() + sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
            while hub_status.loops.load(Ordering::Acquire) < loops_at_full + 2
                && Instant::now() < settle_loop_limit
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            hub_status
                .loops
                .load(Ordering::Acquire)
                .saturating_sub(loops_at_full)
        } else {
            0
        };
        let sat_data = rig.data_backlog();
        let sat_pending = hub_status.pending.load(Ordering::Acquire);

        let before_ctrl = probe.entries("Request").len();
        let ctrl_rx = rig.request_async(SessionRequest::GetState);
        let _ = pause.resume.send(());
        let _ = hold_rx
            .recv_timeout(CONTROL_FLOOD_REPLY_TIMEOUT)
            .expect("暫停解除後 hold GetState 須回應")
            .expect("hold GetState 不得回錯");
        let ctrl_resp = ctrl_rx
            .recv_timeout(CONTROL_FLOOD_REPLY_TIMEOUT)
            .expect("滿載洪流下 GetState 不得逾時")
            .expect("滿載洪流下 GetState 不得回錯");
        let ctrl_state = ctrl_resp.get("session").and_then(|v| match v {
            PyValue::Dict(d) => d.get("state").and_then(PyValue::as_str),
            _ => None,
        });
        assert_eq!(ctrl_state, Some("READY"), "滿載洪流下 GetState 須為 READY：{ctrl_resp:?}");

        let after_entries = probe.entries("Request");
        let ctrl_entry = after_entries
            .get(before_ctrl)
            .expect("滿載洪流下的 GetState 須留下探針紀錄");
        Some(SaturatedCheck {
            data_backlog: sat_data,
            hub_pending: sat_pending,
            reached_cap,
            extra_hub_loops,
            ctrl_witness: ctrl_entry.data_while_waiting,
            ctrl_backlog: ctrl_entry.data_backlog,
        })
    } else {
        None
    };

    FloodControlObservation {
        latencies: lat,
        expected_requests: requests,
        responded_requests: responded,
        timed_out_requests: timed_out,
        max_data_while_waiting,
        max_data_backlog,
        max_hub_pending,
        max_tx_in_flight,
        flood_chunks_sent: flood_chunks.load(Ordering::Relaxed),
        enqueued_bytes,
        tx_before_flood,
        flood_tx_bytes,
        saturated_check,
    }
}

/// 一個按鍵樣本的核心取樣迴圈：必須先經 UART TX（DUT 收到該 byte），console 才可接受回顯；
/// 本地回顯（line mode）不算。`should_stop` 決定何時結束等待（`console_seen` 告知是否已於 console 端觀察到該 byte）。
fn echo_sample_until(
    rig: &ActorRig,
    console: &sw_pal::fakes::console::FakeConsoleRef,
    key: u8,
    mut should_stop: impl FnMut(Instant, bool) -> Option<String>,
) -> Result<Duration, String> {
    let before = console.written_len();
    let tx_before = rig.dev.tx_len();
    let t = Instant::now();
    console.push_input(&[key]);
    let mut uart_seen = false;
    let mut console_seen = false;
    loop {
        if !uart_seen && rig.dev.tx_len() > tx_before && rig.dev.tx_since(tx_before).contains(&key) {
            uart_seen = true;
        }
        if !console_seen && console.written_len() > before {
            let w = console.written();
            if w.len() > before && w[before..].contains(&key) {
                console_seen = true;
            }
        }
        if uart_seen && console_seen {
            return Ok(t.elapsed());
        }
        if let Some(reason) = should_stop(t, console_seen) {
            return Err(format!("uart_seen={uart_seen} console_seen={console_seen}：{reason}"));
        }
        std::thread::yield_now();
    }
}

/// 一個按鍵樣本：必須先經 UART TX（DUT 收到該 byte），console 才可接受回顯；本地回顯（line mode）不算。
/// 回 `Err` 表示 deadline 內 UART 未收到該按鍵或 console 未見回顯。
fn echo_sample(
    rig: &ActorRig,
    console: &sw_pal::fakes::console::FakeConsoleRef,
    key: u8,
    deadline: Duration,
) -> Result<Duration, String> {
    echo_sample_until(rig, console, key, |t, _| {
        (t.elapsed() >= deadline).then(|| format!("UART TX／loopback RX 未在 {deadline:?} 內完成"))
    })
}

/// 按鍵 UART 寫入「已開始、尚未送抵」期間的控制要求（V053-8ce7fe4-1）：
/// 以假 UART 的寫入同步點（`PauseBeforeSubmit`）扣住一個已出列的按鍵寫入，**在放行前**送 `GetState`，
/// 要求在寫入仍被扣住時就收到 `READY` 回應，之後才放行並確認該鍵照常回顯。
/// 以事件（寫入確實停在途中、裝置端 TX 尚未增加）證明兩者重疊；`reply_timeout` 只防測試掛死。
/// `after_held` 供負對照在寫入被扣住後、送控制要求前動手腳；正式取樣傳空閉包。
/// 任何路徑結束前都會放行寫入，不留下卡住的 writer。
fn control_during_held_keystroke_write(
    rig: &ActorRig,
    console: &sw_pal::fakes::console::FakeConsoleRef,
    key: u8,
    reply_timeout: Duration,
    after_held: &mut dyn FnMut(),
) -> Result<(), String> {
    let tx_before = rig.dev.tx_len();
    let written_before = console.written_len();
    rig.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    console.push_input(&[key]);
    if !rig.dev.wait_paused(sw_pal::fakes::settle::SETTLE_HARD_LIMIT) {
        rig.dev.clear_write_script();
        return Err("按鍵寫入未進入在途暫停點，無法建立重疊前提".to_string());
    }
    // V053-d467c09-1：進入暫停點後立刻掛上 Drop guard，確保 after_held 或控制等待中途 panic 仍必放行。
    struct ReleasePauseGuard<'a>(&'a sw_pal::fakes::serial::FakeDevice);
    impl Drop for ReleasePauseGuard<'_> {
        fn drop(&mut self) {
            self.0.release_pause();
        }
    }
    let pause_guard = ReleasePauseGuard(&rig.dev);
    after_held();
    let rx = rig.request_async(SessionRequest::GetState);
    let reply = rx.recv_timeout(reply_timeout);
    // 在放行前取樣：回應到達時，被扣住的寫入仍未送抵裝置。
    let tx_at_reply = rig.dev.tx_len();
    drop(pause_guard);
    let resp = match reply {
        Ok(Ok(resp)) => resp,
        Ok(Err(err)) => return Err(format!("按鍵寫入在途時 GetState 回錯誤：{err:?}")),
        Err(_) => return Err(format!("按鍵寫入在途時控制要求遭卡住：{reply_timeout:?} 內未收到回應")),
    };
    if tx_at_reply != tx_before {
        return Err(format!(
            "控制回應到達前按鍵已送抵 UART（tx {tx_before}→{tx_at_reply}），未能證明與在途寫入重疊"
        ));
    }
    let state = resp.get("session").and_then(|v| match v {
        PyValue::Dict(d) => d.get("state").and_then(PyValue::as_str),
        _ => None,
    });
    if state != Some("READY") {
        return Err(format!("按鍵寫入在途時 GetState 須為 READY：{resp:?}"));
    }
    // 放行後，被扣住的按鍵須照常送抵 UART 並回顯。
    let limit = Instant::now() + Duration::from_secs(2);
    loop {
        let sent = rig.dev.tx_since(tx_before).contains(&key);
        let echoed = {
            let w = console.written();
            w.len() > written_before && w[written_before..].contains(&key)
        };
        if sent && echoed {
            return Ok(());
        }
        if Instant::now() >= limit {
            return Err(format!("放行後按鍵未完成往返：sent={sent} echoed={echoed}"));
        }
        std::thread::yield_now();
    }
}

/// 一般 CI（非插樁）下按鍵→回顯的 p99 門檻（一毫秒都不改）。
const KEYSTROKE_ECHO_P99_LIMIT: Duration = Duration::from_millis(10);
/// 量測模式下穿插於按鍵取樣之間的控制要求間隔（每 N 個按鍵一次）。
const KEYSTROKE_CONTROL_EVERY: u32 = 50;

/// 按鍵回顯的判定（T9，與洪流測試同一套模式）：
/// - 一般建置：500 筆樣本齊全且 `p99 < p99_limit`（毫秒門檻不變）。
/// - 覆蓋率量測建置：樣本齊全（每個按鍵都經 UART 往返）且穿插的控制要求全數在期限內回應、零逾時
///   （「控制要求沒有被卡住」）；不以插樁放大的毫秒數判紅，實測毫秒照印。
fn evaluate_keystroke_echo_verdict(
    lat: &[Duration],
    expected_samples: usize,
    controls_expected: usize,
    controls_responded: usize,
    instrumented: bool,
    p99_limit: Duration,
) -> Result<String, String> {
    if lat.len() != expected_samples {
        return Err(format!("按鍵樣本筆數不符：{} != {expected_samples}", lat.len()));
    }
    let (p50, p95, p, max) = latency_summary(lat.to_vec());
    let summary = format!(
        "按鍵→回顯 p99={p:?}（{:.3} ms；p50={p50:?} p95={p95:?} max={max:?}；samples={}；控制要求 responded={controls_responded}/{controls_expected}）",
        p.as_secs_f64() * 1000.0,
        lat.len(),
    );
    if !instrumented {
        if p >= p99_limit {
            return Err(format!("{summary}；超過一般建置門檻 {p99_limit:?}"));
        }
        return Ok(summary);
    }
    if controls_responded != controls_expected {
        return Err(format!("按鍵取樣期間控制要求遭卡住（逾時或缺回應）：{summary}"));
    }
    Ok(summary)
}

#[test]
fn console_keystroke_echo_p99_under_10ms() {
    // 規則甲：本測試量的就是按鍵→UART→回顯的 p99 延遲（門檻 10 ms，不改）。按鍵路徑上的 actor、reader、tx、hub
    // 每筆處理前各延遲 N ms，量到的延遲必然超過門檻；event matcher 不在這條路徑上，注入它仍照常執行。
    if sw_pal::fakes::settle::not_applicable_under_injection(
        &KEYSTROKE_PATH_POINTS,
        "量的是按鍵到回顯的 p99 延遲（10 ms 門檻）；按鍵路徑上的執行緒每筆都被延遲",
    ) {
        return;
    }
    let _guard = LATENCY_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rig = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let c1 = rig.attach_pty_console("c1");
    rig.dev.set_loopback(true); // DUT 端收到的每個 byte 立即回送為 RX
    std::thread::sleep(Duration::from_millis(50));
    // sol 補審 Medium（17270a4）：先確認 c1 為 raw owner，量到的才是 UART loopback 而非 line editor 本地回顯。
    let list = rig.request(SessionRequest::ConsoleList);
    let rows = match list.get("consoles") {
        Some(PyValue::List(rows)) => rows.clone(),
        other => panic!("console_list：{other:?}"),
    };
    let owner_is_c1 = rows.iter().any(|row| match row {
        PyValue::Dict(d) => {
            d.get("client_id") == Some(&PyValue::from("c1")) && d.get("interactive_owner") == Some(&PyValue::Bool(true))
        }
        _ => false,
    });
    assert!(owner_is_c1, "c1 須為 raw owner：{rows:?}");
    let instrumented = is_coverage_instrumented();
    let mut lat = Vec::new();
    let mut controls_expected = 0usize;
    let mut controls_responded = 0usize;
    for i in 0..500u32 {
        let key = b'a' + (i % 26) as u8;
        match echo_sample(&rig, &c1, key, Duration::from_secs(2)) {
            Ok(d) => lat.push(d),
            Err(e) => panic!("第 {i} 個按鍵：{e}"),
        }
        std::thread::sleep(Duration::from_millis(5));
        // 量測模式：每 N 個按鍵，另以假 UART 寫入同步點扣住一個在途按鍵寫入，於放行前送控制要求（不計入按鍵樣本時間），
        // 確認 control 路徑在按鍵寫入處理中沒有被卡住（V053-8ce7fe4-1）。
        if instrumented && i % KEYSTROKE_CONTROL_EVERY == KEYSTROKE_CONTROL_EVERY - 1 {
            controls_expected += 1;
            match control_during_held_keystroke_write(&rig, &c1, key, CONTROL_FLOOD_REPLY_TIMEOUT, &mut || {}) {
                Ok(()) => controls_responded += 1,
                Err(e) => eprintln!("[T9] 第 {i} 個按鍵的在途控制要求失敗：{e}"),
            }
        }
    }
    match evaluate_keystroke_echo_verdict(
        &lat,
        500,
        controls_expected,
        controls_responded,
        instrumented,
        KEYSTROKE_ECHO_P99_LIMIT,
    ) {
        // 量測模式下實測毫秒照印，供與一般 CI 門檻對照。
        Ok(summary) => eprintln!("[T9 instrumented={instrumented}] {summary}"),
        Err(msg) => panic!("{msg}"),
    }
}

/// V053-8ce7fe4-1：按鍵 UART 寫入在途（被假裝置扣住）時，控制要求須在放行前就得到 READY 回應。
/// 一般與插樁模式都跑（不涉及毫秒門檻，只驗證重疊事件）。
#[test]
fn console_control_not_blocked_by_inflight_keystroke_write() {
    let _guard = LATENCY_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rig = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let c1 = rig.attach_pty_console("c1");
    rig.dev.set_loopback(true);
    std::thread::sleep(Duration::from_millis(50));
    for key in [b'a', b'b', b'c'] {
        control_during_held_keystroke_write(&rig, &c1, key, CONTROL_FLOOD_REPLY_TIMEOUT, &mut || {})
            .unwrap_or_else(|e| panic!("按鍵 {}：{e}", key as char));
    }
}

/// 負對照：actor 卡在某個 Request（控制路徑確實被卡住）時，同一個 helper 必須回報「遭卡住」，
/// 證明上面的測試不會在控制路徑卡住時仍得到通過。
#[test]
fn console_control_blocked_is_detected_by_held_write_helper() {
    let _guard = LATENCY_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rig = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let c1 = rig.attach_pty_console("c1");
    rig.dev.set_loopback(true);
    std::thread::sleep(Duration::from_millis(50));
    let mut held = None;
    let err = control_during_held_keystroke_write(&rig, &c1, b'x', Duration::from_millis(300), &mut || {
        // 按鍵寫入已被扣住之後，再讓 actor 卡在某個 Request：控制路徑確實被卡住。
        let pause = rig.pause_before_event("Request");
        let hold_rx = rig.request_async(SessionRequest::GetState);
        pause
            .entered
            .recv_timeout(sw_pal::fakes::settle::SETTLE_HARD_LIMIT)
            .expect("actor 須於安全網內進入 Request 暫停點");
        held = Some((pause, hold_rx));
    })
    .expect_err("控制路徑被卡住時 helper 必須回報失敗");
    assert!(err.contains("遭卡住"), "{err}");
    let (pause, hold_rx) = held.expect("after_held 須已執行");
    let _ = pause.resume.send(());
    let _ = hold_rx.recv_timeout(CONTROL_FLOOD_REPLY_TIMEOUT);
}

/// V053-d467c09-1 回歸：`after_held` 中途 panic 時，helper 的 Drop guard 仍須放行暫停中的寫入，不留下卡住的 writer。
#[test]
fn console_held_write_helper_releases_pause_on_after_held_panic() {
    let _guard = LATENCY_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rig = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let c1 = rig.attach_pty_console("c1");
    rig.dev.set_loopback(true);
    std::thread::sleep(Duration::from_millis(50));
    let tx_before = rig.dev.tx_len();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = control_during_held_keystroke_write(&rig, &c1, b'q', Duration::from_millis(300), &mut || {
            panic!("模擬 after_held 中途 panic");
        });
    }));
    assert!(caught.is_err(), "after_held 的 panic 應向外傳遞");
    let limit = Instant::now() + Duration::from_millis(500);
    let mut released = false;
    while Instant::now() < limit {
        if rig.dev.tx_since(tx_before).contains(&b'q') {
            released = true;
            break;
        }
        std::thread::yield_now();
    }
    if !released {
        // 避免測試失敗時把背景 writer 卡死於 drop 階段
        rig.dev.release_pause();
    }
    assert!(released, "after_held 中途 panic 後，Drop guard 必須放行在途寫入讓按鍵送抵 UART");
}

/// T9 回歸：按鍵回顯判定在一般建置仍以 10 ms 門檻判紅；量測模式改判控制要求未被卡住並照印毫秒。
#[test]
fn console_keystroke_echo_verdict_modes() {
    let fast: Vec<Duration> = (0..500).map(|_| Duration::from_micros(300)).collect();
    let slow: Vec<Duration> = (0..500).map(|_| Duration::from_millis(40)).collect();
    let limit = KEYSTROKE_ECHO_P99_LIMIT;

    // 一般建置：快通過；慢（插樁放大的數字）仍必紅，門檻不變。
    assert!(evaluate_keystroke_echo_verdict(&fast, 500, 0, 0, false, limit).is_ok());
    let err = evaluate_keystroke_echo_verdict(&slow, 500, 0, 0, false, limit)
        .expect_err("一般建置 p99 超過 10 ms 必須失敗");
    assert!(err.contains("超過一般建置門檻"), "{err}");
    // 一般建置的 10 ms 為嚴格小於。
    let at_limit: Vec<Duration> = (0..500).map(|_| limit).collect();
    assert!(evaluate_keystroke_echo_verdict(&at_limit, 500, 0, 0, false, limit).is_err());

    // 量測模式：慢數字不因毫秒判紅，但印出實測毫秒。
    let ok = evaluate_keystroke_echo_verdict(&slow, 500, 10, 10, true, limit)
        .expect("量測模式：控制要求全數回應時不以毫秒判紅");
    assert!(ok.contains("p99=") && ok.contains("40.000 ms"), "須印出實測毫秒：{ok}");
    // 量測模式：控制要求被卡住（缺回應）、樣本不足皆必紅。
    let stuck = evaluate_keystroke_echo_verdict(&slow, 500, 10, 9, true, limit)
        .expect_err("控制要求缺回應必須失敗");
    assert!(stuck.contains("遭卡住"), "{stuck}");
    assert!(evaluate_keystroke_echo_verdict(&slow[..499], 500, 10, 10, true, limit).is_err());
    assert!(evaluate_keystroke_echo_verdict(&fast[..499], 500, 0, 0, false, limit).is_err());
}

/// 負對照：line mode（第二個 console、非 raw owner）的本地回顯不經 UART，`echo_sample_until` 必須判為失敗——
/// 證明上面的 SLO 測試不會把本地回顯量成 DUT 回顯。
/// 必須在**同一次取樣**中確實觀察到本地回顯 `z` 且 UART 沒有 `z` 後才結束取樣並斷言拒絕，不得以「回顯尚未到達」
/// 的固定逾時代替拒絕結果（否則移除 `uart_seen &&` 也會假綠）。
#[test]
fn console_echo_sample_rejects_local_echo() {
    let _guard = LATENCY_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rig = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let _c1 = rig.attach_pty_console("c1");
    let c2 = rig.attach_pty_console("c2");
    rig.dev.set_loopback(true);
    // 先等兩個 console 的註冊對 actor 可見（c1 為 raw owner、c2 為非 owner 的 line mode），再開始負對照取樣。
    rig.wait_for("c1 為 raw owner 且 c2 為非 owner", |r| {
        let list = r.request(SessionRequest::ConsoleList);
        let Some(PyValue::List(rows)) = list.get("consoles") else {
            return false;
        };
        let has_c1_owner = rows.iter().any(|row| match row {
            PyValue::Dict(d) => {
                d.get("client_id") == Some(&PyValue::from("c1"))
                    && d.get("interactive_owner") == Some(&PyValue::Bool(true))
            }
            _ => false,
        });
        let has_c2_line = rows.iter().any(|row| match row {
            PyValue::Dict(d) => {
                d.get("client_id") == Some(&PyValue::from("c2"))
                    && d.get("interactive_owner") == Some(&PyValue::Bool(false))
            }
            _ => false,
        });
        has_c1_owner && has_c2_line
    });
    let before = c2.written_len();
    let tx_before = rig.dev.tx_len();
    let hub_status = rig.hub_status();
    let actor_probe = rig.actor_probe();
    let started = Instant::now();
    let hard = started + sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
    let mut stall_deadline = started + RIG_WAIT;
    let mut last_progress = (
        c2.written_len(),
        hub_status.loops.load(Ordering::Acquire),
        actor_probe.data_items(),
    );
    let mut barrier_done = false;
    let r = echo_sample_until(&rig, &c2, b'z', |_t, console_seen| {
        if console_seen {
            if !barrier_done {
                // 先以 actor 屏障確認該輸入事件已完整結算，並讓取樣迴圈再檢一次 uart_seen 後才停止。
                let _ = rig.get_state();
                barrier_done = true;
                return None;
            }
            return Some("已觀察到本地回顯，但 UART 未收到該鍵（line mode 本地回顯被拒絕）".to_string());
        }
        let now = Instant::now();
        let progress = (
            c2.written_len(),
            hub_status.loops.load(Ordering::Acquire),
            actor_probe.data_items(),
        );
        if progress != last_progress {
            last_progress = progress;
            stall_deadline = (now + RIG_WAIT).min(hard);
        }
        assert!(
            now < stall_deadline,
            "line editor 確實本地回顯（負對照前提）：{RIG_WAIT:?} 內沒有進展"
        );
        std::thread::sleep(Duration::from_millis(1));
        None
    });
    let err = r.expect_err("line mode 本地回顯不得通過");
    assert!(
        err.contains("console_seen=true"),
        "必須於同一次取樣內實際觀察到本地回顯再拒絕：{err}"
    );
    assert!(
        err.contains("uart_seen=false"),
        "line mode 單字元不得送至 UART：{err}"
    );
    assert!(c2.written()[before..].contains(&b'z'), "line editor 確實本地回顯");
    assert!(
        !rig.dev.tx_since(tx_before).contains(&b'z'),
        "負對照前提：UART 不得收到本地回顯的單字元"
    );
}

#[test]
fn console_input_flood_keeps_control_latency() {
    // 規則甲：本測試量的是輸入洪流下 get_state 的 p99 延遲（20 ms 門檻，不改）；actor 每筆處理前延遲 N ms，
    // 控制要求的回應時間必然超過門檻。
    if sw_pal::fakes::settle::not_applicable_under_injection(
        &[sw_pal::fakes::settle::DelayPoint::Actor],
        "量的是輸入洪流下 get_state 的 p99 延遲（20 ms 門檻）；actor 每筆都被延遲",
    ) {
        return;
    }
    let _guard = LATENCY_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let instrumented = is_coverage_instrumented();
    let obs = run_console_input_flood_probe(100, instrumented);
    match evaluate_flood_control_verdict(&obs, instrumented, CONTROL_FLOOD_P99_LIMIT) {
        Ok(summary) => {
            // 裁決 1：覆蓋率量測模式下延遲數字照印（一般模式印出亦無害，供診斷）。
            eprintln!("[T9 instrumented={instrumented}] {summary}");
        }
        Err(msg) => panic!("{msg}"),
    }
}

/// 2026-12-25 編排者裁決 1（T9）回歸測試：
/// 1. 未設定 `SW_COVERAGE_INSTRUMENTED=1` 時仍以毫秒門檻判定（把門檻設為 0 必紅）。
/// 2. 覆蓋率量測模式照印延遲數字並驗證所有可計數事實，任一產品不變量被破壞皆轉紅。
#[test]
fn console_input_flood_uninstrumented_enforces_ms_threshold() {
    // 規則甲（洪流類）：本測試以真實輸入洪流（約 1 MiB/s、取樣窗口約 0.1 秒）取得觀測，核對「洪流確實經 hub→actor→TX
    // 送抵 UART」等可計數事實。hub 每筆處理前延遲 N ms 時，窗口內連第一塊洪流都過不了 hub（enqueued_bytes=0），
    // 洪流吞吐的前提不成立；判準不改。
    if sw_pal::fakes::settle::not_applicable_under_injection(
        &[sw_pal::fakes::settle::DelayPoint::Hub],
        "洪流類：取樣窗口約 0.1 秒，hub 每筆延遲 100 ms 時洪流來不及經過 hub",
    ) {
        return;
    }
    let _guard = LATENCY_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    assert!(!is_coverage_instrumented_val(None));
    assert!(!is_coverage_instrumented_val(Some("")));
    assert!(!is_coverage_instrumented_val(Some("0")));
    assert!(!is_coverage_instrumented_val(Some("true")));
    assert!(is_coverage_instrumented_val(Some("1")));
    if std::env::var_os(COVERAGE_INSTRUMENTED_ENV).is_none() {
        assert!(!is_coverage_instrumented(), "未設環境變數時不得進入量測模式");
    }

    let obs = run_console_input_flood_probe(10, true);
    // 一般模式：把門檻設成 0 ms 必紅（證明未設環境變數時仍確實以毫秒門檻判定）。
    let zero_err = evaluate_flood_control_verdict(&obs, false, Duration::ZERO)
        .expect_err("一般建置模式把毫秒門檻設成 0 必須失敗");
    assert!(
        zero_err.contains("超過一般建置門檻"),
        "失敗訊息須標明超過毫秒門檻：{zero_err}"
    );

    // 量測模式：即使毫秒門檻傳 0 仍改判可計數事實並照印延遲數字。
    let summary = evaluate_flood_control_verdict(&obs, true, Duration::ZERO)
        .expect("真實洪流下可計數事實應通過");
    for needle in ["p50=", "p95=", "p99=", "max="] {
        assert!(summary.contains(needle), "量測模式摘要缺少 {needle}：{summary}");
    }

    // 量測模式負對照：任一可計數不變量不成立必紅。
    let mut bad_timeout = obs.clone();
    bad_timeout.timed_out_requests = 1;
    assert!(evaluate_flood_control_verdict(&bad_timeout, true, Duration::ZERO).is_err());

    let mut bad_missing = obs.clone();
    bad_missing.responded_requests -= 1;
    assert!(evaluate_flood_control_verdict(&bad_missing, true, Duration::ZERO).is_err());

    let mut bad_witness = obs.clone();
    bad_witness.max_data_while_waiting = 2;
    assert!(evaluate_flood_control_verdict(&bad_witness, true, Duration::ZERO).is_err());

    let mut bad_backlog = obs.clone();
    bad_backlog.max_data_backlog = MAILBOX_DATA_CHUNKS_CAP + 1;
    assert!(evaluate_flood_control_verdict(&bad_backlog, true, Duration::ZERO).is_err());

    let mut bad_pending = obs.clone();
    bad_pending.max_hub_pending = CONSOLE_HUB_PENDING_EVENTS as u64 + 1;
    assert!(evaluate_flood_control_verdict(&bad_pending, true, Duration::ZERO).is_err());

    let mut bad_tx_flight = obs.clone();
    bad_tx_flight.max_tx_in_flight = 2;
    assert!(evaluate_flood_control_verdict(&bad_tx_flight, true, Duration::ZERO).is_err());

    let mut bad_no_enqueue = obs.clone();
    bad_no_enqueue.enqueued_bytes = 0;
    assert!(evaluate_flood_control_verdict(&bad_no_enqueue, true, Duration::ZERO).is_err());

    // B-1 負對照（V053-e4151c9-1）：在**同一個**已 READY、已進入洪流迴圈的測試台上丟棄洪流按鍵，
    // 取樣必須是零且量測模式判定必紅；READY 握手的 TX 非零，證明被排除的是位移而非「根本沒有 TX」。
    let dropped = run_console_input_flood_probe_with(10, false, FloodDelivery::DropKeystrokes);
    assert!(dropped.tx_before_flood > 0, "負對照前提：同一測試台的 READY 握手本身會產生非零裝置 TX");
    assert!(dropped.flood_chunks_sent > 0, "負對照前提：洪流迴圈確實執行過（只是按鍵被丟棄）");
    assert_eq!(dropped.enqueued_bytes, 0, "按鍵被丟棄時 hub 不得有任何入列位元組");
    assert_eq!(dropped.flood_tx_bytes, 0, "按鍵被丟棄時，位移後洪流 payload 取樣須為 0");
    let dropped_err = evaluate_flood_control_verdict(&dropped, true, Duration::ZERO)
        .expect_err("B-1：同一測試台丟棄洪流按鍵時量測模式必紅");
    assert!(dropped_err.contains("未實際送達 UART"), "須因洪流未送達而失敗：{dropped_err}");

    // 入列後遺失的負對照（V053-e4151c9-1 補強）：同一測試台、按鍵照常入列，但裝置端丟棄洪流 byte。
    // 入列計數非零而送達取樣為零，量測模式必須因「已入列但未送達」而紅；
    // 若把送達取樣誤接成入列計數，這支測試會轉綠而失效。
    let lost = run_console_input_flood_probe_with(10, false, FloodDelivery::DropAtUart);
    assert!(lost.tx_before_flood > 0, "負對照前提：READY 握手 TX 非零");
    assert!(lost.flood_chunks_sent > 0, "負對照前提：洪流迴圈確實執行");
    assert!(lost.enqueued_bytes > 0, "負對照前提：洪流按鍵確實入列（與丟棄於入列前的負對照不同）：{lost:?}");
    assert_eq!(lost.flood_tx_bytes, 0, "裝置端丟棄後，送達取樣須為 0");
    let lost_err = evaluate_flood_control_verdict(&lost, true, Duration::ZERO)
        .expect_err("已入列但未送達 UART 時量測模式必紅");
    assert!(lost_err.contains("已入列但未實際送達"), "須因入列後遺失而失敗：{lost_err}");

    let mut bad_sat_witness = obs.clone();
    bad_sat_witness.saturated_check = Some(SaturatedCheck {
        data_backlog: MAILBOX_DATA_CHUNKS_CAP,
        hub_pending: CONSOLE_HUB_PENDING_EVENTS as u64,
        reached_cap: true,
        extra_hub_loops: 2,
        ctrl_witness: 2,
        ctrl_backlog: 1024,
    });
    assert!(evaluate_flood_control_verdict(&bad_sat_witness, true, Duration::ZERO).is_err());

    let mut bad_sat_pending = obs.clone();
    bad_sat_pending.saturated_check = Some(SaturatedCheck {
        data_backlog: MAILBOX_DATA_CHUNKS_CAP,
        hub_pending: CONSOLE_HUB_PENDING_EVENTS as u64 + 1,
        reached_cap: true,
        extra_hub_loops: 2,
        ctrl_witness: 0,
        ctrl_backlog: 1024,
    });
    assert!(evaluate_flood_control_verdict(&bad_sat_pending, true, Duration::ZERO).is_err());

    // B-6 負對照：未達上限交握（reached_cap=false 或 pending 停在 1..63 或 hub 未再跑滿 2 輪）皆必紅。
    let mut bad_sat_partial = obs.clone();
    bad_sat_partial.saturated_check = Some(SaturatedCheck {
        data_backlog: MAILBOX_DATA_CHUNKS_CAP,
        hub_pending: CONSOLE_HUB_PENDING_EVENTS as u64 - 1,
        reached_cap: true,
        extra_hub_loops: 2,
        ctrl_witness: 0,
        ctrl_backlog: 1024,
    });
    assert!(
        evaluate_flood_control_verdict(&bad_sat_partial, true, Duration::ZERO).is_err(),
        "B-6：pending 未達產品上限 64 不得通過"
    );

    let mut bad_sat_timeout_cap = obs.clone();
    bad_sat_timeout_cap.saturated_check = Some(SaturatedCheck {
        data_backlog: MAILBOX_DATA_CHUNKS_CAP,
        hub_pending: CONSOLE_HUB_PENDING_EVENTS as u64,
        reached_cap: false,
        extra_hub_loops: 2,
        ctrl_witness: 0,
        ctrl_backlog: 1024,
    });
    assert!(
        evaluate_flood_control_verdict(&bad_sat_timeout_cap, true, Duration::ZERO).is_err(),
        "B-6：達上限交握逾時不得以快照判過"
    );

    let mut bad_sat_timeout_loops = obs.clone();
    bad_sat_timeout_loops.saturated_check = Some(SaturatedCheck {
        data_backlog: MAILBOX_DATA_CHUNKS_CAP,
        hub_pending: CONSOLE_HUB_PENDING_EVENTS as u64,
        reached_cap: true,
        extra_hub_loops: 1,
        ctrl_witness: 0,
        ctrl_backlog: 1024,
    });
    assert!(
        evaluate_flood_control_verdict(&bad_sat_timeout_loops, true, Duration::ZERO).is_err(),
        "B-6：hub 未在達上限後至少完成 2 輪不得判過"
    );
}

/// 負對照：負載結束後才完成的 TX 不得算成負載期間有進展。
#[test]
fn coverage_flood_rejects_tx_only_after_load_stops() {
    let _serial = LATENCY_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let obs = run_console_input_flood_probe_with(10, false, FloodDelivery::HoldUntilLoadStops);
    assert!(obs.enqueued_bytes > 0, "負對照必須真的入列");
    assert_eq!(obs.flood_tx_bytes, 0, "取樣不得包含負載結束後的 TX");
    let err = evaluate_flood_control_verdict(&obs, true, Duration::ZERO)
        .expect_err("負載結束後才放行的 TX 必須被拒絕");
    assert!(err.contains("已入列但未實際送達"), "{err}");
}

/// C6 X6：只做一輪回顯參考量測；30 秒只作失敗保護，不用忙碌主機的毫秒數放行。
#[test]
fn c6_x6_echo_reference_once() {
    let rig = ActorRig::new_with_hub(SHELL_PROFILE).ready();
    let console = rig.attach_pty_console("c6");
    rig.dev.set_loopback(true);
    let before = console.written_len();
    let tx_before = rig.dev.tx_len();
    let start = Instant::now();
    console.push_input(b"x");
    assert!(console.wait_written_len(before + 1, Duration::from_secs(30)), "X6：回顯事件須送達");
    let elapsed = start.elapsed();
    assert!(rig.dev.tx_since(tx_before).contains(&b'x'), "X6：按鍵須經 UART");
    assert!(console.written()[before..].contains(&b'x'), "X6：須為 DUT 回顯");
    eprintln!("C6 echo_reference_us={}", elapsed.as_micros());
}
