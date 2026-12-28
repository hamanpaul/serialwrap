//! 0.5.3 session 收斂的有界窮舉（`docs/session-convergence.md` 第 7 節；rulings v053「收斂規則」Q1～Q7）。
//!
//! ## actor 層（`v053_convergence_actor_exhaustive`）
//!
//! 測試台是 `CoreHarness`，測試代替 manager、executor 與保管帳本。所有非同步回應都是「待送達項目」，由窮舉決定先後：
//! 開埠（`OpenBridge`／`ClaimCustody`）、排空回條（`BeginDrain`）、落盤（`Persist`）、manager 的 attach 作業（`Reattach`、
//! fallback session 的插回、bind 後的 `DeviceOnline`）、W6 外部 attach 的 worker、保管紀錄的關閉、登入。
//!
//! - 動作：送達任一待送達項目並枚舉結果（開埠 Ok／Cancelled／NotFound／其他失敗／CloseBlocked；回條 closed:true／false；
//!   落盤成功／失敗；W6 offer／開埠失敗；保管關閉 closed:true／false）；外部事件（拔除、只有清單判定消失、插回同路徑、
//!   插回新路徑、改指、clear、recover、`recover --force`、`session.attach`、`device.attach`、release、shutdown、bind）；
//!   計時器推進 4 秒（超過停止期限 3 秒、issue 300 重試 1 秒）。
//! - 起點：見 [`STARTS`]。fallback（manager 以 W6 再偵測回應插回與 `Reattach`）只用在會走到 W6 的起點。
//! - 搜尋：依深度 BFS，每個節點從起點重播；以「actor 在途標記快照（`SessionCore::convergence_probe`）＋測試台待送達項目
//!   ＋檢查器的簿記」去重。BFS 先找到的就是最短順序。
//! - 檢查：Q3（同時 handle 數）、重複回覆與「沒有在途工作卻仍有 bind 在等」每一步都查；Q1、Q2、Q4、Q5、Q6 在靜止時查：待送達項目清空、計時器推進到不再
//!   產生新工作。到深度上限的節點以預設結果（開埠成功、回條成功、落盤成功、offer）推進到靜止後再查。
//! - 違反類別：Q 編號＋終態簽章，每類只保留第一條順序。
//!
//! 上限：每條順序最多 [`MAX_EXTERNAL`] 個外部事件、總長最多 [`MAX_DEPTH`] 步（不含起點的前置順序）。`SW_V053_CONV_DEPTH=4`
//! 再加一層，用來確認不再出現新的違反類別（數字見 `docs/session-convergence.md` 第 7.1 節）。
//!
//! ## 模型的結果限制（依 manager 實作）
//!
//! - 開埠結果 CloseBlocked 只在 manager 會回它的時候產生：開埠帶保管紀錄（W6、出生即接管）且紀錄已被取消，或 by_id 已
//!   登記為未確認關閉（`close_unconfirmed`）。一般開埠自己的紀錄被取消時在提交點回 Cancelled（`session_manager.rs` 的
//!   `open_bridge`）。
//! - 被拒絕的 clear、`session.attach`（回覆 `ok:false`）不是已生效的使用者操作，回覆後還原 Q5／Q6 的簿記。
//! - manager `clear()` 收到 `ok:true` 且 session 為 `DETACHED`（不是 `DEVICE_REBOUND_REQUIRED`）時再解析一次（F98，
//!   `MgrJob::ClearResolve`）。
//!
//! ## 沒有涵蓋的部分（actor 層）
//!
//! - 登入只有成功一種結果；登入失敗、reboot recovery、self-test、console、互動 lease、FLASHING 不在動作表內。
//! - 改綁（bind）只改綁到同一個 by_id；改綁到另一塊板屬 BC-34，由 `i420_*` 測試涵蓋。
//! - OD-63 佔位 attach、交接凍結（handoff freeze）、`ClaimByIdForRelease` 的非空認領不在起點或動作表內。
//! - 持有 bridge 時的 `session.recover`（含 `--force`）會先走 TX 作業（`StartOp`），測試台不執行命令作業，所以 recover 只在
//!   沒有 bridge 時列入動作。
//! - 一般開埠因 by_id 被別人持有（佔位退休交接中的 handle）而 CloseBlocked：由 manager 層的佔位退休起點與具名回歸
//!   `v053_attach_notice_absorbed_by_blocked_open_is_not_lost` 涵蓋。
//! - manager 的作業表、帳本的同步競爭由 manager 層涵蓋。
//!
//! ## 規則允許的停留（D1 iii）
//!
//! 關閉回條為 `handle_closed:false`（或保管紀錄關閉失敗）時，by_id 登記為未確認關閉，契約要求由人處理：此時 session 可以停在
//! `RECOVERING`、停止待決與欠重開可以保留、shutdown 可以不結束 actor。等待中的 RPC 仍須恰好回覆一次（Q2）；shutdown
//! （daemon 停止序的內部事件，不是用戶端 RPC）照既有契約 DR-4(b) 可以不回覆，回覆時不得是 ok:true。這項豁免只看
//! `close_unconfirmed`，列在回報的 SPEC-GAPS 由編排者確認。

#![cfg(feature = "test-fakes")]

mod common;
mod support;

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Receiver};
use support::*;
use sw_core::drain::StopId;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::{ControlEvent, CustodyClaimOutcome, DetachReason, OpenFailure};
use sw_core::session_core::{ConvergenceProbe, Effect, SessionRequest};
use sw_pal::traits::PalError;
use sw_proto::pyjson::{PyDict, PyValue};

type ReplyRx = Receiver<Result<PyDict, sw_proto::pycompat::PyErr>>;

const OLD: &str = REAL_PATH;
const NEW: &str = "/fake/tty-NEW";
const BIRTH_TOKEN: u64 = 77;
/// 每條順序的外部事件上限。
const MAX_EXTERNAL: usize = 3;
/// 每條順序的總步數上限（預設值）；`SW_V053_CONV_DEPTH` 可覆寫，用於確認「再加一層不再出現新的違反類別」。
const MAX_DEPTH: usize = 3;

/// 插樁時每個起點、每層固定取等距路徑；深度、起點與選中路徑的所有不變量檢查照舊。
fn frontier_indices(count: usize, instrumented: Option<&str>) -> Vec<usize> {
    const SAMPLES: usize = 32;
    if instrumented == Some("1") && count > SAMPLES {
        (0..SAMPLES).map(|i| i * (count - 1) / (SAMPLES - 1)).collect()
    } else {
        (0..count).collect()
    }
}

#[test]
fn coverage_frontier_sampling_is_opt_in_and_spans_the_layer() {
    for value in [None, Some(""), Some("0"), Some("true")] {
        assert_eq!(frontier_indices(101, value), (0..101).collect::<Vec<_>>());
    }
    for count in [0, 1, 16, 32] {
        assert_eq!(frontier_indices(count, Some("1")), (0..count).collect::<Vec<_>>());
    }
    let selected = frontier_indices(101, Some("1"));
    assert_eq!(selected.len(), 32);
    assert_eq!(selected.first(), Some(&0));
    assert_eq!(selected.last(), Some(&100));
    assert!(selected.windows(2).all(|pair| pair[0] < pair[1]));
}

fn max_depth() -> usize {
    static DEPTH: OnceLock<usize> = OnceLock::new();
    *DEPTH.get_or_init(|| {
        std::env::var("SW_V053_CONV_DEPTH")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(MAX_DEPTH)
    })
}

// ---------------------------------------------------------------------------
// 起點與動作
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Start {
    /// READY（持有 bridge）。
    Ready,
    /// ATTACHED（持有 bridge，登入未成功）。
    Attached,
    /// DETACHED、裝置在線（上一次開埠失敗）。
    DetachedOnline,
    /// DETACHED、裝置離線。
    DetachedOffline,
    /// RELEASED。
    Released,
    /// 熱插的一般 attach（ATTACHING、開埠在途）。
    Hotplug,
    /// DETACHED 上的 `session.attach`（開埠在途）。
    SessionAttach,
    /// DETACHED 上的 `device.attach`（開埠在途）。
    DeviceAttach,
    /// `device.attach` 已開埠、落盤中。
    AttachCommit,
    /// ATTACHED 上的 `session.recover --force` 之後的重開在途。
    Recover,
    /// READY 改指、舊 bridge 關閉後的重開在途（黏著重開）。
    StickyReopen,
    /// issue 300 的 NotFound 自動重試開埠在途。
    I300Retry,
    /// sticky 出生即接管（`ClaimCustody` 在途）。
    StickyBirth,
    /// W6 外部 attach（worker 開埠中，等 offer）。
    External,
}

/// 窮舉的起點：（起點、是否為 fallback session、前置順序）。前置順序把起點推到「中間時點」（例如退休的 bridge 仍在關閉、
/// 拔除的排空在途），不計入深度與外部事件上限；它的回覆與簿記照常檢查。
type StartPoint = (Start, bool, &'static [Act]);

const STARTS: &[StartPoint] = &[
    (Start::Ready, false, &[]),
    (Start::Attached, false, &[]),
    (Start::DetachedOnline, false, &[]),
    (Start::DetachedOffline, false, &[]),
    (Start::Released, false, &[]),
    (Start::Hotplug, false, &[]),
    (Start::SessionAttach, false, &[]),
    (Start::DeviceAttach, false, &[]),
    (Start::AttachCommit, false, &[]),
    (Start::Recover, false, &[]),
    (Start::StickyReopen, false, &[]),
    (Start::I300Retry, false, &[]),
    (Start::StickyBirth, false, &[]),
    (Start::External, true, &[]),
    (Start::Hotplug, true, &[]),
    (Start::Ready, true, &[]),
    // 中間時點：READY 一般拔除的排空在途（`StopOp::from_open == false`）。
    (Start::Ready, false, &[Act::Unplug]),
    // 中間時點：clear 收尾後等 manager 再解析（ATTACHING＋reattach_pending）。
    (Start::DetachedOnline, false, &[Act::Clear]),
    (Start::DetachedOnline, true, &[Act::Clear]),
    // 中間時點：開埠在途時拔除又插回，開埠成功後依 O2 退休、舊 handle 仍在關閉（retired_drains 不空、欠重開）。
    (
        Start::SessionAttach,
        false,
        &[Act::Replug, Act::Open(0, OpenRes::Ok)],
    ),
    (
        Start::SessionAttach,
        true,
        &[Act::Replug, Act::Manager(0), Act::Open(0, OpenRes::Ok)],
    ),
    // 中間時點：落盤失敗後退休的 bridge 仍在關閉、裝置在線、沒有欠重開。
    (Start::AttachCommit, false, &[Act::Commit(0, false)]),
    // 中間時點：bind 等退休 bridge 的回條（BindWait）。深度 4 才到得了的「等待期間拔插、改綁落盤失敗後插著卻不接」由此
    // 落在預設深度內。
    (
        Start::SessionAttach,
        false,
        &[Act::Replug, Act::Open(0, OpenRes::Ok), Act::Bind],
    ),
    // 中間時點：release 等退休 bridge 的回條、首次期限已過（release 已回 DRAIN_STALLED，停止仍待決）。深度 4 才到得了的
    // 「之後加入的 shutdown 在關閉未確認時永遠等不到回覆」由此落在預設深度內。
    (
        Start::SessionAttach,
        false,
        &[
            Act::Replug,
            Act::Open(0, OpenRes::Ok),
            Act::Release,
            Act::Expire,
        ],
    ),
    // 中間時點（final-bugs F1）：RELEASED 上的 `device.attach` 落盤失敗、退休 bridge 仍在關閉，bind 等到期限後停在
    // `RECOVERING`。之後的任何操作、拔插都不得留下「不是 RELEASED 卻帶著釋出欄位」的 session。
    (
        Start::Released,
        false,
        &[
            Act::DeviceAttach,
            Act::Open(0, OpenRes::Ok),
            Act::Commit(0, false),
            Act::Bind,
            Act::Expire,
        ],
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum OpenRes {
    Ok,
    Cancelled,
    NotFound,
    Other,
    CloseBlocked,
}

const OPEN_RESULTS: [OpenRes; 5] = [
    OpenRes::Ok,
    OpenRes::Cancelled,
    OpenRes::NotFound,
    OpenRes::Other,
    OpenRes::CloseBlocked,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Act {
    Unplug,
    Missing,
    PlugSame,
    PlugNew,
    /// 拔除後立即插回同路徑。
    Replug,
    /// 拔除後立即插回新路徑。
    ReplugNew,
    Retarget,
    Clear,
    Recover,
    RecoverForce,
    SessionAttach,
    DeviceAttach,
    Release,
    Shutdown,
    Bind,
    Expire,
    Open(u8, OpenRes),
    Drain(u8, bool),
    Commit(u8, bool),
    Manager(u8),
    W6(bool),
    CustodyClose(u8, bool),
    Login,
    /// 清單判定消失之後，同一次 `update_devices` 的 `DeviceDetached(Removed)`（見 [`Act::Missing`]）。
    MissingDetach,
}

impl Act {
    fn external(self) -> bool {
        !matches!(
            self,
            Act::Expire
                | Act::Open(..)
                | Act::Drain(..)
                | Act::Commit(..)
                | Act::Manager(..)
                | Act::W6(..)
                | Act::CustodyClose(..)
                | Act::Login
                | Act::MissingDetach
        )
    }

    /// 使用者操作：之後的開埠由它負責，不再算插回或改指的自動行為（Q5、Q6 的簿記重設）。
    fn user_attach(self) -> bool {
        matches!(
            self,
            Act::Recover | Act::RecoverForce | Act::SessionAttach | Act::DeviceAttach | Act::Bind
        )
    }
}

const EXTERNAL: [Act; 16] = [
    Act::Unplug,
    Act::Missing,
    Act::PlugSame,
    Act::PlugNew,
    Act::Replug,
    Act::ReplugNew,
    Act::Retarget,
    Act::Clear,
    Act::Recover,
    Act::RecoverForce,
    Act::SessionAttach,
    Act::DeviceAttach,
    Act::Release,
    Act::Shutdown,
    Act::Bind,
    Act::Expire,
];

// ---------------------------------------------------------------------------
// 測試台（manager、executor、帳本的替身）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct POpen {
    id: u32,
    path: String,
    /// 保管開埠（`ClaimCustody`）的 token。
    custody: Option<u64>,
    /// 停止已對保管紀錄寫入取消：開埠工作在提交點關閉。
    cancelled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MgrJob {
    /// actor 的 `Effect::Reattach`（clear 等收尾後的再解析）。
    Reattach,
    /// fallback session 插回時的 attach 作業（W6 再偵測）。
    Plug,
    /// bind 落盤後 manager 補送的 `DeviceOnline`。
    Online(u64),
    /// bind 收尾由 actor 交 manager 的再解析（`reattach_after_orphaned_bind`：等待者已由期限回覆，`real_path` 為空）。
    /// 與 `Online` 同屬 bind 這個使用者操作的後續 attach（Q5、Q6 簿記重設）。
    BindReattach,
    /// manager `clear()` 收到 `ok:true` 且 session 為 `DETACHED`（不是 `DEVICE_REBOUND_REQUIRED`）時的再解析
    /// （`SessionManager::clear` 的 F98 分支，`spawn_attach_with(by_id, false, ..)`）。屬同一次 clear，不重設 Q5 簿記。
    ClearResolve,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Ledger {
    /// 帳本持有 handle、尚無人取走。
    Held,
    /// `ClaimCustody` 的開埠工作已取走。
    Claimed,
    /// W6 worker 開埠中（尚無 handle）。
    W6Opening { cancelled: bool },
    /// 關閉中（`ClaimForStop` 之後）。
    Closing,
}

#[derive(Debug, PartialEq, Eq, Hash, Clone)]
struct Waiter {
    label: &'static str,
    replies: usize,
    /// 第一個回覆是 `ok:true`。
    ok: bool,
    /// 第一個回覆的 error_code 是 SESSION_RECOVERING（另一個停止待決而被拒絕）。
    recovering: bool,
}

/// Q6 的簿記：開埠在途、沒有 bridge 時的改指。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ReboundGuard {
    /// 改指時在途的一般開埠（成功即算已交接，之後依 READY 改指重開）。
    pre_opens: Vec<u32>,
    handed_over: bool,
    /// 改指之後送出的開埠數。
    opens_after: usize,
}

struct Sim {
    h: CoreHarness,
    fallback: bool,
    online: Option<String>,
    opens: Vec<POpen>,
    next_open: u32,
    drains: Vec<(u64, StopId)>,
    mgr: Vec<MgrJob>,
    ledger: BTreeMap<u64, Ledger>,
    /// 等關閉終態的保管紀錄。
    closes: Vec<u64>,
    next_token: u64,
    live: usize,
    max_live: usize,
    waiters: Vec<(Waiter, ReplyRx)>,
    bind_gen: u64,
    /// 所有送出的開埠路徑（含起點之後）。
    opened: Vec<String>,
    /// Q5：最後一次插回或 clear 時的開埠數與失敗數（`None`＝沒有義務）。
    owe: Option<(usize, usize)>,
    /// clear 時在途、開往目前路徑的一般開埠（`POpen::id`）。它失敗時，clear 之後的那一次開埠就是它（Python `clear_session`
    /// 無 bridge 時 `_spawn_attach` 以在途作業去重，作業失敗即停在 DETACHED；既有斷言
    /// `gpx_pending_open_clear_resets_reprobe`），不再要求另開。
    clear_open: Option<u32>,
    /// `Act::Missing` 送出的 `DeviceMissing` 之後，同一次掃描的 `DeviceDetached(Removed)` 尚未送達。
    missing_detach: bool,
    /// bind 時在途一般開埠的帳本 token（`register_plain_open` 登記的 `Opening`）→ `POpen::id`。
    plain_tokens: BTreeMap<u64, u32>,
    open_failures: usize,
    guard: Option<ReboundGuard>,
    shutdown: bool,
    expires: usize,
    violations: Vec<(String, String)>,
}

/// 解析一次的 shell profile（重播時不重複解析 YAML）。
fn shell_profile() -> sw_proto::config_types::SessionProfile {
    static SHELL: OnceLock<sw_proto::config_types::SessionProfile> = OnceLock::new();
    SHELL
        .get_or_init(|| profile_from_yaml(SHELL_PROFILE))
        .clone()
}

impl Sim {
    fn new(start: Start, fallback: bool) -> Sim {
        let mut sim = Sim {
            h: CoreHarness::new_with_profile(shell_profile()),
            fallback: false,
            online: Some(OLD.into()),
            opens: Vec::new(),
            next_open: 0,
            drains: Vec::new(),
            mgr: Vec::new(),
            ledger: BTreeMap::new(),
            closes: Vec::new(),
            next_token: 1000,
            live: 0,
            max_live: 0,
            waiters: Vec::new(),
            bind_gen: 0,
            opened: Vec::new(),
            owe: None,
            clear_open: None,
            missing_detach: false,
            plain_tokens: BTreeMap::new(),
            open_failures: 0,
            guard: None,
            shutdown: false,
            expires: 0,
            violations: Vec::new(),
        };
        sim.h.defer_state_commits();
        match start {
            Start::Ready => sim.to_bridge(true),
            Start::Attached => sim.to_bridge(false),
            Start::DetachedOnline | Start::DetachedOffline => {
                sim.plug_event(OLD);
                sim.settle_open(0, OpenRes::Other);
                if start == Start::DetachedOffline {
                    sim.unplug();
                }
            }
            Start::Released => {
                sim.to_bridge(true);
                sim.request("release", release());
                sim.drive_defaults();
            }
            Start::Hotplug => sim.plug_event(OLD),
            Start::SessionAttach | Start::DeviceAttach | Start::AttachCommit => {
                sim.plug_event(OLD);
                sim.settle_open(0, OpenRes::Other);
                let req = if start == Start::SessionAttach {
                    SessionRequest::SessionAttach
                } else {
                    SessionRequest::DeviceAttach { force: false }
                };
                sim.request("attach", req);
                if start == Start::AttachCommit {
                    sim.settle_open(0, OpenRes::Ok);
                }
            }
            Start::Recover => {
                sim.to_bridge(false);
                sim.request("recover", recover(true));
                while !sim.drains.is_empty() {
                    sim.drain(0, true);
                }
                sim.drive_mgr();
            }
            Start::StickyReopen => {
                sim.to_bridge(true);
                sim.retarget();
                while !sim.drains.is_empty() {
                    sim.drain(0, true);
                }
                sim.guard = None;
            }
            Start::I300Retry => {
                sim.to_bridge(true);
                let epoch = sim.h.epoch();
                sim.feed(ControlEvent::UartIoError {
                    epoch,
                    reason: "SERIAL_READ:5".into(),
                });
                while !sim.drains.is_empty() {
                    sim.drain(0, true);
                }
                sim.settle_open(0, OpenRes::NotFound);
                sim.step(Act::Expire);
                sim.expires = 0;
            }
            Start::StickyBirth => {
                sim.h.core.init_external_attach(BIRTH_TOKEN, OLD);
                sim.ledger.insert(BIRTH_TOKEN, Ledger::Held);
                sim.live = 1;
                sim.max_live = 1;
                let effects = sim.h.core.take_startup_effects();
                sim.follow(effects);
            }
            Start::External => {
                sim.to_bridge(false);
                sim.unplug();
                sim.drive_defaults();
                sim.fallback = true;
                sim.plug_event(OLD);
                sim.manager(0);
            }
        }
        // 起點用 yaml-target 的方式取得；之後 manager 依 session 的 profile_source 回應。
        sim.fallback = fallback;
        assert!(
            sim.violations.is_empty(),
            "起點 {start:?} 本身違反：{:?}",
            sim.violations
        );
        assert!(
            sim.waiters.iter().all(|(w, _)| w.replies <= 1),
            "起點 {start:?}：重複回覆"
        );
        // 起點本身不計入簿記：之後的事件才算。
        sim.opened.clear();
        sim.open_failures = 0;
        sim.owe = None;
        sim.guard = None;
        sim
    }

    /// 插上並取得 bridge（`ready`＝登入成功）。
    fn to_bridge(&mut self, ready: bool) {
        self.plug_event(OLD);
        self.settle_open(0, OpenRes::Ok);
        let (epoch, fsm_gen) = (self.h.epoch(), self.h.core.generations().fsm_gen);
        let result = if ready {
            LoginOutcome::Ready
        } else {
            LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into())
        };
        self.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen,
            result,
            after_rx_seq: None,
        });
    }

    fn probe(&self) -> ConvergenceProbe {
        self.h.core.convergence_probe()
    }

    fn feed(&mut self, event: ControlEvent) {
        let effects = self.h.feed(event);
        self.follow(effects);
    }

    fn request(&mut self, label: &'static str, req: SessionRequest) {
        let (tx, rx) = bounded(4);
        self.waiters.push((
            Waiter {
                label,
                replies: 0,
                ok: false,
                recovering: false,
            },
            rx,
        ));
        let effects = self.h.feed(ControlEvent::Request { req, reply: tx });
        self.follow(effects);
    }

    /// Q5 簿記重設（clear 時在途的開埠一併忘記）。
    fn set_owe(&mut self, owe: Option<(usize, usize)>) {
        self.owe = owe;
        self.clear_open = None;
    }

    fn note_open(&mut self, path: String, custody: Option<u64>) {
        self.next_open += 1;
        if let Some(guard) = self.guard.as_mut() {
            guard.opens_after += 1;
        }
        self.opened.push(path.clone());
        self.opens.push(POpen {
            id: self.next_open,
            path,
            custody,
            cancelled: false,
        });
    }

    fn add_live(&mut self, what: &str) {
        self.live += 1;
        if self.live > self.max_live {
            self.max_live = self.live;
        }
        if self.live > 1 {
            self.violate("Q3:同時兩個 handle", what.to_string());
        }
    }

    fn violate(&mut self, class: &str, detail: String) {
        self.violations.push((class.to_string(), detail));
    }

    fn follow(&mut self, effects: Vec<Effect>) {
        let mut queue: VecDeque<Effect> = effects.into();
        while let Some(effect) = queue.pop_front() {
            if TRACE.load(std::sync::atomic::Ordering::Relaxed) {
                let text = match &effect {
                    Effect::OpenBridge { dev, .. } => format!("OpenBridge {}", dev.0),
                    Effect::ClaimCustody { token, .. } => format!("ClaimCustody {token}"),
                    Effect::ClaimForStop { token, .. } => format!("ClaimForStop {token}"),
                    Effect::Reattach { real_path, .. } => format!("Reattach {real_path:?}"),
                    Effect::Persist { commit_id, .. } => format!("Persist {commit_id}"),
                    Effect::BeginDrain { epoch, .. } => format!("BeginDrain {epoch}"),
                    Effect::Reply(_, Ok(reply)) => format!(
                        "Reply ok={:?} error_code={:?}",
                        reply.get("ok"),
                        reply.get("error_code")
                    ),
                    Effect::Reply(_, Err(error)) => format!("Reply Err {}", error.message),
                    Effect::Schedule { .. } => "Schedule".to_string(),
                    _ => "other".to_string(),
                };
                eprintln!("    EFFECT {text}");
            }
            match effect {
                Effect::OpenBridge { dev, .. } => {
                    self.note_open(dev.0.clone(), None);
                    self.add_live(&format!("OpenBridge {}", dev.0));
                }
                Effect::ClaimCustody { token, dev, .. } => {
                    match self.ledger.get(&token).copied() {
                        Some(Ledger::Held) => {
                            self.ledger.insert(token, Ledger::Claimed);
                        }
                        other => self.violate(
                            "Q3:認領不存在的保管紀錄",
                            format!("ClaimCustody {token} 帳本 {other:?}"),
                        ),
                    }
                    self.note_open(dev.0, Some(token));
                }
                Effect::Reattach { real_path, .. } if real_path.is_empty() => {
                    self.mgr.push(MgrJob::BindReattach)
                }
                Effect::Reattach { .. } => self.mgr.push(MgrJob::Reattach),
                Effect::ClaimForStop { token, .. } => {
                    let outcome = match self.ledger.get(&token).copied() {
                        Some(Ledger::Held) => {
                            self.ledger.insert(token, Ledger::Closing);
                            self.closes.push(token);
                            CustodyClaimOutcome::Closing
                        }
                        Some(Ledger::Claimed) => {
                            for open in &mut self.opens {
                                if open.custody == Some(token) {
                                    open.cancelled = true;
                                }
                            }
                            CustodyClaimOutcome::Cancelled
                        }
                        Some(Ledger::W6Opening { .. }) => {
                            self.ledger
                                .insert(token, Ledger::W6Opening { cancelled: true });
                            CustodyClaimOutcome::Cancelled
                        }
                        Some(Ledger::Closing) => CustodyClaimOutcome::Closing,
                        None => match self.plain_tokens.get(&token).copied() {
                            Some(id) => {
                                for open in &mut self.opens {
                                    if open.id == id {
                                        open.cancelled = true;
                                    }
                                }
                                CustodyClaimOutcome::Cancelled
                            }
                            None => CustodyClaimOutcome::Gone,
                        },
                    };
                    queue.extend(self.h.feed(ControlEvent::CustodyClaimed { token, outcome }));
                }
                Effect::BeginDrain { stop_id, epoch } => self.drains.push((epoch, stop_id)),
                Effect::PublishBinding { bind_gen, .. } => self.bind_gen = bind_gen,
                _ => {}
            }
        }
        self.count_replies();
    }

    /// 收下所有已送達的回覆並計數；bind 第一次成功回覆後由 manager 補送裝置在線（`bind_session` 回覆後 `_spawn_attach`）。
    fn count_replies(&mut self) {
        let mut dup = Vec::new();
        let mut online_jobs = 0;
        let mut clear_jobs = 0;
        for (waiter, rx) in &mut self.waiters {
            for reply in rx.try_iter() {
                waiter.replies += 1;
                if waiter.replies == 1 {
                    waiter.recovering = reply.as_ref().is_ok_and(|r| {
                        r.get("error_code") == Some(&PyValue::Str("SESSION_RECOVERING".into()))
                    });
                    let clear_resolve = waiter.label == "clear"
                        && reply.as_ref().is_ok_and(|r| {
                            r.get("ok") == Some(&PyValue::Bool(true))
                                && match r.get("session") {
                                    Some(PyValue::Dict(session)) => {
                                        session.get("state")
                                            == Some(&PyValue::Str("DETACHED".into()))
                                            && session.get("last_error")
                                                != Some(&PyValue::Str(
                                                    "DEVICE_REBOUND_REQUIRED".into(),
                                                ))
                                    }
                                    _ => false,
                                }
                        });
                    if clear_resolve {
                        clear_jobs += 1;
                    }
                    waiter.ok = reply.is_ok_and(|r| r.get("ok") == Some(&PyValue::Bool(true)));
                    if waiter.label == "bind" && waiter.ok {
                        online_jobs += 1;
                    }
                }
            }
            if waiter.replies > 1 {
                dup.push(waiter.label);
            }
        }
        for label in dup {
            self.violate("Q2:重複回覆", label.to_string());
        }
        if self.online.is_some() {
            for _ in 0..online_jobs {
                self.mgr.push(MgrJob::Online(self.bind_gen));
            }
            for _ in 0..clear_jobs {
                self.mgr.push(MgrJob::ClearResolve);
            }
        }
    }

    /// 以獨立的假裝置建立 bridge（同一路徑先後開兩次時，假裝置的獨占檢查不得取代 Q3 的計數）。
    fn bridge_for(&mut self, path: &str) -> sw_core::mailbox::OpenedBridge {
        self.next_open += 1;
        let mut opened = self.h.opened_bridge(&format!("{path}#{}", self.next_open));
        opened.real_path = path.to_string();
        opened
    }

    // ---- 外部事件 ----

    fn plug_event(&mut self, path: &str) {
        self.online = Some(path.into());
        if self.fallback {
            self.mgr.push(MgrJob::Plug);
        } else {
            self.feed(ControlEvent::DeviceAttached {
                by_id: DEVICE_BY_ID.into(),
                real_path: path.into(),
            });
        }
    }

    fn unplug(&mut self) {
        self.online = None;
        self.feed(ControlEvent::DeviceMissing);
        self.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Removed,
        });
    }

    fn retarget(&mut self) {
        let p = self.probe();
        let to = if self.online.as_deref() == Some(NEW) {
            OLD
        } else {
            NEW
        };
        self.guard = (!p.bridge && p.open_in_flight).then(|| ReboundGuard {
            pre_opens: self
                .opens
                .iter()
                .filter(|open| open.custody.is_none())
                .map(|open| open.id)
                .collect(),
            handed_over: p.pending_commit_attach,
            opens_after: 0,
        });
        self.online = Some(to.into());
        // 改指在 manager 取消同一 by_id 的 attach 作業（`op.cancel()`，不是裝置消失，不重起）：還沒執行的插回與再解析
        // 不會再送出；改指本身的通知由下方的 `DeviceAttached` 代表。
        self.mgr.retain(|job| matches!(job, MgrJob::Online(_)));
        // 外部 attach 的作業在途時，manager 以 `ReboundInterrupted` 說明這次改指打斷了它。
        let reason = if p.external_attach {
            DetachReason::ReboundInterrupted
        } else {
            DetachReason::Rebound
        };
        self.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason,
        });
        // 改指在 manager 是同一次 update_devices：fallback 也直接送 DeviceAttached（`spawn_attach` 對已綁定、不需再偵測的
        // session 送通知；需再偵測者由 W6 接手，取消規則相同）。
        self.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: to.into(),
        });
    }

    // ---- 待送達項目 ----

    fn settle_open(&mut self, index: usize, result: OpenRes) {
        let open = self.opens.remove(index);
        let plain_token = self
            .plain_tokens
            .iter()
            .find(|(_, id)| **id == open.id)
            .map(|(token, _)| *token);
        if let Some(token) = plain_token {
            self.plain_tokens.remove(&token);
        }
        // 帳本有取消的一般開埠在提交點關閉，不會成功（`open_bridge_with`）。
        let result = if plain_token.is_some() && open.cancelled && result == OpenRes::Ok {
            OpenRes::Cancelled
        } else {
            result
        };
        if self.clear_open == Some(open.id) {
            self.clear_open = None;
            if matches!(result, OpenRes::NotFound | OpenRes::Other) {
                self.owe = None;
            }
        }
        if let Some(token) = plain_token {
            if result != OpenRes::Ok {
                // 交給 actor 的紀錄：開埠工作結束時先回報紀錄終態（沒有 handle 或已關閉），再回報開埠終態。
                self.feed(ControlEvent::CustodyTerminal {
                    token,
                    closed: true,
                    error: None,
                });
            }
        }
        if let Some(guard) = self.guard.as_mut() {
            if result == OpenRes::Ok && guard.pre_opens.contains(&open.id) {
                guard.handed_over = true;
            }
        }
        if let Some(token) = open.custody {
            let result = if open.cancelled && result == OpenRes::Ok {
                OpenRes::Cancelled
            } else {
                result
            };
            match result {
                OpenRes::Ok => {
                    self.ledger.remove(&token);
                    let opened = self.bridge_for(&open.path);
                    self.feed(ControlEvent::BridgeOpened {
                        epoch_hint: 0,
                        result: Ok(opened),
                    });
                }
                _ => {
                    // 開埠工作在提交點關閉認領來的 handle，回報紀錄終態再回報開埠終態。
                    self.ledger.remove(&token);
                    self.live = self.live.saturating_sub(1);
                    self.open_failures += 1;
                    self.feed(ControlEvent::CustodyTerminal {
                        token,
                        closed: true,
                        error: None,
                    });
                    let failure = if result == OpenRes::CloseBlocked {
                        OpenFailure::CloseBlocked
                    } else {
                        OpenFailure::Cancelled
                    };
                    self.feed(ControlEvent::BridgeOpened {
                        epoch_hint: 0,
                        result: Err(failure),
                    });
                }
            }
            return;
        }
        let failure = match result {
            OpenRes::Ok => {
                let opened = self.bridge_for(&open.path);
                self.feed(ControlEvent::BridgeOpened {
                    epoch_hint: 0,
                    result: Ok(opened),
                });
                return;
            }
            OpenRes::Cancelled => OpenFailure::Cancelled,
            OpenRes::NotFound => OpenFailure::NotFound,
            OpenRes::Other => OpenFailure::Other(PalError::io(5, "open failed")),
            OpenRes::CloseBlocked => OpenFailure::CloseBlocked,
        };
        self.live = self.live.saturating_sub(1);
        self.open_failures += 1;
        self.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(failure),
        });
    }

    /// manager 端的取消（拔除、改指、release、shutdown、bind）：在途的一般開埠之後可能回報取消。
    fn cancel_plain_opens(&mut self) {
        for open in &mut self.opens {
            if open.custody.is_none() {
                open.cancelled = true;
            }
        }
    }

    fn drain(&mut self, index: usize, closed: bool) {
        let (epoch, stop_id) = self.drains.remove(index);
        if closed {
            self.live = self.live.saturating_sub(1);
        }
        let effects = self.h.receipt(epoch, stop_id).handle_closed(closed).feed();
        self.follow(effects);
    }

    fn commit(&mut self, index: usize, ok: bool) {
        let id = self.h.pending_state_commit_ids()[index];
        let effects = if ok {
            self.h.complete_state_commit(id)
        } else {
            self.h
                .fail_state_commit(id, PalError::io(28, "No space left on device"))
        };
        self.follow(effects);
    }

    /// manager 的 attach 作業（`spawn_attach_with` → `reattach_existing`）：fallback session 在 DETACHED（或 clear 收尾的
    /// ATTACHING）時以 W6 再偵測，其餘送 `DeviceAttached`。
    fn manager(&mut self, index: usize) {
        let job = self.mgr.remove(index);
        let Some(path) = self.online.clone() else {
            return;
        };
        if let MgrJob::Online(bind_gen) = job {
            // bind 的後續 attach 屬使用者操作（Q5、Q6 簿記重設）。
            self.set_owe(None);
            self.guard = None;
            self.request(
                "device_online",
                SessionRequest::DeviceOnline {
                    by_id: DEVICE_BY_ID.into(),
                    real_path: path,
                    bind_gen,
                },
            );
            return;
        }
        if job == MgrJob::BindReattach {
            // bind 的後續 attach 屬使用者操作（Q5、Q6 簿記重設）；之後同 `Reattach`。
            self.set_owe(None);
            self.guard = None;
        }
        let state = self.probe().state;
        let w6 = self.fallback
            && (state == "Detached" || (job == MgrJob::Reattach && state == "Attaching"));
        if !w6 {
            if state != "Released" {
                self.feed(ControlEvent::DeviceAttached {
                    by_id: DEVICE_BY_ID.into(),
                    real_path: path,
                });
            }
            return;
        }
        self.next_token += 1;
        let token = self.next_token;
        let (tx, rx) = bounded(4);
        let effects = self.h.feed(ControlEvent::Request {
            req: SessionRequest::BeginExternalAttach {
                token,
                by_id: DEVICE_BY_ID.into(),
                real_path: path,
            },
            reply: tx,
        });
        self.follow(effects);
        let accepted = rx
            .try_recv()
            .ok()
            .and_then(Result::ok)
            .is_some_and(|reply| reply.get("ok") == Some(&PyValue::Bool(true)));
        if accepted {
            self.ledger
                .insert(token, Ledger::W6Opening { cancelled: false });
        }
    }

    fn w6_token(&self) -> Option<(u64, bool)> {
        self.ledger.iter().find_map(|(token, phase)| match phase {
            Ledger::W6Opening { cancelled } => Some((*token, *cancelled)),
            _ => None,
        })
    }

    /// W6 worker 的結果：`offer`＝開埠成功並存回帳本送 offer；否則開埠失敗（NoHandle 結算，作業仍有效時補送
    /// `DeviceAttached`，設計 5.3）。已被停止取消者一律中止。
    fn w6(&mut self, offer: bool) {
        let Some((token, cancelled)) = self.w6_token() else {
            return;
        };
        if offer && !cancelled {
            self.ledger.insert(token, Ledger::Held);
            self.add_live("W6 開埠");
            self.feed(ControlEvent::CustodyOffer { token });
            return;
        }
        self.ledger.remove(&token);
        self.open_failures += 1;
        self.feed(ControlEvent::CustodyTerminal {
            token,
            closed: true,
            error: None,
        });
        if !cancelled {
            if let Some(path) = self.online.clone() {
                self.feed(ControlEvent::DeviceAttached {
                    by_id: DEVICE_BY_ID.into(),
                    real_path: path,
                });
            }
        }
    }

    fn custody_close(&mut self, index: usize, closed: bool) {
        let token = self.closes.remove(index);
        self.ledger.remove(&token);
        if closed {
            self.live = self.live.saturating_sub(1);
        }
        self.feed(ControlEvent::CustodyTerminal {
            token,
            closed,
            error: (!closed).then(|| "close failed".to_string()),
        });
    }

    fn login(&mut self) {
        let Some(epoch) = self.h.core.generations().conn_epoch else {
            return;
        };
        let fsm_gen = self.h.core.generations().fsm_gen;
        self.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen,
            result: LoginOutcome::Ready,
            after_rx_seq: None,
        });
    }

    fn drive_mgr(&mut self) {
        while let Some(index) = (0..self.mgr.len()).find(|&index| self.mgr_runnable(index)) {
            self.manager(index);
        }
    }

    /// manager 的 attach 作業同一 by_id 只有一個（作業表）：W6 作業在途時，之後的插回與再解析由該作業結束後的重起接手
    /// （`finish_worker_op_and_respawn`），不會與它並行。bind 的 `DeviceOnline` 由 RPC 執行緒送出，不受限。
    fn mgr_runnable(&self, index: usize) -> bool {
        matches!(self.mgr[index], MgrJob::Online(_)) || self.w6_token().is_none()
    }

    // ---- 動作 ----

    fn enabled(&self, externals_used: usize) -> Vec<Act> {
        let mut acts = Vec::new();
        let close_unconfirmed = self.probe().close_unconfirmed;
        for (index, open) in self.opens.iter().enumerate() {
            // 取消（Cancelled）只在 manager 或停止已寫入取消之後才可能；保管開埠沒有 NotFound／其他失敗（handle 已在帳本）。
            // CloseBlocked：保管開埠在認領被取消的紀錄時；一般開埠只在 by_id 的關閉未確認時（`OpenCtx::open_bridge` 登記
            // 失敗或 `unconfirmed_closes` 命中才回 CloseBlocked，`crates/sw-core/src/session_manager.rs` 的 open_bridge；
            // 自己的紀錄被寫入取消時在提交點回 Cancelled）。
            for result in OPEN_RESULTS {
                let possible = match result {
                    OpenRes::Ok => true,
                    OpenRes::Cancelled => open.cancelled,
                    OpenRes::CloseBlocked if open.custody.is_some() => open.cancelled,
                    OpenRes::CloseBlocked => close_unconfirmed,
                    OpenRes::NotFound | OpenRes::Other => open.custody.is_none(),
                };
                if possible {
                    acts.push(Act::Open(index as u8, result));
                }
            }
        }
        for index in 0..self.drains.len() {
            acts.push(Act::Drain(index as u8, true));
            acts.push(Act::Drain(index as u8, false));
        }
        for index in 0..self.h.pending_state_commit_ids().len() {
            acts.push(Act::Commit(index as u8, true));
            acts.push(Act::Commit(index as u8, false));
        }
        for index in 0..self.mgr.len() {
            if self.mgr_runnable(index) {
                acts.push(Act::Manager(index as u8));
            }
        }
        if self.w6_token().is_some() {
            acts.push(Act::W6(true));
            acts.push(Act::W6(false));
        }
        for index in 0..self.closes.len() {
            acts.push(Act::CustodyClose(index as u8, true));
            acts.push(Act::CustodyClose(index as u8, false));
        }
        if self.probe().login_run {
            acts.push(Act::Login);
        }
        if self.missing_detach {
            acts.push(Act::MissingDetach);
        }
        if self.shutdown {
            if self.expires < 2 {
                acts.push(Act::Expire);
            }
            return acts;
        }
        let bridge = self.probe().bridge;
        for act in EXTERNAL {
            let device_event = matches!(
                act,
                Act::Unplug
                    | Act::Missing
                    | Act::Retarget
                    | Act::Replug
                    | Act::ReplugNew
                    | Act::PlugSame
                    | Act::PlugNew
            );
            let ok = match act {
                _ if device_event && self.missing_detach => false,
                Act::Unplug | Act::Missing | Act::Retarget | Act::Replug | Act::ReplugNew => {
                    self.online.is_some()
                }
                Act::PlugSame | Act::PlugNew => self.online.is_none(),
                // 持有 bridge 時 recover 走 TX 作業（`StartOp`），測試台不執行命令作業（見「沒有涵蓋的部分」）。
                Act::Recover | Act::RecoverForce => !bridge,
                Act::Expire => self.expires < 2,
                _ => true,
            };
            if ok && (act == Act::Expire || externals_used < MAX_EXTERNAL) {
                acts.push(act);
            }
        }
        acts
    }

    fn step(&mut self, act: Act) {
        self.step_traced(act);
        if TRACE.load(std::sync::atomic::Ordering::Relaxed) {
            let p = self.probe();
            eprintln!(
                "  TRACE {act:?} → {} | opens={:?} drains={} mgr={:?} ledger={:?} online={:?} owe={:?} guard={:?}",
                signature(&p),
                self.opens,
                self.drains.len(),
                self.mgr,
                self.ledger,
                self.online,
                self.owe,
                self.guard
            );
        }
    }

    fn step_traced(&mut self, act: Act) {
        // 被立即拒絕的 clear／attach（例如停止中回 SESSION_RECOVERING）什麼都沒做：Q5、Q6 的簿記照舊。release 只在因另一個
        // 停止待決而回 SESSION_RECOVERING 時算被拒絕（DRAIN_STALLED 的 release 已生效）。
        let saved = (act.user_attach() || act == Act::Clear || act == Act::Release).then(|| {
            (
                self.owe,
                self.clear_open,
                self.guard.clone(),
                self.waiters.len(),
            )
        });
        self.step_inner(act);
        // 設計不變式 2（Q2）：等待者一定掛在在途工作上。阻擋 bind 的在途工作都結算了還在等，就是沒有人喚醒它，只能等到逾時。
        let p = self.probe();
        if p.bind_waits > 0
            && p.retired_drains == 0
            && !p.external_attach
            && !p.open_in_flight
            && !p.pending_commit_attach
            && p.pending_bind_commit.is_none()
        {
            self.violate("Q2:沒有在途工作卻仍有 bind 在等", format!("{act:?}"));
        }
        if let Some((owe, clear_open, guard, before)) = saved {
            let rejected = self.waiters.get(before).is_some_and(|(waiter, _)| {
                waiter.replies > 0
                    && if act == Act::Release {
                        waiter.recovering
                    } else {
                        !waiter.ok
                    }
            });
            if rejected {
                self.owe = owe;
                self.clear_open = clear_open;
                self.guard = guard;
            }
        }
    }

    fn step_inner(&mut self, act: Act) {
        if act.user_attach() {
            self.set_owe(None);
            self.guard = None;
        }
        match act {
            Act::Unplug => {
                self.set_owe(None);
                self.guard = None;
                self.cancel_plain_opens();
                self.unplug();
            }
            Act::Missing => {
                // manager 在同一次 `update_devices` 先送 `DeviceMissing`、再以 `detach_by_id` 送 `DeviceDetached(Removed)`
                // （`session_manager.rs` 的 `missing`／`removed` 由同一份快照算出）：兩者之間只會插入 actor 信箱裡已排隊的
                // 項目，不會有下一次掃描的插回。取消在途開埠的是 `detach_by_id`（見 `MissingDetach`）。
                self.set_owe(None);
                self.guard = None;
                self.online = None;
                self.missing_detach = true;
                self.feed(ControlEvent::DeviceMissing);
            }
            Act::MissingDetach => {
                self.missing_detach = false;
                self.cancel_plain_opens();
                self.feed(ControlEvent::DeviceDetached {
                    by_id: DEVICE_BY_ID.into(),
                    reason: DetachReason::Removed,
                });
            }
            Act::PlugSame | Act::PlugNew => {
                self.guard = None;
                self.set_owe(Some((self.opened.len(), self.open_failures)));
                self.plug_event(if act == Act::PlugSame { OLD } else { NEW });
            }
            Act::Replug | Act::ReplugNew => {
                let back = if act == Act::ReplugNew {
                    if self.online.as_deref() == Some(NEW) {
                        OLD
                    } else {
                        NEW
                    }
                } else {
                    self.online
                        .clone()
                        .map_or(OLD, |path| if path == NEW { NEW } else { OLD })
                };
                self.guard = None;
                self.cancel_plain_opens();
                self.unplug();
                self.set_owe(Some((self.opened.len(), self.open_failures)));
                self.plug_event(back);
            }
            Act::Retarget => {
                self.set_owe(None);
                self.cancel_plain_opens();
                self.retarget();
            }
            Act::Clear => {
                self.guard = None;
                self.set_owe(
                    self.online
                        .is_some()
                        .then_some((self.opened.len(), self.open_failures)),
                );
                self.clear_open = self
                    .opens
                    .iter()
                    .rev()
                    .find(|open| {
                        open.custody.is_none()
                            && !open.cancelled
                            && Some(&open.path) == self.online.as_ref()
                    })
                    .map(|open| open.id);
                self.request("clear", SessionRequest::Clear);
            }
            Act::Recover => self.request("recover", recover(false)),
            Act::RecoverForce => self.request("recover_force", recover(true)),
            Act::SessionAttach => self.request("session_attach", SessionRequest::SessionAttach),
            Act::DeviceAttach => self.request(
                "device_attach",
                SessionRequest::DeviceAttach { force: false },
            ),
            Act::Release => {
                self.set_owe(None);
                self.guard = None;
                // manager 只在 actor 發出 `ClaimByIdForRelease`（沒有停止待決）時取消帳本上的開埠；停止待決時 release 併入
                // 或被拒絕，在途的開埠不受影響（`session_core.rs` 的 `release_request_with_ack`、`session_manager.rs` 的
                // `route_after_release_settle`）。
                let p = self.probe();
                if p.stop.is_none() && p.pending_open_stop.is_none() {
                    self.cancel_plain_opens();
                }
                self.request("release", release());
            }
            Act::Shutdown => {
                self.shutdown = true;
                self.cancel_plain_opens();
                let (tx, rx) = bounded(4);
                self.waiters.push((
                    Waiter {
                        label: "shutdown",
                        replies: 0,
                        ok: false,
                        recovering: false,
                    },
                    rx,
                ));
                let effects = self.h.feed(ControlEvent::Shutdown { reply: tx });
                self.follow(effects);
            }
            Act::Bind => {
                // manager `bind` 把舊 by_id 尚未交給 actor 的 `Opening` 紀錄 token 交給 actor（`custody.pending_for`），actor 以
                // `ClaimForStop(Bind)` 寫入取消；開埠工作在提交點看到取消即關閉（`open_bridge_with` 的 `close_or_fail`）。
                let opening = self
                    .opens
                    .iter()
                    .find(|open| open.custody.is_none() && !open.cancelled)
                    .map(|open| open.id);
                let opening_token = opening.map(|id| {
                    self.next_token += 1;
                    self.plain_tokens.insert(self.next_token, id);
                    self.next_token
                });
                let (ack, _ack_rx) = bounded(4);
                self.request(
                    "bind",
                    SessionRequest::BindWithAck {
                        by_id: DEVICE_BY_ID.into(),
                        ack,
                        opening_token,
                    },
                );
            }
            Act::Expire => {
                self.expires += 1;
                let effects = self.h.advance(Duration::from_secs(4));
                self.follow(effects);
            }
            Act::Open(index, result) => self.settle_open(index as usize, result),
            Act::Drain(index, closed) => self.drain(index as usize, closed),
            Act::Commit(index, ok) => self.commit(index as usize, ok),
            Act::Manager(index) => self.manager(index as usize),
            Act::W6(offer) => self.w6(offer),
            Act::CustodyClose(index, closed) => self.custody_close(index as usize, closed),
            Act::Login => self.login(),
        }
    }

    fn pending(&self) -> bool {
        !self.opens.is_empty()
            || !self.drains.is_empty()
            || !self.h.pending_state_commit_ids().is_empty()
            || !self.mgr.is_empty()
            || self.w6_token().is_some()
            || !self.closes.is_empty()
            || self.probe().login_run
            || self.missing_detach
    }

    /// 以預設結果推進到靜止；回傳是否在步數上限內靜止。
    fn drive_defaults(&mut self) -> bool {
        let mut idle = 0;
        for _ in 0..60 {
            let act = if self.missing_detach {
                Act::MissingDetach
            } else if !self.opens.is_empty() {
                Act::Open(0, OpenRes::Ok)
            } else if !self.drains.is_empty() {
                Act::Drain(0, true)
            } else if !self.h.pending_state_commit_ids().is_empty() {
                Act::Commit(0, true)
            } else if let Some(index) = (0..self.mgr.len()).find(|&index| self.mgr_runnable(index))
            {
                Act::Manager(index as u8)
            } else if self.w6_token().is_some() {
                Act::W6(true)
            } else if !self.closes.is_empty() {
                Act::CustodyClose(0, true)
            } else if self.probe().login_run {
                Act::Login
            } else {
                // 計時器推進到不再產生新工作為止（三次 4 秒：停止期限、issue 300、recover 的 5 秒期限都會到）。
                if idle >= 3 {
                    return true;
                }
                idle += 1;
                let effects = self.h.advance(Duration::from_secs(4));
                self.follow(effects);
                continue;
            };
            idle = 0;
            self.step(act);
        }
        false
    }

    /// 靜止時的 Q1、Q2、Q4、Q5、Q6。
    fn check_quiescent(&mut self) {
        let p = self.probe();
        let sig = signature(&p);
        for (waiter, _) in &self.waiters {
            // `ControlEvent::Shutdown` 是 daemon 停止序的內部事件、不是用戶端 RPC：關閉未確認（D1 iii）時停止不會完成，
            // 既有契約規定不回覆（`drain_release.rs` 的 DR-4(b)），manager 停止序以期限判為未排空
            // （`SessionManager::shutdown_phase2` 只把 ok:true 算排空）。此時只要求最多一次、且不得回 ok:true。
            let shutdown_unconfirmed = waiter.label == "shutdown" && p.close_unconfirmed;
            let violated = if shutdown_unconfirmed {
                waiter.replies > 1 || (waiter.replies == 1 && waiter.ok)
            } else {
                waiter.replies != 1
            };
            if violated {
                self.violations.push((
                    format!("Q2:{} 回覆 {} 次", waiter.label, waiter.replies),
                    sig.clone(),
                ));
            }
        }
        if self.shutdown {
            // 關閉未確認（D1 iii）的 handle 由人處理：actor 不結束（shutdown 的等待者見上方 Q2）。
            if !p.shutdown_complete && !p.close_unconfirmed {
                self.violations
                    .push(("Q1:停機沒有完成".into(), sig.clone()));
            }
            return;
        }
        // 未確認關閉（D1 iii）是契約規定要人處理的狀態：停住不算違反，但其他標記仍須清空。
        let stalled = p.close_unconfirmed;
        if matches!(p.state.as_str(), "Attaching" | "Recovering") && !stalled {
            self.violations
                .push((format!("Q1:停在 {}", p.state), sig.clone()));
        }
        let mut residual = Vec::new();
        if p.open_in_flight {
            residual.push("open_in_flight");
        }
        if p.pending_attach.is_some() {
            residual.push("pending_attach");
        }
        if p.external_attach {
            residual.push("external_attach");
        }
        if p.pending_open_stop.is_some() && !stalled {
            residual.push("pending_open_stop");
        }
        if p.stop.is_some() && !stalled {
            residual.push("stop");
        }
        if p.reattach_pending {
            residual.push("reattach_pending");
        }
        if p.open_removal.is_some() {
            residual.push("open_removal");
        }
        if p.owed_reopen.is_some() && !stalled {
            residual.push("owed_reopen");
        }
        if p.attach_absorbed_by_open {
            residual.push("attach_absorbed_by_open");
        }
        if p.retired_drains > p.retired_failed {
            residual.push("retired_drains");
        }
        if p.bind_waits > 0 {
            residual.push("bind_waits");
        }
        if p.pending_commit {
            residual.push("pending_commit");
        }
        if !residual.is_empty() {
            self.violations
                .push((format!("Q4:殘留 {}", residual.join("+")), sig.clone()));
        }
        // `released_by` 等三個公開欄位只屬於 RELEASED；離開 RELEASED 卻還帶著，用戶端會以為裝置仍交在別人手上。
        if p.released_provenance && p.state != "Released" && !stalled {
            self.violations
                .push(("RELEASED 欄位殘留".into(), sig.clone()));
        }
        if let Some((opens_at, failures_at)) = self.owe {
            let released = p.state == "Released";
            if self.online.is_some() && !released && !stalled {
                let current = self.online.clone().unwrap_or_default();
                let after = &self.opened[opens_at..];
                // 仍持有 bridge（例如只有清單判定消失又出現）不需要重開。
                if !p.bridge && !after.iter().any(|path| *path == current) {
                    self.violations.push(("Q5:插著卻不接".into(), sig.clone()));
                }
                let failures = self.open_failures - failures_at;
                if after.len() > failures + 1 {
                    self.violations
                        .push(("Q5:重開不只一次".into(), sig.clone()));
                }
            }
        }
        if let Some(guard) = &self.guard {
            if !guard.handed_over && guard.opens_after > 0 {
                self.violations
                    .push(("Q6:改指後自動開新路徑".into(), sig.clone()));
            }
        }
    }

    /// 去重指紋：actor 快照＋待送達項目＋檢查器簿記（以相對量表示）。
    fn fingerprint(&self, externals_used: usize) -> String {
        let mut out = format!("{:?}", self.probe());
        let opens: Vec<_> = self
            .opens
            .iter()
            .map(|open| (open.path.clone(), open.custody.is_some(), open.cancelled))
            .collect();
        let _ = write!(
            out,
            "|{:?}|{:?}|{}|{}|{:?}|{:?}|{:?}|{}|{}|{}|{}|{}",
            self.online,
            opens,
            self.drains.len(),
            self.h.pending_state_commit_ids().len(),
            self.mgr
                .iter()
                .map(|job| match job {
                    MgrJob::Reattach => "reattach",
                    MgrJob::Plug => "plug",
                    MgrJob::Online(bind_gen) if *bind_gen == self.bind_gen => "online",
                    MgrJob::Online(_) => "online-stale",
                    MgrJob::BindReattach => "bind-reattach",
                    MgrJob::ClearResolve => "clear-resolve",
                })
                .collect::<Vec<_>>(),
            self.ledger.values().collect::<Vec<_>>(),
            self.waiters
                .iter()
                .map(|(w, _)| (w.label, w.replies, w.ok))
                .collect::<Vec<_>>(),
            self.live,
            self.shutdown,
            self.expires,
            externals_used.min(MAX_EXTERNAL),
            self.closes.len(),
        );
        let owe = self.owe.map(|(opens_at, failures_at)| {
            let after = &self.opened[opens_at..];
            (
                after.iter().any(|path| Some(path) == self.online.as_ref()),
                after.len().min(3),
                (self.open_failures - failures_at).min(3),
            )
        });
        let guard = self.guard.as_ref().map(|g| {
            (
                g.handed_over,
                g.opens_after.min(2),
                self.opens
                    .iter()
                    .filter(|o| g.pre_opens.contains(&o.id))
                    .count(),
            )
        });
        let _ = write!(
            out,
            "|{owe:?}|{:?}|{guard:?}|{}|{}",
            self.clear_open.is_some(),
            self.missing_detach,
            self.plain_tokens.len()
        );
        out
    }
}

fn release() -> SessionRequest {
    SessionRequest::Release {
        source: "cli".into(),
        reason: PyValue::Null,
    }
}

fn recover(force: bool) -> SessionRequest {
    SessionRequest::Recover {
        timeout_s: 5.0,
        force,
    }
}

fn signature(p: &ConvergenceProbe) -> String {
    format!(
        "state={} last_error={:?} bridge={} open_in_flight={} pending_attach={:?} external={} retired={} owed={:?} \
         reattach_pending={} stop={:?} pending_open_stop={:?} device_present={} bind_waits={} custody_opening={} \
         pending_commit_attach={} close_unconfirmed={}",
        p.state,
        p.last_error,
        p.bridge,
        p.open_in_flight,
        p.pending_attach,
        p.external_attach,
        p.retired_drains,
        p.owed_reopen,
        p.reattach_pending,
        p.stop,
        p.pending_open_stop,
        p.device_present,
        p.bind_waits,
        p.custody_opening,
        p.pending_commit_attach,
        p.close_unconfirmed
    )
}

/// 違反類別 → （起點、最短順序、終態簽章）。
type Found = BTreeMap<String, (StartPoint, Vec<Act>, String)>;

/// `SW_V053_CONV_TRACE=1`：違反列出後逐條重播並印出每一步之後的在途標記（除錯用，不影響判定）。
static TRACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn replay(start: StartPoint, path: &[Act]) -> (Sim, usize) {
    let mut sim = Sim::new(start.0, start.1);
    for act in start.2 {
        sim.step(*act);
    }
    let mut externals = 0;
    for act in path {
        if act.external() {
            externals += 1;
        }
        sim.step(*act);
    }
    (sim, externals)
}

fn record(found: &mut Found, start: StartPoint, path: &[Act], violations: &[(String, String)]) {
    for (class, sig) in violations {
        found
            .entry(class.clone())
            .or_insert_with(|| (start, path.to_vec(), sig.clone()));
    }
}

struct Stats {
    nodes: usize,
    replays: usize,
    per_depth: Vec<usize>,
}

/// 已用完的測試台延後批次丟棄：剛建立就丟棄的 `CoreHarness` 約 7 ms，存放一陣子再丟只要 0.2 ms（量測值）。每個開過 bridge 的
/// 測試台持有讀寫執行緒，存放數不得太大：256（全部工作者合計 2,048 個）在深度 4 會超過執行環境的執行緒上限。
const GRAVEYARD: usize = 48;

fn explore(start: StartPoint) -> (Found, Stats) {
    let mut found = Found::new();
    let mut stats = Stats {
        nodes: 0,
        replays: 0,
        per_depth: Vec::new(),
    };
    let mut graveyard: Vec<Sim> = Vec::with_capacity(GRAVEYARD);
    let mut seen = HashSet::new();
    let mut frontier: Vec<Vec<Act>> = vec![Vec::new()];
    let max_depth = max_depth();
    let instrumented = std::env::var("SW_COVERAGE_INSTRUMENTED").ok();
    for depth in 0..=max_depth {
        let mut next = Vec::new();
        let mut layer = 0;
        let indices = frontier_indices(frontier.len(), instrumented.as_deref());
        if indices.len() != frontier.len() {
            eprintln!("插樁抽樣 {start:?} depth={depth}：{}/{} 條", indices.len(), frontier.len());
        }
        for index in indices {
            let path = frontier[index].clone();
            stats.replays += 1;
            if graveyard.len() >= GRAVEYARD {
                graveyard.clear();
            }
            let replayed =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| replay(start, &path)));
            let (mut sim, externals) = match replayed {
                Ok(done) => done,
                Err(panic) => {
                    let message = panic
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_else(|| "panic".into());
                    let line: String = message
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(80)
                        .collect();
                    record(
                        &mut found,
                        start,
                        &path,
                        &[(format!("PANIC:{line}"), message)],
                    );
                    continue;
                }
            };
            if !seen.insert(sim.fingerprint(externals)) {
                graveyard.push(sim);
                continue;
            }
            layer += 1;
            record(&mut found, start, &path, &sim.violations);
            sim.violations.clear();
            let acts = if depth < max_depth {
                sim.enabled(externals)
            } else {
                Vec::new()
            };
            for act in acts {
                let mut child = path.clone();
                child.push(act);
                next.push(child);
            }
            // 靜止檢查：沒有待送達項目的節點，或到深度上限的節點以預設結果推進。
            if !sim.pending() || depth == max_depth {
                let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if sim.drive_defaults() {
                        sim.check_quiescent();
                    } else {
                        sim.violations
                            .push(("Q1:預設推進不收斂".into(), signature(&sim.probe())));
                    }
                    std::mem::take(&mut sim.violations)
                }));
                match checked {
                    Ok(violations) => record(&mut found, start, &path, &violations),
                    Err(_) => record(
                        &mut found,
                        start,
                        &path,
                        &[("PANIC:靜止推進".into(), String::new())],
                    ),
                }
            }
            graveyard.push(sim);
        }
        stats.nodes += layer;
        stats.per_depth.push(layer);
        frontier = next;
        if frontier.is_empty() {
            break;
        }
    }
    (found, stats)
}

/// 同時執行的起點數（同一個測試行程內的執行緒；每個起點的 BFS 本身是決定性的）。
const WORKERS: usize = 8;

/// 0.5.3 收斂（V053-31e90ff-1；348feab2 之後的退步）：RELEASED 上的 `device.attach` 開埠失敗後，unreleased 落盤回條到達前
/// 裝置拔插並已開始重新開埠。`released_by` 等欄位在開埠失敗當下就清除（Python `attach_device`，
/// `origin/main:sw_core/session_manager.py:3528-3560`），不得等落盤回條、更不得因為 session 已由別的事件接手而留下。
#[test]
fn v053_failed_device_attach_clears_released_fields_at_once() {
    for saved in [true, false] {
        let start = (Start::Released, false, &[][..]);
        let failed = [Act::DeviceAttach, Act::Open(0, OpenRes::Other)];
        let (sim, _) = replay(start, &failed);
        let p = sim.probe();
        assert_eq!(p.state, "Detached");
        assert!(p.pending_commit, "前置：落盤回條還沒到");
        assert!(!p.released_provenance, "開埠失敗當下就清除");
        let mut path = failed.to_vec();
        path.extend([Act::Replug, Act::Commit(0, saved)]);
        let (mut sim, _) = replay(start, &path);
        sim.drive_defaults();
        sim.check_quiescent();
        assert!(sim.violations.is_empty(), "saved={saved}：{:?}", sim.violations);
        let p = sim.probe();
        assert!(p.bridge, "插回後接上：{p:?}");
        assert!(!p.released_provenance, "saved={saved}：{p:?}");
    }
}

#[test]
fn v053_convergence_actor_exhaustive() {
    let begun = Instant::now();
    // 重播中的 panic 記為違反類別；暫時換掉預設 hook 以免每次重播都印出堆疊，只印前幾則的位置與訊息（收尾時再 panic 會
    // 直接中止行程，沒有這行就看不出原因）。
    let hook = std::panic::take_hook();
    let printed = std::sync::atomic::AtomicUsize::new(0);
    std::panic::set_hook(Box::new(move |info| {
        if printed.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 20 {
            eprintln!("PANIC {info}");
        }
    }));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<Option<(Found, Stats, Duration)>>> =
        std::sync::Mutex::new((0..STARTS.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let Some(start) = STARTS.get(index) else {
                    return;
                };
                let t = Instant::now();
                let (found, stats) = explore(*start);
                results.lock().unwrap_or_else(|e| e.into_inner())[index] =
                    Some((found, stats, t.elapsed()));
            });
        }
    });
    std::panic::set_hook(hook);
    let mut found = Found::new();
    let mut all: Vec<(String, StartPoint, Vec<Act>, String)> = Vec::new();
    let (mut nodes, mut replays) = (0, 0);
    let mut per_depth = vec![0usize; max_depth() + 1];
    let results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    for (start, result) in STARTS.iter().zip(results) {
        let (part, stats, took) = result.expect("每個起點都已窮舉");
        eprintln!(
            "START {start:?}：節點 {}、重播 {}、各深度 {:?}、{took:?}",
            stats.nodes, stats.replays, stats.per_depth
        );
        nodes += stats.nodes;
        replays += stats.replays;
        for (depth, count) in stats.per_depth.iter().enumerate() {
            per_depth[depth] += count;
        }
        // 每個起點各自保留每類的最短順序：同一類在不同起點可能來自不同根因（例如中間時點起點），全部列出。
        for (class, (_, path, sig)) in part {
            all.push((class, *start, path, sig));
        }
    }
    eprintln!(
        "actor 窮舉：起點 {}、節點 {nodes}、重播 {replays}、各深度 {per_depth:?}、耗時 {:?}",
        STARTS.len(),
        begun.elapsed()
    );
    all.sort_by(|a, b| (&a.0, a.2.len()).cmp(&(&b.0, b.2.len())));
    let trace = std::env::var_os("SW_V053_CONV_TRACE").is_some();
    for (class, start, path, sig) in &all {
        eprintln!("VIOLATION {class} | 起點 {start:?} | 順序 {path:?} | {sig}");
        if trace {
            TRACE.store(true, std::sync::atomic::Ordering::Relaxed);
            let (mut sim, _) = replay(*start, path);
            sim.drive_defaults();
            TRACE.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        found
            .entry(class.clone())
            .or_insert_with(|| (*start, path.clone(), sig.clone()));
    }
    assert!(
        found.is_empty(),
        "actor 窮舉：{} 類違反、{} 條（起點×類別）最短順序（見上方 VIOLATION 行）",
        found.len(),
        all.len()
    );
}
