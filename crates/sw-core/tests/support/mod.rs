//! Slice 2.1 測試支援（Task 11 建立；Tasks 12～16 共用，之後只追加、不改既有簽章）。
//!
//! `CoreHarness` 只透過 `SessionCore::on_event` 驅動，不起任何 thread：
//! - `Effect::Reply` 由 harness 立即送回（等同 actor executor），其餘效果原樣回傳給測試；
//! - `Effect::Schedule` 由 harness 內部排程，`advance` 依 FakeClock 推進並投遞到期 timer 與每 1 s 一次 `ControlEvent::Tick`；
//!   人機仲裁閘門的 `HumanGateExpiry` 比照 actor，於每次事件後以 `SessionCore::take_human_gate_timer_update` 取代；
//! - `BridgeOpened` 用 `FakeSerialBackend` 開出真的 `IoWorker`（Task 10／12 實作後才有行為）。

#![allow(dead_code)]

pub mod fake_shell;
/// P8 Task 6：`file.push`／`file.pull` session 整合測試台（`XferRig`／`ShellPeer`）。
pub mod file_transfer_session;
/// P8 Task 8：FLASHING 仲裁測試 kit（`kit`＝CoreHarness、`bb`＝ActorRig 黑箱零 TX 證據）。
pub mod flash_core;
/// P8 Task 9：`/dev/ttyMCU` 端點與認線協調測試台（`FlashRig`／`Mcu`）。
pub mod flash_rig;
/// P8 Task 11：外部工具裝置交接整合測試台（release／attach × file transfer／flash）。
pub mod handoff;
/// P8 Task 5：`OpTransferPort` 測試台（`PortRig`／`FakeDut`）。
pub mod transfer_port;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sw_pal::fakes::settle::SETTLE_HARD_LIMIT;

use crossbeam_channel::{bounded, Receiver, Sender};
use indexmap::IndexMap;
use sw_core::actor::{spawn_actor, ActorHandle, EffectExecutor};
use sw_core::arbiter::{CommandRegistry, SubmitOrigin, SubmitReq};
use sw_core::drain::{StopId, WorkerStoppedReceipt};
use sw_core::generations::EpochAllocator;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::{
    ControlEvent, DataEvent, Mailbox, MailboxItem, OpenFailure, OpenedBridge, TimerEvent,
};
use sw_core::op_runner::{OpCtx, OpOutcome, OpRunner};
use sw_core::session_core::{
    CoreDeps, Effect, PublicCtx, SessionCore, SessionRequest, SessionState,
};
use sw_core::state_store::StateDelta;
use sw_core::tx_writer::{Fence, TxLedger, TxLedgerGauge, TxWriterContext, TxWriterHandle};
use sw_core::uart_bridge::{IoWorker, IoWorkerArgs, RxShared, RxSnapshot};
use sw_core::wal::{WalAppendReq, WalConfig, WalHealthFanout, WalWriter};
use sw_core::Mono;
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::env::FakeEnv;
use sw_pal::fakes::serial::{FakeDevice, FakeSerialBackend};
use sw_pal::fakes::settle::{self, ParkSpec};
use sw_pal::fakes::wal_fs::{FakeWalFs, WalWritePause};
use sw_pal::traits::{
    Clock, DevicePath, FlowControl, OpenError, PalError, Parity, ReadError, SerialBackend,
    SerialConfig,
};
use sw_proto::config_types::{load_profiles, ProfileFs, SessionProfile};
use sw_proto::pycompat::{PyErr, PyOsError};
use sw_proto::pyjson::{loads, PyDict, PyValue};
use sw_proto::pypath::PathFlavor;

/// 在 evaluator 判定符合條件的成功 snapshot 後暫停，供測試安排 FakeClock deadline。
pub fn pause_on_snapshot_match(
    rx: &Arc<RxShared>,
    matches: impl Fn(&RxSnapshot) -> bool + Send + Sync + 'static,
) -> (Receiver<String>, Sender<()>) {
    let (matched_tx, matched_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    rx.set_snapshot_wait_match_hook_for_test(Some(Arc::new(move |snapshot| {
        if matches(snapshot) {
            matched_tx
                .send(snapshot.text.clone())
                .expect("測試仍等待完成 snapshot");
            // 測試決定性（二）T3：刻意扣住產品執行緒，宣告為 stall（放行之前不計入靜止）。
            sw_pal::fakes::settle::stall_until_ready("mod 測試鉤子停住", &resume_rx);
            resume_rx.recv().expect("測試釋放完成 snapshot");
        }
    })));
    (matched_rx, resume_tx)
}

struct SnapshotEvaluationWatch {
    rx: Arc<RxShared>,
    matches: Arc<dyn Fn(&RxSnapshot) -> bool + Send + Sync>,
    matched_tx: Sender<String>,
    resume_rx: Receiver<()>,
}

impl SnapshotEvaluationWatch {
    fn hook(self: &Arc<Self>) -> Arc<dyn Fn(&RxSnapshot) + Send + Sync> {
        let watch = Arc::clone(self);
        Arc::new(move |snapshot| {
            if (watch.matches)(snapshot) {
                watch
                    .matched_tx
                    .send(snapshot.text.clone())
                    .expect("測試仍等待已評估的 snapshot");
                // 測試決定性（二）T3：刻意扣住產品執行緒，宣告為 stall（放行之前不計入靜止）。
                sw_pal::fakes::settle::stall_until_ready("mod 測試鉤子停住", &watch.resume_rx);
                watch
                    .resume_rx
                    .recv()
                    .expect("測試釋放已評估的 snapshot");
            } else {
                watch
                    .rx
                    .set_snapshot_wait_evaluated_hook_for_test(Some(watch.hook()));
            }
        })
    }
}

struct SnapshotAcceptedWatch {
    rx: Arc<RxShared>,
    matches: Arc<dyn Fn(&RxSnapshot) -> bool + Send + Sync>,
    matched_tx: Sender<String>,
    resume_rx: Receiver<()>,
}

impl SnapshotAcceptedWatch {
    fn hook(self: &Arc<Self>) -> Arc<dyn Fn(&RxSnapshot) + Send + Sync> {
        let watch = Arc::clone(self);
        Arc::new(move |snapshot| {
            if (watch.matches)(snapshot) {
                watch
                    .matched_tx
                    .send(snapshot.text.clone())
                    .expect("測試仍等待已接受的 snapshot");
                // 測試決定性（二）T3：刻意扣住產品執行緒，宣告為 stall（放行之前不計入靜止）。
                sw_pal::fakes::settle::stall_until_ready("mod 測試鉤子停住", &watch.resume_rx);
                watch
                    .resume_rx
                    .recv()
                    .expect("測試釋放已接受的 snapshot");
            } else {
                watch
                    .rx
                    .set_snapshot_wait_accepted_hook_for_test(Some(watch.hook()));
            }
        })
    }
}

/// 等待 snapshot 通過 evaluator 與 revision／human 狀態檢查後暫停。
pub fn pause_on_snapshot_accepted(
    rx: &Arc<RxShared>,
    matches: impl Fn(&RxSnapshot) -> bool + Send + Sync + 'static,
) -> (Receiver<String>, Sender<()>) {
    let (matched_tx, matched_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let watch = Arc::new(SnapshotAcceptedWatch {
        rx: Arc::clone(rx),
        matches: Arc::new(matches),
        matched_tx,
        resume_rx,
    });
    rx.set_snapshot_wait_accepted_hook_for_test(Some(watch.hook()));
    rx.wake_snapshot_observer_for_test();
    (matched_rx, resume_tx)
}

/// 等 evaluator 接受符合條件的 snapshot，釋放 waiter 後回傳該 snapshot 文字。
pub fn wait_for_snapshot_accepted(
    rx: &Arc<RxShared>,
    matches: impl Fn(&RxSnapshot) -> bool + Send + Sync + 'static,
) -> String {
    let (accepted_rx, resume_tx) = pause_on_snapshot_accepted(rx, matches);
    let text = accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("等待 evaluator 接受指定 snapshot");
    resume_tx.send(()).expect("釋放已接受的 evaluator snapshot");
    text
}

/// 觀察到符合條件的 evaluator snapshot 已判定後暫停；不符合的 snapshot 會重新掛上觀察器。
pub fn pause_on_snapshot_evaluated(
    rx: &Arc<RxShared>,
    matches: impl Fn(&RxSnapshot) -> bool + Send + Sync + 'static,
) -> (Receiver<String>, Sender<()>) {
    let (matched_tx, matched_rx) = bounded(1);
    let (resume_tx, resume_rx) = bounded(1);
    let watch = Arc::new(SnapshotEvaluationWatch {
        rx: Arc::clone(rx),
        matches: Arc::new(matches),
        matched_tx,
        resume_rx,
    });
    rx.set_snapshot_wait_evaluated_hook_for_test(Some(watch.hook()));
    rx.wake_snapshot_observer_for_test();
    (matched_rx, resume_tx)
}

/// 等 evaluator 判定符合條件的 snapshot，立即釋放 waiter 並回傳該 snapshot 文字。
pub fn wait_for_snapshot_evaluated(
    rx: &Arc<RxShared>,
    matches: impl Fn(&RxSnapshot) -> bool + Send + Sync + 'static,
) -> String {
    let (evaluated_rx, resume_tx) = pause_on_snapshot_evaluated(rx, matches);
    let text = evaluated_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("等待 evaluator 判定指定 snapshot");
    resume_tx.send(()).expect("釋放已判定的 evaluator snapshot");
    text
}

/// 測試用 profile 目錄（只存在於記憶體 ProfileFs）。
const PROFILE_DIR: &str = "/fake/profiles";
/// 測試用 by-id 路徑與實體路徑（不是真裝置；FakeSerialBackend 不碰 OS）。
pub const DEVICE_BY_ID: &str = "/s/by-id/usb-A";
pub const REAL_PATH: &str = "/fake/tty-A";
const START_MONO_NS: u64 = 1_000_000_000;
const START_WALL_US: i64 = 1_790_000_000_000_000;

thread_local! {
    /// 下一個由本執行緒建立的 ManagerRig 採用的 `windows.serial_console` 設定；用過即清。
    pub static NEXT_SERIAL_CONSOLE: std::cell::RefCell<Option<sw_proto::config_types::SerialConsoleMap>> = const { std::cell::RefCell::new(None) };
}

pub const SHELL_PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, act_no: 1, alias: t+1, device_by_id: /s/by-id/usb-A}\n";
pub const PASSTHROUGH_PROFILE: &str = "profiles:\n  p:\n    platform: passthrough\n    ready_probe: ''\ntargets:\n  - {com: COM0, profile: p, act_no: 1, alias: p+1, device_by_id: /s/by-id/usb-A}\n";
// SC-35：others-template 等價（prompt_regex '.*' 不可用 → 完成規則 3）
pub const OTHERS_PASSTHROUGH_PROFILE: &str = "profiles:\n  o:\n    platform: passthrough\n    prompt_regex: '.*'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\ntargets:\n  - {com: COM0, profile: o, act_no: 1, alias: o+1, device_by_id: /s/by-id/usb-A}\n";
// SC-35：uboot 類（ready_probe 非空、prompt 可用 → 規則 2，且仍不 probe）
pub const UBOOT_PASSTHROUGH_PROFILE: &str = "profiles:\n  u:\n    platform: passthrough\n    prompt_regex: '(?mi)^(=>|u-boot>|cfe>) $'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: 'echo __READY__${nonce}'\ntargets:\n  - {com: COM0, profile: u, act_no: 1, alias: u+1, device_by_id: /s/by-id/usb-A}\n";
// 非 passthrough 的空 ready_probe（維持 PROFILE_NOT_COMMAND_CAPABLE）
pub const SHELL_NO_PROBE_PROFILE: &str = "profiles:\n  n:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: ''\ntargets:\n  - {com: COM0, profile: n, act_no: 1, alias: n+1, device_by_id: /s/by-id/usb-A}\n";
pub const CRED_PROFILE: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    env_file: /nonexistent/s21.env\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, act_no: 1, alias: c+1, device_by_id: /s/by-id/usb-A}\n";

/// 測試用 agent 命令（source "agent"、mode "line"、timeout 10.0、priority 10）。
pub fn agent_submit(cmd: &str) -> SubmitReq {
    SubmitReq {
        session_id: String::new(),
        command: cmd.into(),
        source: "agent".into(),
        mode: "line".into(),
        timeout_s: 10.0,
        priority: 10,
        expected_duration_s: None,
        completion_regex: None,
        expect_reboot: false,
        trusted_human: false,
        secret_tx: None,
        origin: SubmitOrigin::Rpc,
    }
}

/// 記憶體 ProfileFs：單一 `profiles.yaml`，內容即傳入的 YAML 字串。
struct MemProfileFs {
    yaml: String,
}

impl ProfileFs for MemProfileFs {
    fn flavor(&self) -> PathFlavor {
        match sw_pal::native().caps.path_flavor {
            sw_pal::PalPathFlavor::Posix => PathFlavor::Posix,
            sw_pal::PalPathFlavor::Windows => PathFlavor::Windows,
        }
    }
    fn is_dir(&self, p: &str) -> bool {
        p == PROFILE_DIR
    }
    fn list_dir(&self, _p: &str) -> Result<Vec<String>, PyOsError> {
        Ok(vec!["profiles.yaml".to_string()])
    }
    fn read_bytes(&self, _p: &str) -> Result<Vec<u8>, PyOsError> {
        Ok(self.yaml.clone().into_bytes())
    }
    fn expanduser(&self, p: &str) -> String {
        p.to_string()
    }
}

/// 驅動 `SessionCore` 的測試 harness（無 thread；見模組說明）。
pub struct CoreHarness {
    pub core: SessionCore,
    pub clock: Arc<FakeClock>,
    pub fence: Arc<Fence>,
    pub reg: Arc<CommandRegistry>,
    pub env: Arc<FakeEnv>,
    pub wal: Arc<WalWriter>,
    pub wfs: Arc<FakeWalFs>,
    pub rx: Arc<RxShared>,
    pub epochs: Arc<EpochAllocator>,
    pub state_store: FakeStateStore,
    pub fake_device: FakeDevice,
    /// core 的未確認關閉 by_id 集合（與 manager 共用的那一份；測試直接登記或檢查）。
    pub unconfirmed: Arc<sw_core::session_core::UnconfirmedCloses>,
    serial: Arc<FakeSerialBackend>,
    credential_files: Arc<Mutex<BTreeMap<String, String>>>,
    wall_us: Arc<AtomicI64>,
    scheduled: Vec<(Mono, TimerEvent)>,
    rx_seq: u64,
    wal_seq: u64,
    data_tx: sw_core::mailbox::DataSender,
    ctl_tx: sw_core::mailbox::ControlSender,
    _keep: (sw_core::mailbox::DataReceiver, sw_core::mailbox::ControlReceiver),
    workers: HarnessWorkers,
    finish_tx: sw_core::mailbox::ControlSender,
    finish_rx: sw_core::mailbox::ControlReceiver,
    last_stop: Option<(u64, StopId)>,
    wal_metas: Vec<PyDict>,
    defer_state_commits: bool,
    pending_state_commits: Vec<(u64, StateDelta)>,
    /// P6 Task 6：console／human TX 效果記錄。
    p6: P6HarnessState,
    /// S2-PAR-wp510r 第 15 項：下一次 `Effect::ClaimByIdForRelease` 的立即回饋內容（預設空：CoreHarness 沒有 manager 帳本，
    /// by_id 上沒有其他紀錄或在途作業）。
    pub next_release_claims: Vec<sw_core::mailbox::ReleaseClaim>,
    /// 已收到的 `Effect::ClaimByIdForRelease`（by_id、候選首次期限），供斷言 release 的認領。
    pub release_claim_requests: Vec<(String, Instant)>,
    /// 單次事件的帳本替身輸入；預設空帳本，與無 manager 的 executor 相同。
    pub custody_observation: Option<sw_core::custody::CustodyBarrier>,
    /// SC-43：模擬正式 executor 的交付確認；故障案例可關閉後自行送負面確認。
    pub auto_ack_session_events: bool,
    pub session_event_observer: Option<Arc<dyn sw_core::uart_bridge::RxObserver>>,
}

struct HarnessWorkers {
    items: HashMap<u64, IoWorker>,
    finish_tx: sw_core::mailbox::ControlSender,
    /// `opened_bridge` 開過的假裝置；收尾時拔除（見 `Drop`）。
    opened: Vec<FakeDevice>,
}

impl HarnessWorkers {
    fn new(finish_tx: sw_core::mailbox::ControlSender) -> HarnessWorkers {
        HarnessWorkers {
            items: HashMap::new(),
            finish_tx,
            opened: Vec::new(),
        }
    }

    fn insert(&mut self, epoch: u64, worker: IoWorker) {
        self.items.insert(epoch, worker);
    }

    fn get(&self, epoch: &u64) -> Option<&IoWorker> {
        self.items.get(epoch)
    }

    fn remove(&mut self, epoch: u64) -> Option<IoWorker> {
        self.items.remove(&epoch)
    }
}

impl Drop for HarnessWorkers {
    fn drop(&mut self) {
        for (epoch, worker) in std::mem::take(&mut self.items) {
            worker.finish_async(
                StopId(u64::MAX.saturating_sub(epoch)),
                self.finish_tx.clone(),
            );
        }
        // 已開啟但沒有被採用的 bridge（落盤未完成或失敗、過期的開埠結果）不在 `items` 內，丟棄時沒有人叫停 reader；
        // 拔除裝置讓它自行結束，否則讀取執行緒會累積到測試行程結束。
        for device in self.opened.drain(..) {
            device.remove();
        }
    }
}

impl CoreHarness {
    /// 解析單一 target 的 profiles YAML（經 P3 `load_profiles`，不手刻 `SessionProfile`）後建立 `SessionCore`。
    pub fn new(profile_yaml: &str) -> CoreHarness {
        Self::new_with_profile(profile_from_yaml(profile_yaml))
    }

    /// 以明確構造的 profile 建立 harness；只供需要覆蓋 loader 正常情況無法產生的防禦分支。
    pub fn new_with_profile(profile: SessionProfile) -> CoreHarness {
        let clock = FakeClock::at(START_MONO_NS, START_WALL_US);
        let fence = Fence::new();
        let reg = CommandRegistry::new();
        let wfs = FakeWalFs::new();
        let wal = Arc::new(WalWriter::open(
            WalConfig {
                dir: PathBuf::from("/fake/wal"),
                rotate_bytes: 67_108_864,
            },
            wfs.clone(),
            clock.clone(),
        ));
        let fanout = WalHealthFanout::new();
        fanout.register(fence.clone());
        wal.set_health_sink(fanout);

        let rx = RxShared::new(131_072, clock.mono_ns());
        rx.set_human_prompt_regex_for_test(&profile.template.prompt_regex);
        let epochs = EpochAllocator::new();
        let serial = FakeSerialBackend::new();
        let fake_device = serial.add_device(REAL_PATH);
        let state_store = FakeStateStore::new();
        let env = Arc::new(FakeEnv::default());
        let credential_files = Arc::new(Mutex::new(BTreeMap::<String, String>::new()));
        let files_for_read = Arc::clone(&credential_files);
        let wall_us = Arc::new(AtomicI64::new(START_WALL_US));
        let (data_tx, data_rx) = sw_core::mailbox::data_channel(1024);
        let (ctl_tx, ctl_rx) = sw_core::mailbox::control_channel(256);
        let (finish_tx, finish_rx) = sw_core::mailbox::control_channel(16);

        let wall_for_iso = Arc::clone(&wall_us);
        let input_epoch_pub = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let unconfirmed = sw_core::session_core::UnconfirmedCloses::new();
        let deps = CoreDeps {
            fence: fence.clone(),
            registry: reg.clone(),
            wal: wal.clone(),
            rx: rx.clone(),
            epochs: epochs.clone(),
            wall_iso: Arc::new(move || format!("wall-us-{}", wall_for_iso.load(Ordering::SeqCst))),
            rng: Arc::new(|buf: &mut [u8]| {
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = i as u8;
                }
            }),
            env: env.clone(),
            read_env_file: Arc::new(move |path: &str| -> Option<std::io::Result<String>> {
                files_for_read
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(path)
                    .cloned()
                    .map(Ok)
            }),
            input_epoch_pub: input_epoch_pub.clone(),
            bg_index: sw_core::capture::BackgroundIndex::new(),
            unconfirmed_closes: unconfirmed.clone(),
        };
        let mut core = SessionCore::new(profile, "yaml-target", deps);
        // 測試只用假拓樸，STALL 通知不得碰主機 sysfs。
        core.set_usb_topology(std::sync::Arc::new(sw_pal::fakes::usb::FakeUsb(None)));

        CoreHarness {
            core,
            clock,
            fence,
            reg,
            env,
            wal,
            wfs,
            rx,
            epochs,
            state_store,
            fake_device,
            unconfirmed,
            serial,
            credential_files,
            wall_us,
            scheduled: Vec::new(),
            rx_seq: 0,
            wal_seq: 0,
            data_tx,
            ctl_tx,
            _keep: (data_rx, ctl_rx),
            workers: HarnessWorkers::new(finish_tx.clone()),
            finish_tx,
            finish_rx,
            last_stop: None,
            wal_metas: Vec::new(),
            defer_state_commits: false,
            pending_state_commits: Vec::new(),
            p6: P6HarnessState::new(input_epoch_pub),
            next_release_claims: Vec::new(),
            release_claim_requests: Vec::new(),
            auto_ack_session_events: true,
            session_event_observer: None,
            custody_observation: None,
        }
    }

    /// 暫扣 state.json commit，讓測試可插入並行 waiter 再完成或失敗 commit。
    pub fn defer_state_commits(&mut self) {
        self.defer_state_commits = true;
    }

    /// 尚未完成的 commit 識別碼。
    pub fn pending_state_commit_ids(&self) -> Vec<u64> {
        self.pending_state_commits
            .iter()
            .map(|(commit_id, _)| *commit_id)
            .collect()
    }

    /// 執行一筆暫扣 commit，並將結果交回 SessionCore。
    pub fn complete_state_commit(&mut self, commit_id: u64) -> Vec<Effect> {
        let position = self
            .pending_state_commits
            .iter()
            .position(|(id, _)| *id == commit_id)
            .expect("暫扣 state commit 應存在");
        let (_, delta) = self.pending_state_commits.remove(position);
        let result = self.state_store.apply(delta);
        self.deliver(MailboxItem::Control(ControlEvent::StateCommitted {
            commit_id,
            result,
        }))
    }

    /// 以落盤失敗結算一筆暫扣 commit（不寫入 state_store），並將結果交回 SessionCore。
    pub fn fail_state_commit(&mut self, commit_id: u64, error: PalError) -> Vec<Effect> {
        let position = self
            .pending_state_commits
            .iter()
            .position(|(id, _)| *id == commit_id)
            .expect("暫扣 state commit 應存在");
        self.pending_state_commits.remove(position);
        self.deliver(MailboxItem::Control(ControlEvent::StateCommitted {
            commit_id,
            result: Err(error),
        }))
    }

    /// 設定測試用 process env。
    pub fn set_env(&self, key: &str, value: &str) {
        self.env
            .vars
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), value.to_string());
    }

    /// 設定測試用 env 檔內容；路徑需與 profile 的 `env_file` 相同。
    pub fn set_env_file(&self, path: &str, contents: &str) {
        let flavor = match sw_pal::native().caps.path_flavor {
            sw_pal::PalPathFlavor::Posix => PathFlavor::Posix,
            sw_pal::PalPathFlavor::Windows => PathFlavor::Windows,
        };
        let path = sw_proto::pypath::normpath(flavor, path);
        self.credential_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path, contents.to_string());
    }

    /// 目前 bridge 的 conn_epoch（尚未開出 bridge 時 panic）。
    pub fn epoch(&self) -> u64 {
        self.core
            .generations()
            .conn_epoch
            .expect("目前沒有 bridge epoch")
    }

    /// 經目前真 `IoWorker` 的 TxWriter 排入測試 job，回覆由呼叫端決定性等待。
    pub fn worker_tx_start(
        &self,
        op: u64,
        class: sw_core::tx_writer::TxClass,
        log: bool,
        payload: &[u8],
    ) -> (TxWriterHandle, Receiver<sw_core::tx_writer::TxReport>) {
        let epoch = self.epoch();
        let worker = self
            .workers
            .get(&epoch)
            .expect("目前 bridge epoch 應有 IoWorker");
        let permit = sw_core::tx_writer::TxPermit {
            op_id: sw_core::tx_writer::OpId(op),
            epoch,
            owner_gen: self.core.generations().owner_gen,
            fsm_gen: self.core.generations().fsm_gen,
            class,
            source: "agent:i267".into(),
            cmd_id: None,
            log,
            secret_tx: None,
            input_epoch: Some(self.fence.with(|state| state.input_epoch)),
            replay_hold: None,
            probe_id: None,
        };
        let (reply, report) = bounded(1);
        let handle = worker.tx().clone();
        handle
            .jobs
            .send(sw_core::tx_writer::TxJob {
                permit,
                payload: payload.to_vec(),
                reply,
                aggregate: None,
            })
            .expect("writer job 應可送出");
        (handle, report)
    }

    /// 經目前真 `IoWorker` 的 TxWriter 提交測試 job；供被動健康證據鎖定實際 writer 接線。
    pub fn worker_tx_report(
        &self,
        op: u64,
        class: sw_core::tx_writer::TxClass,
        log: bool,
        payload: &[u8],
    ) -> sw_core::tx_writer::TxReport {
        let (handle, report) = self.worker_tx_start(op, class, log, payload);
        handle
            .wait_report(&report)
            .expect("writer 應回傳 TxReport")
    }

    /// 同時推進 wall（SystemTime 跳動）與 FakeClock 的 wall；mono 不動（Review Focus 4）。
    pub fn jump_wall_us(&mut self, delta_us: i64) {
        let next = self.wall_us.load(Ordering::SeqCst) + delta_us;
        self.wall_us.store(next, Ordering::SeqCst);
        self.clock.set_wall_us(next);
    }

    /// 把 wall 設為絕對值（例如 `set_wall_us(0)` 模擬倒退到 1970）；mono 不動。
    pub fn set_wall_us(&mut self, wall_us: i64) {
        self.wall_us.store(wall_us, Ordering::SeqCst);
        self.clock.set_wall_us(wall_us);
    }

    /// 目前 wall（微秒）；供期望值計算。
    pub fn wall_us(&self) -> i64 {
        self.wall_us.load(Ordering::SeqCst)
    }

    /// 注入 DeviceAttached → BridgeOpened(ok) → LoginFinished(Ready)，達到 READY（不依賴 Task 13 login）。
    pub fn to_ready(&mut self) -> &mut Self {
        self.attach_device();
        self.bridge_ok();
        let (epoch, fsm_gen) = (self.epoch(), self.core.generations().fsm_gen);
        self.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen,
            result: LoginOutcome::Ready,
            after_rx_seq: None,
        });
        assert_eq!(
            self.core.state(),
            SessionState::Ready,
            "to_ready 應達 READY"
        );
        self
    }

    /// 達到 ATTACHED：shell 類以 `LoginFinished(NotReady(last_error))` 收尾；passthrough 由 bridge 採用直接 ATTACHED。
    pub fn to_attached(&mut self, last_error: Option<&str>) -> &mut Self {
        self.attach_device();
        self.bridge_ok();
        if self.core.state() == SessionState::Attaching {
            let (epoch, fsm_gen) = (self.epoch(), self.core.generations().fsm_gen);
            let reason = last_error.unwrap_or("PROMPT_UNAVAILABLE").to_string();
            self.feed(ControlEvent::LoginFinished {
                epoch,
                fsm_gen,
                result: LoginOutcome::NotReady(reason),
                after_rx_seq: None,
            });
        }
        assert_eq!(
            self.core.state(),
            SessionState::Attached,
            "to_attached 應達 ATTACHED"
        );
        self
    }

    pub fn attach_device(&mut self) {
        self.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        });
    }

    /// 模擬 executor 成功開啟 bridge：`epochs.next()` 配號後送 `BridgeOpened(ok)`。
    pub fn bridge_ok(&mut self) -> Vec<Effect> {
        let epoch = self.epochs.next();
        let worker = self.start_worker(epoch);
        let opened = OpenedBridge {
            epoch,
            worker,
            real_path: REAL_PATH.into(),
            sentinel: None,
            console_endpoint: None,
            rx: self.rx.clone(),
        };
        self.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Ok(opened),
        })
    }

    /// 由 admission 出列並取得正式 `StartOp` grant，供 drain BC-03 案例使用。
    pub fn start_foreground_command(&mut self, cmd: &str) -> StartedCmd {
        let (response, effects) = self.rpc_full(SessionRequest::Submit(agent_submit(cmd)));
        let response = response.expect("命令 admission 應成功");
        let cmd_id = response
            .get("cmd_id")
            .and_then(PyValue::as_str)
            .expect("admission 回應含 cmd_id")
            .to_string();
        let op_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::StartOp { grant, .. } => Some(grant.op_id),
                _ => None,
            })
            .expect("前景命令應產生 StartOp");
        StartedCmd { op_id, cmd_id }
    }

    /// 最近一次 Phase 1 的 `(epoch, stop_id)`。
    pub fn pending_stop(&self) -> (u64, StopId) {
        self.last_stop.expect("尚未產生 BeginDrain")
    }

    /// 建立可鏈式修改的 WorkerStopped receipt。
    pub fn receipt(&mut self, epoch: u64, stop_id: StopId) -> ReceiptBuilder<'_> {
        ReceiptBuilder {
            harness: self,
            receipt: WorkerStoppedReceipt {
                epoch,
                stop_id,
                ledger: TxLedger {
                    epoch,
                    ..TxLedger::default()
                },
                unrecorded: Vec::new(),
                wal_error: None,
                handle_closed: true,
                close_error: None,
            },
        }
    }

    /// harness 已執行並寫入 WAL 的 META 效果。
    pub fn wal_meta_events(&self) -> Vec<PyDict> {
        self.wal_metas.clone()
    }

    /// 丟棄無需斷言的 worker 控制回報，供大量 TX 測試避免填滿測試 mailbox。
    pub fn drain_control_events(&self) {
        while self._keep.1.try_recv().is_ok() {}
    }

    fn start_worker(&self, epoch: u64) -> IoWorker {
        self.start_worker_at(epoch, REAL_PATH)
    }

    pub fn add_serial_device(&self, real_path: &str) -> FakeDevice {
        self.serial.add_device(real_path)
    }

    pub fn start_worker_at(&self, epoch: u64, real_path: &str) -> IoWorker {
        let cfg = SerialConfig {
            baud: 115_200,
            data_bits: 8,
            parity: Parity::None,
            stop_bits: 1,
            flow: FlowControl::None,
            xonxoff: false,
        };
        let handle = self
            .serial
            .open_exclusive(&DevicePath(real_path.into()), &cfg)
            .expect("fake serial open");
        IoWorker::start(
            handle,
            IoWorkerArgs {
                com: "COM0".into(),
                epoch,
                wal: self.wal.clone(),
                rx: self.rx.clone(),
                fence: self.fence.clone(),
                sentinel: None,
                sentinel_keepalive: None,
                data: self.data_tx.clone(),
                control: self.ctl_tx.clone(),
                clock: self.clock.clone(),
                hub: None,
            },
        )
    }

    /// 建立指定 fake 路徑的 opened bridge，用於延遲／過期開啟回歸案例。
    pub fn opened_bridge(&mut self, real_path: &str) -> OpenedBridge {
        let device = self.serial.add_device(real_path);
        self.workers.opened.push(device);
        let epoch = self.epochs.next();
        let worker = self.start_worker_at(epoch, real_path);
        OpenedBridge {
            epoch,
            worker,
            real_path: real_path.to_string(),
            sentinel: None,
            console_endpoint: None,
            rx: self.rx.clone(),
        }
    }

    /// 送出 RPC 並回傳 (回應, 同次事件產生的其他效果)；未同步回覆時 panic。
    pub fn rpc_full(&mut self, req: SessionRequest) -> (Result<PyDict, PyErr>, Vec<Effect>) {
        let (tx, rx) = bounded::<Result<PyDict, PyErr>>(1);
        let effects = self.deliver(MailboxItem::Control(ControlEvent::Request {
            req,
            reply: tx,
        }));
        let reply = rx
            .try_recv()
            .expect("RPC 應於同步路徑回覆（否則請改用 rpc_deferred）");
        (reply, effects)
    }

    pub fn rpc(&mut self, req: SessionRequest) -> Result<PyDict, PyErr> {
        self.rpc_full(req).0
    }

    /// 送出 RPC 但不期待同步回覆；回傳 (接收端, 同次事件的其他效果)，由測試於之後的事件後 `try_recv`。
    pub fn rpc_deferred(
        &mut self,
        req: SessionRequest,
    ) -> (Receiver<Result<PyDict, PyErr>>, Vec<Effect>) {
        let (tx, rx) = bounded::<Result<PyDict, PyErr>>(1);
        let effects = self.deliver(MailboxItem::Control(ControlEvent::Request {
            req,
            reply: tx,
        }));
        (rx, effects)
    }

    pub fn feed(&mut self, ev: ControlEvent) -> Vec<Effect> {
        self.deliver(MailboxItem::Control(ev))
    }

    pub fn data(&mut self, ev: DataEvent) -> Vec<Effect> {
        self.deliver(MailboxItem::Data(ev))
    }

    /// 目前 epoch 的一個 RX chunk（rx_seq／wal_seq 自動遞增）。
    pub fn rx(&mut self, bytes: &[u8]) -> Vec<Effect> {
        let epoch = self.epoch();
        self.rx_seq += 1;
        self.wal_seq += 1;
        let ev = DataEvent::UartRxChunk {
            epoch,
            rx_seq: self.rx_seq,
            received_at: self.clock.mono_ns(),
            wal_seq: self.wal_seq,
            bytes: bytes.to_vec(),
        };
        self.data(ev)
    }

    /// 推進 FakeClock（以不超過 1 s 的步長），每步投遞到期 timer 與一次 `Tick`。
    ///
    /// 測試決定性（二）T1：每一步推進之前等到靜止（harness 開出的 reader／TX 等執行緒都停在等待點；core 本身在
    /// 測試執行緒上同步執行）。
    pub fn advance(&mut self, d: Duration) -> Vec<Effect> {
        let mut out = Vec::new();
        let mut left = d;
        while left > Duration::ZERO {
            let step = left.min(Duration::from_secs(1));
            left -= step;
            // sans-IO core 要先代收 reader 的完成通知，才可等待所有執行緒靜止。
            self.settle_pending_reader_finalize_for_test();
            self.clock.settle("CoreHarness::advance 推進前");
            self.clock.advance(step);
            let now = self.clock.mono_ns();
            let mut due = Vec::new();
            let mut i = 0;
            while i < self.scheduled.len() {
                if self.scheduled[i].0 <= now {
                    due.push(self.scheduled.remove(i).1);
                } else {
                    i += 1;
                }
            }
            for ev in due {
                out.extend(self.deliver(MailboxItem::Control(ControlEvent::Timer(ev))));
            }
            out.extend(self.deliver(MailboxItem::Control(ControlEvent::Tick)));
        }
        out
    }

    pub fn public(&self) -> PyDict {
        let ctx = PublicCtx {
            console_count: 0,
            vtty: None,
            console_endpoint: None,
        };
        self.core.public(self.clock.mono_ns(), &ctx)
    }

    /// 只供碼映射測試（例如 FLASHING）；2.1 不會自然進入該狀態。
    pub fn force_state(&mut self, s: SessionState) {
        self.core.force_state(s);
    }

    /// 只供 IoWorker 測試：消化已排入的 RX，模擬 actor 在 drain barrier 前完成 dispatch。
    pub fn drain_data_lane_for_test(&mut self) -> usize {
        let mut drained = 0;
        while let Ok(data) = self._keep.0.try_recv() {
            self.deliver(MailboxItem::Data(data));
            drained += 1;
        }
        drained
    }

    /// 消化 reader 在途閘門完成後的 RX 與重試 Tick；sans-IO harness 沒有 actor 執行緒代收該 Tick。
    pub fn settle_pending_reader_finalize_for_test(&mut self) {
        if !self.rx.reader_finalize_pending_for_test() {
            return;
        }
        assert!(
            self.rx.wait_for_reader_idle_for_test(RIG_WAIT),
            "reader 在途 RX 應於測試期限內結束"
        );
        self.drain_data_lane_for_test();
        self.deliver(MailboxItem::Control(ControlEvent::Tick));
    }

    /// 送入事件並處理效果：Reply 立即送回、Schedule 內部排程，其餘回傳。
    fn deliver(&mut self, item: MailboxItem) -> Vec<Effect> {
        let mut rest = Vec::new();
        if let MailboxItem::Control(ControlEvent::WorkerStopped(receipt)) = &item {
            if let Some(worker) = self.workers.remove(receipt.epoch) {
                worker.finish_async(receipt.stop_id, self.finish_tx.clone());
                let deadline = Instant::now() + Duration::from_millis(250);
                while Instant::now() < deadline {
                    match self.finish_rx.recv_timeout(Duration::from_millis(10)) {
                        Ok(ControlEvent::WorkerStopped(actual))
                            if actual.epoch == receipt.epoch
                                && actual.stop_id == receipt.stop_id =>
                        {
                            break;
                        }
                        Ok(ControlEvent::DrainDataBarrier { reply, .. }) => {
                            self.drain_data_lane_for_test();
                            let _ = reply.try_send(());
                        }
                        Ok(_) => {}
                        Err(_) => {}
                    }
                }
            }
        }
        let mut pending = vec![item];
        while let Some(item) = pending.pop() {
            let effects = self
                .core
                .on_event_with_custody(item, self.clock.mono_ns(), self.custody_observation.clone())
                .0;
            // issue 364 R9：比照 actor `dispatch`，以 core 目前應排定的閘門到期時刻取代既有的 `HumanGateExpiry`。
            if let Some(desired) = self.core.take_human_gate_timer_update() {
                self.scheduled
                    .retain(|(_, ev)| !matches!(ev, TimerEvent::HumanGateExpiry { .. }));
                if let Some(at) = desired {
                    self.scheduled.push((at, TimerEvent::HumanGateExpiry { at }));
                }
            }
            for effect in effects {
                if let Effect::PrepareSessionEvent(name) = &effect {
                    if let Some(observer) = &self.session_event_observer {
                        observer.prepare_session_event("COM0", name);
                    }
                }
                if self.auto_ack_session_events {
                    if let Effect::SessionEvent(name) = &effect {
                        let delivered = self.session_event_observer.as_ref()
                            .is_none_or(|o| o.on_session_event("COM0", name));
                        pending.insert(0, MailboxItem::Control(ControlEvent::SessionEventDelivered { name, delivered }));
                    }
                }
                // P6：記錄 console／human TX 效果；auto-complete 的結算排在本批之後投遞。
                if let Some(ev) = self.record_p6(&effect) {
                    pending.insert(0, MailboxItem::Control(ev));
                }
                match effect {
                    Effect::Reply(tx, result) => {
                        let _ = tx.try_send(result);
                    }
                    Effect::Schedule { at, ev } => {
                        if let TimerEvent::DrainTimeout { epoch, stop_id } = &ev {
                            self.last_stop = Some((*epoch, *stop_id));
                        }
                        self.scheduled.push((at, ev));
                    }
                    Effect::AdoptBridge { epoch, worker, .. } => {
                        self.workers.insert(epoch, worker);
                    }
                    Effect::BeginDrain { stop_id, epoch } => {
                        self.last_stop = Some((epoch, stop_id));
                        if let Some(worker) = self.workers.get(&epoch) {
                            worker.begin_stop();
                        }
                        rest.push(Effect::BeginDrain { stop_id, epoch });
                    }
                    Effect::Persist { commit_id, delta } => {
                        if self.defer_state_commits {
                            self.pending_state_commits.push((commit_id, delta));
                        } else {
                            let result = self.state_store.apply(delta);
                            pending.push(MailboxItem::Control(ControlEvent::StateCommitted {
                                commit_id,
                                result,
                            }));
                        }
                    }
                    Effect::WalMeta { cmd_id, meta } => {
                        let _ = self.wal.append(WalAppendReq {
                            com: "COM0",
                            dir: "META",
                            source: "system",
                            payload: &[],
                            cmd_id: cmd_id.as_deref(),
                            loss_flag: false,
                            meta: Some(meta.clone()),
                        });
                        self.wal_metas.push(meta.clone());
                        rest.push(Effect::WalMeta { cmd_id, meta });
                    }
                    Effect::SettleTx { epoch, op_id } => {
                        if let Some(worker) = self.workers.get(&epoch) {
                            let _ = worker.tx().settle(op_id);
                        }
                        rest.push(Effect::SettleTx { epoch, op_id });
                    }
                    Effect::ClaimByIdForRelease {
                        by_id,
                        release_deadline,
                    } => {
                        // executor 的立即回饋：先於下一個 mailbox 事件處理（manager 的 `ManagerExec` 同序）。
                        self.release_claim_requests
                            .push((by_id.clone(), release_deadline));
                        let claims = std::mem::take(&mut self.next_release_claims);
                        pending.push(MailboxItem::Control(ControlEvent::ReleaseClaimed {
                            by_id,
                            claims,
                        }));
                    }
                    other => rest.push(other),
                }
            }
        }
        rest
    }
}

pub struct StartedCmd {
    pub op_id: sw_core::tx_writer::OpId,
    pub cmd_id: String,
}

pub struct ReceiptBuilder<'a> {
    harness: &'a mut CoreHarness,
    receipt: WorkerStoppedReceipt,
}

impl ReceiptBuilder<'_> {
    pub fn confirmed(mut self, op_id: sw_core::tx_writer::OpId, bytes: usize) -> Self {
        let entry = self.receipt.ledger.ops.entry(op_id).or_default();
        entry.confirmed_bytes = bytes;
        entry.unknown = false;
        self
    }

    pub fn unknown(mut self, op_id: sw_core::tx_writer::OpId) -> Self {
        let entry = self.receipt.ledger.ops.entry(op_id).or_default();
        entry.unknown = true;
        self
    }

    pub fn handle_closed(mut self, closed: bool) -> Self {
        self.receipt.handle_closed = closed;
        self
    }

    pub fn gap(
        mut self,
        op_id: Option<sw_core::tx_writer::OpId>,
        dir: &'static str,
        len: usize,
    ) -> Self {
        self.receipt
            .unrecorded
            .push(sw_core::tx_writer::EvidenceGap {
                op_id,
                dir,
                len,
                error: PalError::io(28, "injected WAL write failure"),
            });
        self
    }

    pub fn feed(self) -> Vec<Effect> {
        let Self { harness, receipt } = self;
        harness.feed(ControlEvent::WorkerStopped(receipt))
    }
}

/// `ActorHandle` 測試用 executor：把 `Effect::Reply` 送回請求者，其餘效果忽略。
pub struct ReplyExec;

impl sw_core::actor::EffectExecutor for ReplyExec {
    fn execute(&mut self, e: Effect, _tx: &sw_core::mailbox::ControlSender, _safety: &sw_core::mailbox::ControlSender) {
        if let Effect::Reply(reply, result) = e {
            let _ = reply.try_send(result);
        }
    }
}

/// `ActorHandle` 測試用 executor：完全不回覆（用於逾時測試）。
pub struct SilentExec;

impl sw_core::actor::EffectExecutor for SilentExec {
    fn execute(&mut self, _e: Effect, _tx: &sw_core::mailbox::ControlSender, _safety: &sw_core::mailbox::ControlSender) {}
}

/// 以指定 reason 組成 `WorkerStopped` 收據（BC-03 帳本為空、handle 已關閉）。
pub fn receipt(epoch: u64, stop: u64) -> WorkerStoppedReceipt {
    WorkerStoppedReceipt {
        epoch,
        stop_id: StopId(stop),
        ledger: TxLedger {
            epoch,
            ..TxLedger::default()
        },
        unrecorded: Vec::new(),
        wal_error: None,
        handle_closed: true,
        close_error: None,
    }
}

/// 測試用 `PalError`（只供事件參數；不代表真實 OS 錯誤）。
pub fn io_error(msg: &str) -> PalError {
    PalError::io(5, msg)
}

/// 取回 RPC 錯誤碼（`error_code` 欄位；無則空字串）。
pub fn error_code(r: &Result<PyDict, PyErr>) -> String {
    r.as_ref()
        .expect("預期 ok:false 的回應，不是 PyErr")
        .get("error_code")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

// ---------------------------------------------------------------------------
// Task 13（P5-T13）追加：`profile_of`、`FakeStateStore`（Task 12 Step 0 的最小替身）、`ActorRig`。
// 只追加；既有 `CoreHarness` 簽章不變。
// ---------------------------------------------------------------------------

/// 解析單一 target 的 profiles YAML 為 `SessionProfile`（與 `CoreHarness::new` 相同的 P3 載入路徑）。
/// 該 profile 的 UART 設定以公式算出的 line 靜置值（ns）；測試以 override 注入，驗證 Q 機制本身。
pub fn formula_line_quiet_ns(profile_yaml: &str) -> u64 {
    sw_core::line_quiet::quiet_ns_for_uart(&profile_of(profile_yaml).template.uart)
}

pub fn profile_of(profile_yaml: &str) -> SessionProfile {
    let fs = MemProfileFs {
        yaml: profile_yaml.to_string(),
    };
    let loaded = load_profiles(PROFILE_DIR, &fs).expect("測試 profile YAML 應可載入");
    loaded
        .profiles
        .into_iter()
        .next()
        .expect("targets 必須恰好一個")
}

/// 標準 base64 解碼（WAL `payload_b64` 讀回用；遇非字母表字元略過）。
fn b64_decode(s: &str) -> Vec<u8> {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for c in s.bytes() {
        if c == b'=' {
            break;
        }
        let Some(v) = T.iter().position(|&x| x == c) else {
            continue;
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    out
}

#[derive(Default)]
struct StoreInner {
    released: IndexMap<String, PyDict>,
    bindings: IndexMap<String, String>,
    commits: usize,
    fail_next: Option<PalError>,
}

/// 記憶體版 `state.json` commit 替身（Task 12 Step 0）：只記錄 commit 次數與 released 列。
#[derive(Clone, Default)]
pub struct FakeStateStore {
    inner: Arc<Mutex<StoreInner>>,
}

impl FakeStateStore {
    pub fn new() -> FakeStateStore {
        FakeStateStore::default()
    }

    /// 目前 `released` 列（sid → row dict）。
    pub fn last_released(&self) -> IndexMap<String, PyDict> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .released
            .clone()
    }

    /// 目前已提交的 binding（sid → by_id）。
    pub fn bindings(&self) -> IndexMap<String, String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bindings
            .clone()
    }

    /// 已成功套用的 commit 次數。
    pub fn commits(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).commits
    }

    /// 下一次 commit 失敗（一次性）。
    pub fn fail_next_commit(&self, err: PalError) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fail_next = Some(err);
    }

    /// `Effect::Persist` 的替身：套用增量；若已設定失敗則回傳該錯誤。
    pub fn apply(&self, delta: StateDelta) -> Result<(), PalError> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.fail_next.take() {
            return Err(e);
        }
        g.commits += 1;
        match delta {
            StateDelta::Released { sid, row } => {
                let mut d = PyDict::default();
                d.insert("by_id", row.by_id.clone());
                d.insert("released_by", row.released_by.clone());
                d.insert("released_at", row.released_at.clone());
                d.insert("reason", row.reason.clone());
                g.released.insert(sid, d);
            }
            StateDelta::Unreleased { sid } => {
                g.released.shift_remove(&sid);
            }
            StateDelta::Bind { sid, by_id } => {
                g.released.shift_remove(&sid);
                g.bindings.insert(sid, by_id);
            }
            _ => {}
        }
        Ok(())
    }
}

/// `ActorRig` 的效果執行器：把 `SessionCore` 的效果落到替身上（OS 寫入經 IoWorker／FakeSerial）。
struct RigExec {
    serial: Arc<FakeSerialBackend>,
    wal: Arc<WalWriter>,
    rx: Arc<RxShared>,
    fence: Arc<Fence>,
    epochs: Arc<EpochAllocator>,
    clock: Arc<FakeClock>,
    data: sw_core::mailbox::DataSender,
    stderr: Arc<Mutex<Vec<String>>>,
    state: FakeStateStore,
    workers: HashMap<u64, IoWorker>,
    /// Task 13：login FSM 執行所需（profile、帳密 fallback env）。
    profile: SessionProfile,
    env: Arc<FakeEnv>,
    /// Task 14：每個 epoch 一個 OpRunner（ForegroundSlot）。
    runners: HashMap<u64, OpRunner>,
    /// Task 14：現行 worker 的 TX 入口（`tx_ledger_gauge()` 用）。
    current_tx: Arc<Mutex<Option<TxWriterHandle>>>,
    /// P6 Task 6：每個 epoch 一條 human TX pump（07 D-15(5)）。
    pumps: HashMap<u64, sw_core::human_console::human_tx::HumanTxPump>,
    /// P6 Task 9：ConsoleHub（`ActorRig::new_with_hub`）。
    hub: Option<Arc<sw_core::human_console::hub::HubHandle>>,
    /// P6 Task 9／10：RPC thread 預建、等待 `ConsoleAdopt` 的 PtyPair。
    pending_pty: Arc<Mutex<HashMap<u64, sw_pal::PtyPair>>>,
    /// 與 actor 共用的命令登錄表（op runner 的 abort META 寫入權）。
    registry: Arc<CommandRegistry>,
    /// 測試用：在 BeginDrain 前後暫停 actor，建立可控的 data lane backlog。
    drain_pause: Arc<Mutex<Option<DrainPauseState>>>,
    /// transition 實際輸出的 HumanTx effect 對應 guard，依 effect 順序轉交給 pump。
    prepared_human_guards: VecDeque<sw_core::uart_bridge::HumanInFlightGuard>,
    /// h4t：`ActorRig` 收尾時設定；`Effect::Schedule` 的輪詢 thread 看到後結束（FakeClock 不再推進時不會永遠輪詢）。
    closed: Arc<AtomicBool>,
    /// 每次開埠附帶 internal primary console（`ActorRig::with_internal_primary`）；`None` 為沒有 hub。
    primary_fake: Option<sw_pal::fakes::console::FakeConsoleFactory>,
    internal_primary: Arc<AtomicBool>,
    /// issue 503：actor 送往 console 的顯示內容（client_id, 文字），不論該 console 有沒有 hub 端點。
    console_display: Arc<Mutex<Vec<(String, String)>>>,
}

struct DrainPauseState {
    before_entered: Sender<()>,
    resume_before: Receiver<()>,
    after_entered: Sender<()>,
    resume_after: Receiver<()>,
}

pub struct DrainPauseHandle {
    pub before_entered: Receiver<()>,
    pub resume_before: Sender<()>,
    pub after_entered: Receiver<()>,
    pub resume_after: Sender<()>,
}

pub struct EventPauseHandle {
    pub entered: Receiver<()>,
    pub resume: Sender<()>,
}

impl Drop for EventPauseHandle {
    fn drop(&mut self) {
        let _ = self.resume.try_send(());
    }
}

impl Drop for DrainPauseHandle {
    fn drop(&mut self) {
        let _ = self.resume_before.try_send(());
        let _ = self.resume_after.try_send(());
    }
}

impl RigExec {
    /// P6 Task 9：reader 的 hub tap（未接 hub 時 `None`）。
    fn hub_tap(&self) -> Option<sw_core::human_console::hub::HubTap> {
        self.hub.as_ref().map(|h| h.tap())
    }

    /// 正式 daemon 開埠時預建的 internal primary console（見 `ActorRig::with_internal_primary`）。
    fn internal_primary_pty(&self, epoch: u64) -> Option<sw_core::session_core::PtyInfo> {
        if !self.internal_primary.load(Ordering::SeqCst) {
            return None;
        }
        let client_id = format!("internal-primary-{epoch}");
        let io = sw_pal::fakes::console::FakeIo::unbounded();
        io.reference().set_client_id(&client_id);
        let pair = self.primary_fake.as_ref().expect("internal primary 需要 hub").pty_pair_from(io);
        // 與 `attach_pty_console` 的遞增 token 分開，不會相撞。
        let token = (1 << 32) + epoch;
        let slave_path = pair.slave_path.clone();
        self.pending_pty.lock().unwrap().insert(token, pair);
        Some(sw_core::session_core::PtyInfo { token, slave_path, client_id })
    }
}

/// 測試用 nonce（8 位 hex；每次呼叫遞增，對應 Python `uuid4().hex[:8]`）。
fn rig_nonce() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0x5eed_0000);
    format!("{:08x}", NEXT.fetch_add(1, Ordering::Relaxed) & 0xffff_ffff)
}

impl EffectExecutor for RigExec {
    fn dispatch_gate(&self) -> Option<Arc<sw_core::uart_bridge::ActorDispatchGate>> {
        Some(self.rx.actor_dispatch_gate())
    }

    fn prepare_effects(&mut self, effects: &[Effect]) {
        debug_assert!(self.prepared_human_guards.is_empty());
        self.rx.dispatch_before_guard_registration_hook_for_test();
        for effect in effects {
            if matches!(effect, Effect::HumanTx { .. }) {
                self.prepared_human_guards
                    .push_back(self.rx.begin_human_tx_effect());
            }
        }
    }

    fn finish_event(&mut self) {
        self.prepared_human_guards.clear();
    }

    fn execute(&mut self, e: Effect, tx: &sw_core::mailbox::ControlSender, safety: &sw_core::mailbox::ControlSender) {
        match e {
            Effect::WatchBindConsole { receipt, .. } => {
                // sans-IO 執行器沒有實體 hub；真實關閉回條由 daemon loopback 回歸驗證。
                let _ = receipt.try_send(None);
            }
            Effect::Reply(reply, result) => {
                let _ = reply.try_send(result);
            }
            Effect::OpenBridge {
                dev,
                cfg,
                precheck_holders: _,
                password_regex,
                unlock_env,
            } => {
                // 測試 executor 與 production 一樣，在 reader 啟動前安裝 actor 傳入的 profile matcher。
                self.rx
                    .set_password_prompt_matcher(password_regex, unlock_env);
                let result = match self.serial.open_exclusive(&dev, &cfg) {
                    Ok(handle) => {
                        let epoch = self.epochs.next();
                        let worker = IoWorker::start(
                            handle,
                            IoWorkerArgs {
                                com: "COM0".into(),
                                epoch,
                                wal: self.wal.clone(),
                                rx: self.rx.clone(),
                                fence: self.fence.clone(),
                                sentinel: None,
                                sentinel_keepalive: None,
                                data: self.data.clone(),
                                control: tx.clone(),
                                clock: self.clock.clone(),
                                hub: self.hub_tap(),
                            },
                        );
                        Ok(OpenedBridge {
                            epoch,
                            worker,
                            real_path: dev.0.clone(),
                            sentinel: self.internal_primary_pty(epoch),
                            console_endpoint: None,
                            rx: self.rx.clone(),
                        })
                    }
                    Err(OpenError::Held(holder)) => Err(OpenFailure::Held(holder)),
                    Err(OpenError::AccessDenied { holder, .. }) => {
                        Err(OpenFailure::AccessDenied(holder))
                    }
                    Err(OpenError::NotFound(_)) => Err(OpenFailure::NotFound),
                    Err(OpenError::Other(error)) => Err(OpenFailure::Other(error)),
                };
                let _ = tx.send(ControlEvent::BridgeOpened {
                    epoch_hint: 0,
                    result,
                });
            }
            Effect::AdoptBridge { epoch, worker, .. } => {
                *self.current_tx.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(worker.tx().clone());
                self.workers.insert(epoch, worker);
            }
            Effect::WalMeta { cmd_id, meta } => {
                let _ = self.wal.append(WalAppendReq {
                    com: "COM0",
                    dir: "META",
                    source: "system",
                    payload: &[],
                    cmd_id: cmd_id.as_deref(),
                    loss_flag: false,
                    meta: Some(meta),
                });
            }
            Effect::Persist { commit_id, delta } => {
                let result = self.state.apply(delta);
                let _ = tx.send(ControlEvent::StateCommitted { commit_id, result });
            }
            Effect::Warn(msg) => {
                self.stderr
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(msg);
            }
            Effect::Notify(_) | Effect::PublishBinding { .. } => {}
            Effect::RetryProfileAttach { .. } => {
                panic!("catalog 重試必須由具備 SessionManager 的測試台驗證");
            }
            Effect::Reattach { by_id, real_path } => {
                // 測試替身無 manager 再解析：直接回送 DeviceAttached（等同無 pin、非 fallback）。
                let _ = tx.send(ControlEvent::DeviceAttached { by_id, real_path });
            }
            // 測試替身無 manager 保管帳本（S2-PAR-wp510r R3 的帳本效果由 ManagerRig／ServiceRig 驗）。
            Effect::ClaimCustody { .. }
            | Effect::ClaimForStop { .. }
            | Effect::ClaimOffered { .. }
            | Effect::ClaimByIdForRelease { .. } => {}
            Effect::Schedule { at, ev } => {
                // 以 FakeClock 到期後投遞（測試替身；期限一律依 monotonic）。測試決定性（二）：投遞 thread 是靜止判定
                // 的單位，停放期限＝`at`；假時鐘推過 `at` 之後到送出 Timer 之前算忙。等待改為訂閱時鐘推進
                //（`FakeClock::advance` 通知），不再以固定 1 ms 輪詢；收尾旗標以 50 ms 切片檢查（安全網）。
                let clock = self.clock.clone();
                let tx = tx.clone();
                let closed = Arc::clone(&self.closed);
                let advanced = clock.subscribe();
                let unit = clock.settle_tracker().unit("rig Schedule");
                std::thread::spawn(move || {
                    let _bound = unit.bind();
                    while clock.mono_ns() < at {
                        if closed.load(Ordering::Acquire) {
                            return;
                        }
                        let _park = settle::park(ParkSpec::new("rig Schedule 等期限").wake_at(at));
                        let _ = advanced.recv_timeout(Duration::from_millis(50));
                    }
                    let _ = tx.send(ControlEvent::Timer(ev));
                });
            }
            Effect::BeginDrain { stop_id, epoch } => {
                // h4t：與產品 executor 一致（`session_manager.rs` 的 `BeginDrain`）：排空的 epoch 卸除其 OpRunner，
                // op lane 在跑完已收到的工作後結束；否則單一測試反覆 attach／release 時每輪留下兩條 op lane thread。
                self.runners.remove(&epoch);
                if let Some(pump) = self.pumps.remove(&epoch) {
                    pump.stop();
                }
                let pause = self
                    .drain_pause
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if let Some(pause) = pause.as_ref() {
                    let _ = pause.before_entered.send(());
                    // T3：測試刻意停住 actor；放行之前不計入靜止。
                    settle::stall_until_ready("rig BeginDrain 暫停（前）", &pause.resume_before);
                    let _ = pause.resume_before.recv();
                }
                if let Some(worker) = self.workers.remove(&epoch) {
                    worker.finish_async(stop_id, safety.clone());
                }
                if let Some(pause) = pause {
                    let _ = pause.after_entered.send(());
                    settle::stall_until_ready("rig BeginDrain 暫停（後）", &pause.resume_after);
                    let _ = pause.resume_after.recv();
                }
            }
            Effect::StartLogin {
                epoch,
                fsm_gen,
                plan,
            } => {
                // Task 13 Step 0：login FSM 於獨立 thread 執行（替身 OpRunner）；TX 一律經該 epoch 的 TxWriter。
                if matches!(
                    plan,
                    sw_core::login_fsm::LoginPlan::None
                        | sw_core::login_fsm::LoginPlan::CredentialsUnresolved { .. }
                ) {
                    return;
                }
                let Some(worker) = self.workers.get(&epoch) else {
                    return;
                };
                let handle = worker.tx().clone();
                let rx = self.rx.clone();
                let clock = self.clock.clone();
                let profile = self.profile.clone();
                let env = self.env.clone();
                let control = tx.clone();
                // 測試決定性（二）：login 替身 thread 是靜止判定的單位；送出 LoginFinished 之後才結束。
                let unit = clock.settle_tracker().unit("rig StartLogin");
                std::thread::spawn(move || {
                    let _bound = unit.bind();
                    let send = sw_core::login_fsm::login_tx_sender(
                        handle,
                        epoch,
                        0,
                        fsm_gen,
                    );
                    let nonce = rig_nonce;
                    let audit_secret_tx = |_secret_len: usize| true;
                    // P7 Task 3：LoginIo 增 cancel／class（Task 7 起由 OpRunner 依 run 種類決定 class）。
                    let cancel = sw_core::uart_bridge::RunCancel::new(&rx);
                    let io = sw_core::login_fsm::LoginIo {
                        rx: &rx,
                        tx: &send,
                        clock: &*clock,
                        nonce: &nonce,
                        audit_secret_tx: &audit_secret_tx,
                        cancel: &cancel,
                        class: sw_core::tx_writer::TxClass::LoginProbe,
                    };
                    let Some(result) =
                        sw_core::login_fsm::run_login_plan(&io, &profile, &plan, &*env)
                    else {
                        return;
                    };
                    let (wm_epoch, wm_seq) = rx.watermark();
                    let _ = control.send(ControlEvent::LoginFinished {
                        epoch,
                        fsm_gen,
                        result,
                        after_rx_seq: (wm_epoch == epoch).then_some(wm_seq),
                    });
                });
            }
            Effect::StartOp { grant, spec } => {
                // Task 14：op 於該 epoch 的 OpRunner thread 執行（TX 一律經該 epoch 的 TxWriter）。
                let epoch = grant.epoch;
                if !self.runners.contains_key(&epoch) {
                    let Some(worker) = self.workers.get(&epoch) else {
                        let _ = tx.send(ControlEvent::OpFinished {
                            op_id: grant.op_id,
                            epoch,
                            outcome: OpOutcome::SendFailed,
                            after_rx_seq: None,
                        });
                        return;
                    };
                    let runner = OpRunner::spawn(OpCtx {
                        com: "COM0".into(),
                        sid: String::new(),
                        profile: self.profile.clone(),
                        patterns: sw_core::template_patterns::TemplatePatterns::for_template(
                            &self.profile.template,
                        ),
                        rx: self.rx.clone(),
                        tx: worker.tx().clone(),
                        wal: self.wal.clone(),
                        clock: self.clock.clone(),
                        control: tx.clone(),
                        rng: Arc::new(|buf: &mut [u8]| {
                            for (i, b) in buf.iter_mut().enumerate() {
                                *b = i as u8;
                            }
                        }),
                        registry: self.registry.clone(),
                    });
                    self.runners.insert(epoch, runner);
                }
                if let Some(runner) = self.runners.get(&epoch) {
                    runner.run(grant, spec);
                }
            }
            Effect::SettleTx { epoch, op_id } => {
                if let Some(worker) = self.workers.get(&epoch) {
                    let _ = worker.tx().settle(op_id);
                }
            }
            // P6 Task 9：console I/O 效果交給 hub（未接 hub 時忽略）；LeaseIndex 屬 SessionManager（06 T15）。
            Effect::ConsoleOut { client_id, item } => {
                if let sw_core::human_console::out_ring::OutItem::Display { bytes, .. } = &item {
                    self.console_display
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((client_id.clone(), String::from_utf8_lossy(bytes).into_owned()));
                }
                if let Some(hub) = self.hub.as_ref() {
                    hub.out(client_id, item);
                }
            }
            // issue 484：世代已發布，喚醒 hub 重取快照（未接 hub 時忽略）。
            Effect::WakeConsoleHub => {
                if let Some(hub) = self.hub.as_ref() {
                    hub.waker.wake();
                }
            }
            Effect::ConsoleClose { client_id } => {
                if let Some(hub) = self.hub.as_ref() {
                    hub.close(&client_id);
                }
            }
            Effect::ConsoleStopSerial => {
                if let Some(hub) = self.hub.as_ref() { hub.stop_serial(); }
            }
            Effect::ConsoleCloseAll => {
                if let Some(hub) = self.hub.as_ref() {
                    hub.close_all();
                }
            }
            Effect::ConsoleCloseAllExcept { keep } => {
                if let Some(hub) = self.hub.as_ref() {
                    hub.close_all_except(&keep);
                }
            }
            Effect::ConsoleInputBarrier { token } => {
                if !self.hub.as_ref().is_some_and(|hub| hub.input_barrier(token)) {
                    let _ = self.data.try_send(DataEvent::ConsoleInputBarrier {
                        token,
                        dropped: Vec::new(),
                    });
                }
            }
            Effect::ConsoleAdopt {
                token,
                client_id,
                client_lifetime,
                label,
                ..
            } => {
                let pair = self.pending_pty.lock().unwrap().remove(&token);
                if let (Some(hub), Some(pair)) = (self.hub.as_ref(), pair) {
                    if hub
                        .cmd
                        .try_send(sw_core::human_console::hub::HubCmd::AdoptPty {
                            client_id,
                            client_lifetime,
                            label,
                            pair,
                            close_generation: hub.close_generation(),
                        })
                        .is_ok()
                    {
                        hub.waker.wake();
                    }
                }
            }
            Effect::ConsoleDiscard { token } => {
                self.pending_pty.lock().unwrap().remove(&token);
            }
            Effect::LeaseIndex(_) => {}
            // P6 Task 6（07 D-15(5)）：交給 per-epoch pump（try_send，actor 永不阻塞）。
            Effect::HumanTx {
                tag,
                permit,
                payload,
            } => {
                self.rx.human_tx_before_effect_hook_for_test();
                let in_flight = self
                    .prepared_human_guards
                    .pop_front()
                    .expect("Effect::HumanTx 缺少 dispatch 實際輸出建立的 in-flight guard");
                let epoch = permit.epoch;
                if !self.pumps.contains_key(&epoch) {
                    if let Some(worker) = self.workers.get(&epoch) {
                        let pump = sw_core::human_console::human_tx::HumanTxPump::spawn(
                            "COM0",
                            worker.tx().clone(),
                            Arc::clone(&self.rx),
                            tx.clone(),
                        );
                        self.pumps.insert(epoch, pump);
                    }
                }
                let refused = match self.pumps.get(&epoch) {
                    Some(pump) => pump
                        .try_submit(tag.clone(), permit.clone(), payload, in_flight)
                        .is_err(),
                    None => {
                        drop(in_flight);
                        true
                    }
                };
                if refused {
                    let report = sw_core::tx_writer::TxReport {
                        op_id: permit.op_id,
                        epoch,
                        result: sw_pal::traits::TxResult {
                            outcome: sw_pal::traits::TxOutcome::NotSubmitted,
                            error: None,
                        },
                        wal: None,
                        reject: None,
                    };
                    let _ = tx.try_send(ControlEvent::HumanTxCompleted { tag, report });
                }
            }
            Effect::SessionEvent(_) | Effect::PrepareSessionEvent(_) | Effect::PollCustody { .. } => {}
            // S2-PAR-wp510r R5：ActorRig 不驅動 OD-63 佔位的 W1（佔位測試走 ManagerRig／ServiceRig）。
            Effect::PrepareHandoffWorker
            | Effect::OpenPlaceholderRaw { .. }
            | Effect::RetirePlaceholder { .. }
            | Effect::DiscardHandoffWorker { .. } => {}
        }
    }
}

/// 真 actor thread 的測試驅動（Task 13 Step 0）：`SessionActor`＋`IoWorker`＋FakeSerial＋FakeWalFs＋FakeClock＋FakeStateStore。
pub struct ActorRig {
    pub dev: FakeDevice,
    pub clock: Arc<FakeClock>,
    pub state_store: FakeStateStore,
    pub env: Arc<FakeEnv>,
    /// Task 14：TX fence（`quiet_active` 等斷言用）。
    pub fence: Arc<Fence>,
    /// Task 14：RX 視窗（`screen` 等斷言用）。
    pub rx: Arc<RxShared>,
    profile: SessionProfile,
    current_tx: Arc<Mutex<Option<TxWriterHandle>>>,
    wal: Arc<WalWriter>,
    wfs: Arc<FakeWalFs>,
    /// 供案例以完成事件同步，避免輪詢命令狀態。
    pub reg: Arc<CommandRegistry>,
    stderr: Arc<Mutex<Vec<String>>>,
    files: Arc<Mutex<BTreeMap<String, String>>>,
    drain_pause: Arc<Mutex<Option<DrainPauseState>>>,
    actor: ActorHandle,
    /// P6 Task 9：附 hub 時的 PTY 替身工廠與待 adopt 的 PtyPair（executor 的 `pending_pty`）。
    hub_fake: Option<sw_pal::fakes::console::FakeConsoleFactory>,
    pending_pty: Arc<Mutex<HashMap<u64, sw_pal::PtyPair>>>,
    next_token: std::sync::atomic::AtomicU64,
    /// 測試決定性（二）T2：本測試台已完成的同步請求數（[`RigDeadline`] 的進展鍵扣除測試台自己的輪詢）。
    own_requests: std::sync::atomic::AtomicU64,
    /// h4t：收尾旗標（與 `RigExec::closed` 共用）。
    closed: Arc<AtomicBool>,
    /// h4t：ConsoleHub 控制代碼（與 executor 共用）；hub thread 只有 `shutdown()` 會結束，drop 不會。
    hub: Option<Arc<sw_core::human_console::hub::HubHandle>>,
    /// `with_internal_primary`：開關（與 executor 共用）與目前有人開著的 PTY 路徑。
    internal_primary: Arc<AtomicBool>,
    held_ptys: Mutex<std::collections::HashSet<String>>,
    console_display: Arc<Mutex<Vec<(String, String)>>>,
}

/// h4t 測試台收尾的等待上限（安全網，不是判定依據）：對單一 actor 送出 `Shutdown` 的上限。
const RIG_TEARDOWN_SEND: Duration = Duration::from_millis(200);
/// h4t：收尾的總等待上限。正常收尾只要數毫秒到數十毫秒；刻意卡住的情境只會吃滿這一次
/// （`teardown_manager` 的產品停止序與補送 `Shutdown` 共用同一個期限，不會每個階段各吃一次）。
const RIG_TEARDOWN_WAIT: Duration = Duration::from_secs(1);
/// h4t：呼叫端（測試 thread 的 Drop）最多等 helper thread 收尾多久。正常收尾只要數毫秒到數十毫秒；
/// 刻意卡住的情境（關閉失敗、在途開埠不回）不讓測試多等一整個 [`RIG_TEARDOWN_WAIT`]：呼叫端先放手，
/// helper 在背景用自己的期限收完（至多再多活 [`RIG_TEARDOWN_WAIT`]）。
const RIG_TEARDOWN_CALLER_WAIT: Duration = Duration::from_millis(300);

/// h4t：讓 `ActorHandle` 的 actor thread 結束（送 `ControlEvent::Shutdown`，等 thread 結束）。
///
/// actor thread 自己持有 mailbox 的 sender 副本，所以 handle 被 drop 後 mailbox 不會斷線；只有 `Shutdown`
/// 走完 `begin_stop(Shutdown)` → `shutdown_complete()` 才會結束，這時 executor 一併被 drop，
/// op lane、rx reader、console hub、human-tx pump 才會隨之結束。
///
/// 可在 unwind 中呼叫：不 panic、每一步有上限；回傳 thread 是否已結束（false 表示 actor 卡住，會留下 thread）。
pub fn teardown_actor(actor: &ActorHandle) -> bool {
    if actor.join.is_finished() {
        return true;
    }
    let deadline = Instant::now() + RIG_TEARDOWN_WAIT;
    let (reply, _reply_rx) = bounded(1);
    // 送不出（lane 滿、actor 已停）就直接等 thread 結束，不重試。
    let _ = actor
        .control
        .send_timeout(ControlEvent::Shutdown { reply }, RIG_TEARDOWN_SEND);
    while !actor.join.is_finished() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

impl Drop for ActorRig {
    fn drop(&mut self) {
        // 整段以 catch_unwind 隔離：任何 panic 都不得從 Drop 逸出（可能正在 unwind，逸出會 abort 整個 test binary）。
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // 先讓 Schedule 輪詢 thread 結束（FakeClock 不會再被推進）。
            self.closed.store(true, Ordering::Release);
            if !teardown_actor(&self.actor) {
                // 留下的 thread 由量測腳本觀察；這裡只報告。
                eprintln!(
                    "h4t: [{}] ActorRig 收尾逾時（actor 未在 {RIG_TEARDOWN_WAIT:?} 內結束）",
                    rig_test_name()
                );
            }
            // actor 的 Shutdown 會先對 hub 送 close-all；hub 之後才 shutdown，順序與產品停止序一致。
            if let Some(hub) = self.hub.as_ref() {
                teardown_hub(hub);
            }
        }));
    }
}

/// h4t：目前測試的名稱（診斷訊息用；libtest 以測試名稱命名測試 thread）。
fn rig_test_name() -> String {
    std::thread::current().name().unwrap_or("?").to_string()
}

/// h4t：讓 ConsoleHub thread 結束（`shutdown()` 後等它自行離開主迴圈；等待有上限，不得 panic）。
pub fn teardown_hub(hub: &sw_core::human_console::hub::HubHandle) {
    hub.shutdown();
    let deadline = Instant::now() + RIG_TEARDOWN_WAIT;
    while !hub.status.exited.load(Ordering::Acquire) {
        if Instant::now() >= deadline {
            eprintln!(
                "h4t: [{}] ConsoleHub 收尾逾時（hub 未在 {RIG_TEARDOWN_WAIT:?} 內結束）",
                rig_test_name()
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// 測試決定性（二）T2：無進展停滯上限須 ≥ 10 秒；插樁下大視窗正規掃描單次可逾 5 秒，故設 30 秒。
pub const RIG_WAIT: Duration = Duration::from_secs(30);
/// [`RigDeadline`] 讀取進展鍵、以及同步請求等待回覆的切片長度。
const RIG_PROGRESS_POLL: Duration = Duration::from_millis(20);

/// 測試決定性（二）T2：ActorRig 同步等待（請求回覆、`wait_*`）的實時安全網。
///
/// 自最後一次觀察到進展起算 [`RIG_WAIT`]，總計以 [`SETTLE_HARD_LIMIT`] 為限：注入延遲（T4）下 actor 逐筆消化積壓時
/// 不會被誤判為卡住；真的卡住（[`RIG_WAIT`] 內完全沒有進展）仍在原上限失敗。進展見 [`ActorRig::progress_key`]。
struct RigDeadline {
    hard: Instant,
    deadline: Instant,
    checked: Option<Instant>,
    last: Option<Vec<u64>>,
}

impl RigDeadline {
    fn new() -> RigDeadline {
        let now = Instant::now();
        RigDeadline {
            hard: now + SETTLE_HARD_LIMIT.max(RIG_WAIT),
            deadline: now + RIG_WAIT,
            checked: None,
            last: None,
        }
    }

    /// 進展停滯超過 [`RIG_WAIT`]（或總計超過硬上限）時回 `true`。進展鍵每 [`RIG_PROGRESS_POLL`] 最多讀一次；
    /// 判定逾時之前一律重讀一次，最後一個切片內的進展不會漏看。
    fn expired(&mut self, h: &ActorRig) -> bool {
        let now = Instant::now();
        let stale = self
            .checked
            .is_none_or(|at| now.duration_since(at) >= RIG_PROGRESS_POLL);
        if stale || now >= self.deadline {
            self.checked = Some(now);
            let key = h.progress_key();
            if self.last.as_ref() != Some(&key) {
                self.last = Some(key);
                self.deadline = (now + RIG_WAIT).min(self.hard);
            }
        }
        now >= self.deadline
    }
}

/// `Debug` 輸出的前 `limit` 個位元組（不切斷 UTF-8 字元）；超過上限即中止格式化，大型請求也只付出固定成本。
fn debug_prefix(value: &impl std::fmt::Debug, limit: usize) -> String {
    struct Prefix {
        out: String,
        limit: usize,
    }
    impl std::fmt::Write for Prefix {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            for ch in s.chars() {
                if self.out.len() + ch.len_utf8() > self.limit {
                    return Err(std::fmt::Error);
                }
                self.out.push(ch);
            }
            Ok(())
        }
    }
    let mut prefix = Prefix {
        out: String::new(),
        limit,
    };
    let _ = std::fmt::write(&mut prefix, format_args!("{value:?}"));
    prefix.out
}

/// 「之後所有 WAL 寫入失敗」的失敗次數（FakeWalFs 逐筆預排；`usize::MAX` 會預配置到 OOM）。
const WAL_FAIL_FOREVER: usize = 4096;

impl ActorRig {
    /// 以 profiles YAML 建立 actor（尚未 attach；bridge 未開）。
    pub fn new(profile_yaml: &str) -> ActorRig {
        ActorRig::new_with(profile_yaml, |_| {})
    }

    /// 使用只由測試明確推進的時鐘，避免非同步等待自行改變時間。
    pub fn new_with_controlled_clock(profile_yaml: &str) -> ActorRig {
        Self::new_inner_with_clock(
            profile_yaml,
            |_| {},
            false,
            sw_core::capture::BackgroundIndex::new(),
            67_108_864,
            FakeClock::at(0, 0),
        )
    }

    /// 以公式 Q 驗證靜置機制的測試台：以 override 明確注入該 profile 的公式值
    /// （`line_quiet::quiet_ns_for_uart`；0.5.2 起與產品值相同）。
    /// 取自產品碼的值請用 [`ActorRig::product_line_quiet_controlled`]。
    pub fn formula_line_quiet(profile_yaml: &str) -> ActorRig {
        let rig = Self::new(profile_yaml);
        rig.rx.set_line_quiet_override_for_test(Some(formula_line_quiet_ns(profile_yaml)));
        rig
    }

    /// 注入公式 Q，且時鐘只由測試明確推進（threaded FakeClock）。
    ///
    /// `formula_line_quiet` 以非 threaded 的 `FakeClock::new()` 建構：該時鐘的 `wait_until_or_cancel` 在
    /// RX 於 5 ms 實時內未到時，會每片自行推進 10 ms，使「時鐘等於起點」這類精確斷言在高負載下偶發落空
    /// （h4c6c 歸因：`bc22_h4_excluded_self_test_does_not_wait_for_q` 的差值只出現 10／20 ms，從無 Q）。
    /// 需要精確證明「排除路徑沒有時間消耗」的測試改用本 helper。
    pub fn formula_line_quiet_controlled(profile_yaml: &str) -> ActorRig {
        let rig = Self::new_with_controlled_clock(profile_yaml);
        rig.rx.set_line_quiet_override_for_test(Some(formula_line_quiet_ns(profile_yaml)));
        rig
    }

    /// 產品值測試台：不設任何靜置覆寫，Q 取自產品碼（0.5.1 為 0；0.5.2 起為公式值，BC-30），
    /// 時鐘只由測試明確推進（threaded FakeClock，起點 0）。
    pub fn product_line_quiet_controlled(profile_yaml: &str) -> ActorRig {
        let rig = Self::new_with_controlled_clock(profile_yaml);
        rig.rx.set_line_quiet_override_for_test(None);
        rig
    }

    /// P6 Task 9：附 ConsoleHub（PTY 替身工廠）的 actor rig。
    pub fn new_with_hub(profile_yaml: &str) -> ActorRig {
        ActorRig::new_inner(
            profile_yaml,
            |_| {},
            true,
            sw_core::capture::BackgroundIndex::new(),
            67_108_864,
        )
    }

    /// 0.5.3 D2：附 ConsoleHub 並注入共用的 background capture 索引（落地檔目錄掛在索引上）。
    pub fn new_with_hub_and_bg_index(
        profile_yaml: &str,
        bg_index: Arc<sw_core::capture::BackgroundIndex>,
    ) -> ActorRig {
        ActorRig::new_inner(profile_yaml, |_| {}, true, bg_index, 67_108_864)
    }

    /// issue 355 D10：附 ConsoleHub（reader 的 RX 經 hub 送到 console）且時鐘只由測試推進的 actor rig。
    pub fn new_with_hub_controlled_clock(profile_yaml: &str) -> ActorRig {
        Self::new_inner_with_clock(
            profile_yaml,
            |_| {},
            true,
            sw_core::capture::BackgroundIndex::new(),
            67_108_864,
            FakeClock::at(0, 0),
        )
    }

    /// BC-22 h2：自訂 WAL 輪替門檻的 actor rig，用於測試跨輪替與多頁查證範圍重建。
    pub fn new_with_wal_rotate(profile_yaml: &str, rotate_bytes: u64) -> ActorRig {
        ActorRig::new_inner(
            profile_yaml,
            |_| {},
            false,
            sw_core::capture::BackgroundIndex::new(),
            rotate_bytes,
        )
    }

    /// 與正式 daemon 相同的 console 組成：每次開埠附一個沒有人開著的 internal primary console，持有者掃描只看得到
    /// `attach_pty_console` 掛上的 PTY。須在 attach 之前呼叫（`ActorRig::new_with_hub*`）。
    pub fn with_internal_primary(self) -> ActorRig {
        self.internal_primary.store(true, Ordering::SeqCst);
        self.hub_fake.as_ref().expect("ActorRig::new_with_hub 才有 hub").set_held(Some(Default::default()));
        self
    }

    /// P6 Task 9：以 `SessionRequest::ConsoleAttach` 掛上 PTY 替身 console（executor 經 `ConsoleAdopt` 交給 hub）。
    pub fn attach_pty_console(&self, cid: &str) -> sw_pal::fakes::console::FakeConsoleRef {
        let fake = self
            .hub_fake
            .as_ref()
            .expect("ActorRig::new_with_hub 才有 hub");
        let io = sw_pal::fakes::console::FakeIo::unbounded();
        let r = io.reference();
        r.set_client_id(cid);
        let pair = fake.pty_pair_from(io);
        let slave_path = pair.slave_path.clone();
        if self.internal_primary.load(Ordering::SeqCst) {
            let mut held = self.held_ptys.lock().unwrap();
            held.insert(slave_path.clone());
            fake.set_held(Some(held.clone()));
        }
        let token = self.next_token.fetch_add(1, Ordering::SeqCst) + 1;
        self.pending_pty.lock().unwrap().insert(token, pair);
        let resp = self.request(SessionRequest::ConsoleAttach {
            label: None,
            pty: Some(sw_core::session_core::PtyInfo {
                token,
                slave_path,
                client_id: cid.to_string(),
            }),
        });
        assert_eq!(
            resp.get("ok"),
            Some(&PyValue::Bool(true)),
            "console attach：{resp:?}"
        );
        r
    }

    /// 同 `new`，但在 actor 啟動前可調整 `SessionCore`（Task 14：capture env、self-test 觀測注入）。
    pub fn new_with(profile_yaml: &str, setup: impl FnOnce(&mut SessionCore)) -> ActorRig {
        ActorRig::new_inner(
            profile_yaml,
            setup,
            false,
            sw_core::capture::BackgroundIndex::new(),
            67_108_864,
        )
    }

    /// 同 `new_with_controlled_clock`，但在 actor 啟動前可調整 `SessionCore`（issue 326：掛 `last_error` 觀察者）。
    pub fn new_with_controlled_clock_and(
        profile_yaml: &str,
        setup: impl FnOnce(&mut SessionCore),
    ) -> ActorRig {
        Self::new_inner_with_clock(
            profile_yaml,
            setup,
            false,
            sw_core::capture::BackgroundIndex::new(),
            67_108_864,
            FakeClock::at(0, 0),
        )
    }

    /// 同 `new_with`，並注入共用的 background capture 索引（審查 F28：全域上限）。
    pub fn new_with_bg_index(
        profile_yaml: &str,
        setup: impl FnOnce(&mut SessionCore),
        bg_index: Arc<sw_core::capture::BackgroundIndex>,
    ) -> ActorRig {
        ActorRig::new_inner(profile_yaml, setup, false, bg_index, 67_108_864)
    }

    fn new_inner(
        profile_yaml: &str,
        setup: impl FnOnce(&mut SessionCore),
        with_hub: bool,
        bg_index: Arc<sw_core::capture::BackgroundIndex>,
        rotate_bytes: u64,
    ) -> ActorRig {
        Self::new_inner_with_clock(profile_yaml, setup, with_hub, bg_index, rotate_bytes, FakeClock::new())
    }

    fn new_inner_with_clock(
        profile_yaml: &str,
        setup: impl FnOnce(&mut SessionCore),
        with_hub: bool,
        bg_index: Arc<sw_core::capture::BackgroundIndex>,
        rotate_bytes: u64,
        clock: Arc<FakeClock>,
    ) -> ActorRig {
        Self::new_inner_with_clock_and_wal(profile_yaml, setup, with_hub, bg_index, rotate_bytes, clock, None)
    }

    /// C6：正式 actor／reader／hub，只替換 WAL 目的地與 UART／console。
    pub fn c6_counting_rig(native_dir: Option<PathBuf>) -> ActorRig {
        Self::new_inner_with_clock_and_wal(SHELL_PROFILE, |_| {}, true,
            sw_core::capture::BackgroundIndex::new(), u64::MAX, FakeClock::at(0, 0), native_dir)
    }

    pub fn c6_wal_failures(&self) -> u64 { self.wal.health().write_failures }

    pub fn c6_holders(&self, opened: bool) {
        self.hub_fake.as_ref().unwrap().set_held(if opened { None } else { Some(Default::default()) });
    }

    pub fn c6_fail_wal_write(&self) {
        self.wfs.fail_next_writes(&self.wal.wal_path(), 2,
            sw_pal::PalError::plain(sw_pal::PalErrorKind::Io, "C6 注入 WAL 寫入失敗"));
    }

    /// C6：不發 RPC、不掃檔，只讀計數；呼叫端先等正式路徑靜止。
    pub fn c6_counts(&self) -> ([u64; 5], u64, u64) {
        (self.wfs.take_query_counts(), self.wal.current_seq(),
         self.hub.as_ref().unwrap().status.c6_rx_wakes.load(Ordering::Relaxed))
    }

    pub fn c6_hub_activity(&self) -> (u64, u64) {
        let status = &self.hub.as_ref().unwrap().status;
        (status.c6_rx_batches.load(Ordering::Relaxed), status.loops.load(Ordering::Relaxed))
    }

    fn new_inner_with_clock_and_wal(
        profile_yaml: &str, setup: impl FnOnce(&mut SessionCore), with_hub: bool,
        bg_index: Arc<sw_core::capture::BackgroundIndex>, rotate_bytes: u64,
        clock: Arc<FakeClock>, native_dir: Option<PathBuf>,
    ) -> ActorRig {
        // T1：測試執行緒每次推進假時鐘之前都先等到靜止；刻意不等者用 `advance_now` 並註明窗口由什麼保證。
        clock.settle_on_advance();
        let profile = profile_of(profile_yaml);
        let fence = Fence::new();
        let reg = CommandRegistry::new();
        let wfs = FakeWalFs::new();
        let wal = Arc::new(WalWriter::open(
            WalConfig {
                dir: native_dir.clone().unwrap_or_else(|| PathBuf::from("/fake/wal")),
                rotate_bytes,
            },
            if native_dir.is_some() { Arc::new(sw_pal::wal_fs::NativeWalFs) as Arc<dyn sw_pal::wal_fs::WalFs> } else { wfs.clone() },
            clock.clone(),
        ));
        let fanout = WalHealthFanout::new();
        fanout.register(fence.clone());
        wal.set_health_sink(fanout);
        let rx = RxShared::new(131_072, clock.mono_ns());
        rx.set_line_quiet_override_for_test(Some(0));
        rx.set_human_prompt_regex_for_test(&profile.template.prompt_regex);
        let epochs = EpochAllocator::new();
        let serial = FakeSerialBackend::new();
        let dev = serial.add_device(REAL_PATH);
        let env = Arc::new(FakeEnv::default());
        let files: Arc<Mutex<BTreeMap<String, String>>> = Arc::new(Mutex::new(BTreeMap::new()));
        let files_for_read = Arc::clone(&files);
        let input_epoch_pub = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let deps = CoreDeps {
            fence: fence.clone(),
            registry: reg.clone(),
            wal: wal.clone(),
            rx: rx.clone(),
            epochs: epochs.clone(),
            wall_iso: Arc::new(|| "wall-rig".to_string()),
            rng: Arc::new(|buf: &mut [u8]| {
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = i as u8;
                }
            }),
            env: env.clone(),
            read_env_file: Arc::new(move |p: &str| -> Option<std::io::Result<String>> {
                files_for_read
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(p)
                    .map(|t| Ok(t.clone()))
            }),
            input_epoch_pub: input_epoch_pub.clone(),
            bg_index,
            unconfirmed_closes: sw_core::session_core::UnconfirmedCloses::new(),
        };
        let exec_profile = profile.clone();
        let rig_profile = exec_profile.clone();
        let mut core = SessionCore::new(profile, "yaml-target", deps);
        // actor 測試也只從假拓樸取得通知 busid。
        core.set_usb_topology(std::sync::Arc::new(sw_pal::fakes::usb::FakeUsb(None)));
        setup(&mut core);
        let current_tx: Arc<Mutex<Option<TxWriterHandle>>> = Arc::new(Mutex::new(None));
        let mailbox = Mailbox::new(256, 1024);
        let data = mailbox.data_sender();
        let pending_pty: Arc<Mutex<HashMap<u64, sw_pal::PtyPair>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (hub_fake, hub) = if with_hub {
            let fake = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty);
            let platform = sw_pal::fakes::platform::platform()
                .console(Arc::new(fake.clone()))
                .clock(clock.clone())
                .build();
            let hub = sw_core::human_console::hub::spawn_hub(
                "COM0".into(),
                &platform,
                mailbox.control_sender(),
                mailbox.data_sender(),
                clock.clone(),
                input_epoch_pub.clone(),
            );
            (Some(fake), Some(Arc::new(hub)))
        } else {
            (None, None)
        };
        let rig_hub = hub.clone();
        let internal_primary = Arc::new(AtomicBool::new(false));
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let state_store = FakeStateStore::new();
        let drain_pause = Arc::new(Mutex::new(None));
        let rig_fence = fence.clone();
        let rig_rx = rx.clone();
        let closed = Arc::new(AtomicBool::new(false));
        let console_display = Arc::new(Mutex::new(Vec::new()));
        let exec = RigExec {
            serial,
            wal: wal.clone(),
            rx,
            fence,
            epochs,
            clock: clock.clone(),
            data,
            stderr: stderr.clone(),
            state: state_store.clone(),
            workers: HashMap::new(),
            profile: exec_profile,
            env: env.clone(),
            runners: HashMap::new(),
            current_tx: current_tx.clone(),
            pumps: HashMap::new(),
            hub,
            pending_pty: pending_pty.clone(),
            registry: reg.clone(),
            drain_pause: drain_pause.clone(),
            prepared_human_guards: VecDeque::new(),
            closed: closed.clone(),
            primary_fake: hub_fake.clone(),
            internal_primary: internal_primary.clone(),
            console_display: console_display.clone(),
        };
        let actor = spawn_actor(core, mailbox, Box::new(exec), clock.clone());
        ActorRig {
            dev,
            clock,
            state_store,
            env,
            fence: rig_fence,
            rx: rig_rx,
            profile: rig_profile,
            current_tx,
            wal,
            wfs,
            reg,
            stderr,
            files,
            drain_pause,
            actor,
            hub_fake,
            pending_pty,
            next_token: std::sync::atomic::AtomicU64::new(0),
            own_requests: std::sync::atomic::AtomicU64::new(0),
            closed,
            hub: rig_hub,
            internal_primary,
            held_ptys: Mutex::new(std::collections::HashSet::new()),
            console_display,
        }
    }

    /// issue 503：actor 送往各 console 的顯示文字（依序）。
    pub fn console_display(&self) -> Vec<(String, String)> {
        self.console_display.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 測試用：暫停下一次 BeginDrain 效果前後的 actor，便於填入已讀 RX backlog。
    pub fn pause_next_begin_drain(&self) -> DrainPauseHandle {
        let (before_entered_tx, before_entered) = bounded(1);
        let (resume_before, resume_before_rx) = bounded(1);
        let (after_entered_tx, after_entered) = bounded(1);
        let (resume_after, resume_after_rx) = bounded(1);
        *self.drain_pause.lock().unwrap_or_else(|e| e.into_inner()) = Some(DrainPauseState {
            before_entered: before_entered_tx,
            resume_before: resume_before_rx,
            after_entered: after_entered_tx,
            resume_after: resume_after_rx,
        });
        DrainPauseHandle {
            before_entered,
            resume_before,
            after_entered,
            resume_after,
        }
    }

    /// 測試用：目前 data lane 內等待 dispatch 的項目數。
    pub fn data_backlog(&self) -> usize {
        self.actor.data_observer.len()
    }

    /// 測試用：目前 safety lane 內等待 dispatch 的項目數。
    pub fn safety_backlog(&self) -> usize {
        self.actor.safety_observer.len()
    }

    /// 測試用：暫停下一筆指定標籤事件的 dispatch。
    pub fn pause_before_event(&self, label: &'static str) -> EventPauseHandle {
        let (entered, resume) = self.actor.probe.pause_before_next(label);
        EventPauseHandle { entered, resume }
    }

    /// 設定 process env（`resolve_session_auth` 讀取；attach／recover 時重新解析）。
    pub fn set_env(&self, key: &str, value: &str) {
        self.env
            .vars
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), value.to_string());
    }

    /// 設定 env 檔內容（路徑需與 profile 的 `env_file` 相同）。
    pub fn set_env_file(&self, path: &str, text: &str) {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.to_string(), text.to_string());
    }

    /// 推進 FakeClock（每 1 s 步長投遞一次 `ControlEvent::Tick`），最後以同步 RPC 收斂。
    ///
    /// 測試決定性（二）T1：每一步推進之前、全部推進之後都等到靜止（actor、reader、TX、op lane 等都停在等待點），
    /// 假時間不會跑在處理之前。
    pub fn advance(&self, d: Duration) {
        let mut left = d;
        while left > Duration::ZERO {
            let step = left.min(Duration::from_secs(1));
            left -= step;
            self.clock.settle("ActorRig::advance 推進前");
            self.clock.advance(step);
            let _ = self.actor.control.send(ControlEvent::Tick);
        }
        self.clock.settle("ActorRig::advance 推進後");
        let _ = self.get_state();
    }

    /// 注入 RX 並等待讀取執行緒消化（reader 非同步；時間戳以注入當下的 FakeClock 為準）。
    ///
    /// 測試決定性（二）T1／T5：注入前等到靜止；注入後以靜止判定（reader 已讀完並交付、actor 已處理）取代固定 30 ms。
    pub fn inject_rx(&self, bytes: &[u8]) {
        self.clock.settle("ActorRig::inject_rx 注入前");
        self.dev.push_rx(bytes);
        self.clock.settle("ActorRig::inject_rx 注入後");
    }

    /// 等到靜止（T1）：測試自行推進假時鐘或注入 RX 之前呼叫。
    pub fn settle(&self, what: &str) {
        self.clock.settle(what);
    }

    /// 注入 RX 並以 reader 累計位元組數與 evaluator snapshot 檢查進度作為 processed barrier。
    pub fn inject_rx_processed(&self, bytes: &[u8]) {
        let (checks, _) = self.rx.snapshot_wait_progress_for_test();
        let base = self.rx.snapshot_len();
        self.inject_rx_reader_processed(bytes);
        let expected_end =
            base.saturating_add(String::from_utf8_lossy(bytes).chars().count() as u64);
        let checked = self.wait_slices(|slice| {
            self.rx.wait_for_snapshot_wait_progress_for_test(checks, expected_end, slice)
        });
        assert!(checked, "evaluator 未檢查注入後的 RX snapshot：expected_end={expected_end}, progress={:?}, rx_end={}", self.rx.snapshot_wait_progress_for_test(), self.rx.snapshot_len());
    }

    /// 注入 RX 並等待 reader 已追加完整資料；用於 evaluator 暫停期間安排晚到 RX。
    ///
    /// 測試決定性（二）T1：注入前等到靜止（刻意停住的執行緒不計入，T3）；注入後等 reader 的明確事件。
    pub fn inject_rx_reader_processed(&self, bytes: &[u8]) {
        self.clock.settle("ActorRig::inject_rx_reader_processed 注入前");
        let expected = self.rx.total_bytes().saturating_add(bytes.len() as u64);
        let expected_window_end = self
            .rx
            .snapshot_len()
            .saturating_add(String::from_utf8_lossy(bytes).chars().count() as u64);
        self.dev.push_rx(bytes);
        let published = self.wait_slices(|slice| {
            self.rx
                .wait_for_reader_snapshot_for_test(expected, expected_window_end, slice)
        });
        assert!(
            published,
            "RX reader 未完成原始 byte 計數與視窗追加：total={expected}, end={expected_window_end}"
        );
    }

    /// 讓之後所有 WAL 寫入失敗（磁碟滿替身；Review Focus 3）。
    pub fn fail_wal_writes(&self, err: PalError) {
        self.wfs
            .fail_next_writes(&self.wal.wal_path(), WAL_FAIL_FOREVER, err);
    }

    /// 讓之後所有 mirror 寫入失敗，保留 WAL 主檔寫入能力（BC-22 列 149）。
    pub fn fail_mirror_writes(&self, err: PalError) {
        self.wfs
            .fail_next_writes(&self.wal.mirror_path(), WAL_FAIL_FOREVER, err);
    }

    /// 只讓下一筆 WAL append 失敗，供暫時健康狀態回復的交錯測試使用。
    pub fn fail_next_wal_write(&self, err: PalError) {
        // WalWriter 首次失敗會關閉並重開 handle 重試；兩次失敗才代表同一 append 失敗。
        self.wfs.fail_next_writes(&self.wal.wal_path(), 2, err);
    }

    /// 暫停下一筆 WAL append 的成功寫入點，供 actor 與 reader 交錯測試使用。
    pub fn pause_next_wal_write_for_test(&self) -> WalWritePause {
        self.wfs.pause_after_next_write(&self.wal.wal_path())
    }

    /// 直接追加測試用 WAL 記錄，以驗證 WAL health sink 的失敗與恢復通知。
    pub fn append_wal_for_test(&self, dir: &str, source: &str, payload: &[u8]) -> bool {
        self.wal
            .append(WalAppendReq {
                com: "COM0",
                dir,
                source,
                payload,
                cmd_id: None,
                loss_flag: false,
                meta: Some(PyDict::new()),
            })
            .ok
    }

    /// WAL 累計寫入失敗次數（`WalWriter::health().write_failures`；Review Focus 3 同步點）。
    pub fn wal_write_failures(&self) -> u64 {
        self.wal.health().write_failures
    }

    /// Task 12b：WAL 健康快照（`healthy` 等斷言用）。
    pub fn wal_health(&self) -> sw_core::wal::WalHealth {
        self.wal.health()
    }

    /// 0.5.3 D2：`wal.reset`（`WalWriter::reset`；service 的 `wal.reset` RPC 只呼叫這一個）。
    pub fn wal_reset_for_test(&self) {
        self.wal.reset().expect("wal.reset");
    }

    /// 0.5.3 D2：本測試台的命令登錄表（掛上落地檔目錄、查 stdout 的落地狀態）。
    pub fn registry_for_test(&self) -> Arc<CommandRegistry> {
        self.reg.clone()
    }

    /// Task 12b：actor 事件延遲探針（test-fakes）。
    pub fn actor_probe(&self) -> Arc<sw_core::actor::ActorLatencyProbe> {
        self.actor.probe.clone()
    }

    /// P6 Task 9：ConsoleHub 狀態快照（需以 `ActorRig::new_with_hub` 建立）。
    pub fn hub_status(&self) -> Arc<sw_core::human_console::hub::HubStatus> {
        self.hub
            .as_ref()
            .expect("ActorRig::new_with_hub 才有 hub")
            .status
            .clone()
    }

    /// issue 484：戳醒 hub 並等它重新停放。hub 的喚醒 fd 可能殘留先前事件留下的一次喚醒（已被同一輪處理掉的事件再喚醒一次），
    /// 測試在要觀察「世代改變之後沒有任何喚醒」之前先用它排空，避免殘留喚醒在世代改變之後才被消化、替 hub 重取快照。
    pub fn flush_hub_wakes(&self) {
        let hub = self.hub.as_ref().expect("ActorRig::new_with_hub 才有 hub");
        for _ in 0..3 {
            hub.waker.wake();
            self.settle("hub 喚醒已排空");
        }
    }

    /// Task 12b：actor data lane 的送出端（滿載測試直接注入 RX chunk）。
    pub fn data_sender(&self) -> sw_core::mailbox::DataSender {
        self.actor.data.clone()
    }

    /// Task 14：直接投遞 control 事件（例如另一路徑的 `DeviceAttached`）。
    pub fn send_control(&self, ev: ControlEvent) {
        let _ = self.actor.control.send(ev);
    }

    /// P8 Task 8：現行 bridge 的 TxWriter handle（模擬 FlashCoordinator 經 `tx_for` 送 FlashProbe／Flash TX）。
    pub fn tx_handle(&self) -> TxWriterHandle {
        self.current_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("尚未開出 bridge")
    }

    /// 回傳此測試 session 實際解析出的逾時救援鍵清單。
    pub fn timeout_recovery_keys(&self) -> &[sw_proto::config_types::TimeoutRecoveryKey] {
        &self.profile.template.timeout_recovery_keys
    }

    /// 建立直接呼叫 OpRunner `send` 測試入口所需的正式 OpCtx。
    pub fn op_ctx_for_test(&self) -> sw_core::op_runner::OpCtx {
        sw_core::op_runner::OpCtx {
            com: "COM0".into(),
            sid: "actor-rig".into(),
            profile: self.profile.clone(),
            patterns: sw_core::template_patterns::TemplatePatterns::for_template(
                &self.profile.template,
            ),
            rx: self.rx.clone(),
            tx: self.tx_handle(),
            wal: self.wal.clone(),
            clock: self.clock.clone(),
            control: self.actor.control.clone(),
            rng: Arc::new(|buf: &mut [u8]| {
                for (index, byte) in buf.iter_mut().enumerate() {
                    *byte = index as u8;
                }
            }),
            registry: self.reg.clone(),
        }
    }

    /// Task 14（R1-F8）：現行 worker 的 TX 帳本 gauge。
    pub fn tx_ledger_gauge(&self) -> TxLedgerGauge {
        self.current_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|handle| handle.ledger_gauge())
            .expect("尚未開出 bridge")
    }

    /// Task 14：WAL 全部紀錄（dict）。
    pub fn wal_all_rows(&self) -> Vec<PyDict> {
        self.wal_rows()
    }

    /// Task 14：以 RPC 等待條件成立（每輪送一次 GetState，讓 actor 處理積壓事件）。
    pub fn wait_for(&self, what: &str, mut cond: impl FnMut(&ActorRig) -> bool) {
        let mut deadline = RigDeadline::new();
        loop {
            let _ = self.get_state();
            if cond(self) {
                return;
            }
            assert!(!deadline.expired(self), "等待逾時：{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// 反覆以短切片呼叫 `wait`（回傳是否已成立）；實時安全網同 `wait_*`，自最後一次進展起算（T2）。大段 RX 分多批交付，
    /// 注入延遲下整段需要的時間會超過 [`RIG_WAIT`]，但每一批都是進展。
    fn wait_slices(&self, mut wait: impl FnMut(Duration) -> bool) -> bool {
        let mut deadline = RigDeadline::new();
        while !wait(RIG_PROGRESS_POLL) {
            if deadline.expired(self) {
                return wait(Duration::ZERO);
            }
        }
        true
    }

    /// 等產品端送來的明確事件；實時安全網同 `wait_*`，自最後一次進展起算（T2）。
    pub fn recv_progress<T>(
        &self,
        rx: &crossbeam_channel::Receiver<T>,
    ) -> Result<T, crossbeam_channel::RecvTimeoutError> {
        let mut deadline = RigDeadline::new();
        loop {
            match rx.recv_timeout(RIG_PROGRESS_POLL) {
                Err(crossbeam_channel::RecvTimeoutError::Timeout) if !deadline.expired(self) => {}
                result => return result,
            }
        }
    }

    /// 只送 `DeviceAttached`，不等 READY。
    pub fn attach(self) -> ActorRig {
        let _ = self.actor.control.send(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        });
        self
    }

    /// attach 並以 FakeDevice 回應 login probe（`\n`→prompt）與 nonce 探針（回顯 nonce＋prompt）直到 READY。
    pub fn ready(self) -> ActorRig {
        self.dev.on_tx_reply(b"\n", b"root@t:/# ");
        self.dev.on_tx_match(
            r"__READY__[0-9a-f]+",
            Box::new(|line: &[u8]| {
                let text = String::from_utf8_lossy(line).into_owned();
                let token = text
                    .split("__READY__")
                    .nth(1)
                    .unwrap_or("")
                    .chars()
                    .take_while(|c| c.is_ascii_hexdigit())
                    .collect::<String>();
                if let Some(marker_nonce) = text
                    .split_once("&& printf '\\n__SW_ST_%s_OK__\\n' '")
                    .and_then(|(_, rest)| rest.split('\'').next())
                {
                    let expected = format!(
                        "( echo __READY__{token} ) && printf '\\n__SW_ST_%s_OK__\\n' '{marker_nonce}'"
                    );
                    if token.len() == 8 && marker_nonce.len() == 32 && text.contains(&expected) {
                        return format!(
                            "__READY__{token}\r\n__SW_ST_{marker_nonce}_OK__\r\nroot@t:/# "
                        )
                        .into_bytes();
                    }
                }
                format!("__READY__{token}\r\nroot@t:/# ").into_bytes()
            }),
        );
        let rig = self.attach();
        rig.wait_state("READY");
        rig
    }

    /// 使用指定 prompt 回應 attach 與 READY probe，供 prefix 型 profile 的 actor 測試使用。
    pub fn ready_with_prompt(self, prompt: &[u8]) -> ActorRig {
        let prompt = String::from_utf8_lossy(prompt).into_owned();
        let prompt_for_reply = prompt.clone();
        self.dev.on_tx_reply(b"\n", prompt.as_bytes());
        self.dev.on_tx_match(
            r"__READY__[0-9a-f]+",
            Box::new(move |line: &[u8]| {
                let text = String::from_utf8_lossy(line).into_owned();
                let token = text
                    .split("__READY__")
                    .nth(1)
                    .unwrap_or("")
                    .chars()
                    .take_while(|c| c.is_ascii_hexdigit())
                    .collect::<String>();
                if let Some(marker_nonce) = text
                    .split_once("&& printf '\\n__SW_ST_%s_OK__\\n' '")
                    .and_then(|(_, rest)| rest.split('\'').next())
                {
                    let expected = format!(
                        "( echo __READY__{token} ) && printf '\\n__SW_ST_%s_OK__\\n' '{marker_nonce}'"
                    );
                    if token.len() == 8 && marker_nonce.len() == 32 && text.contains(&expected) {
                        return format!(
                            "__READY__{token}\r\n__SW_ST_{marker_nonce}_OK__\r\n{prompt_for_reply}"
                        )
                        .into_bytes();
                    }
                }
                format!("__READY__{token}\r\n{prompt_for_reply}").into_bytes()
            }),
        );
        let rig = self.attach();
        rig.wait_state("READY");
        rig.wait_for("指定 READY prompt 已由 RX reader 追加", |h| {
            let text = h.rx.snapshot_from(0).text;
            text.contains("__READY__") && text.ends_with(&prompt)
        });
        rig
    }

    /// 送出 agent 命令（預設 `agent_submit`）；回傳 `cmd_id`。
    pub fn submit_ok(&self, cmd: &str) -> String {
        self.submit_with(cmd, |_| {})
    }

    /// 送出 agent 命令並允許調整 `SubmitReq`；回傳 `cmd_id`。
    pub fn submit_with(&self, cmd: &str, f: impl FnOnce(&mut SubmitReq)) -> String {
        let mut req = agent_submit(cmd);
        f(&mut req);
        let resp = self.request(SessionRequest::Submit(req));
        assert_eq!(
            resp.get("ok"),
            Some(&PyValue::Bool(true)),
            "submit 應成功：{resp:?}"
        );
        resp.get("cmd_id")
            .and_then(|v| v.as_str())
            .expect("submit 回應應含 cmd_id")
            .to_string()
    }

    /// 等命令進入 `running`。
    pub fn wait_running(&self, cmd_id: &str) {
        let mut deadline = RigDeadline::new();
        loop {
            let cur = self.command_get(cmd_id);
            if cur.get("status").and_then(|v| v.as_str()) == Some("running") {
                return;
            }
            assert!(
                !deadline.expired(self),
                "等待 {cmd_id} running 逾時：{cur:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// 等命令完成（紀錄出現 `done_at`），回傳 `command` dict。
    pub fn wait_done(&self, cmd_id: &str) -> PyDict {
        let mut deadline = RigDeadline::new();
        loop {
            let cur = self.command_get(cmd_id);
            if cur
                .get("done_at")
                .is_some_and(|v| !matches!(v, PyValue::Null))
            {
                return cur;
            }
            assert!(!deadline.expired(self), "等待 {cmd_id} 完成逾時：{cur:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// 同步 RPC（逾時或 actor 停止即 panic）。
    ///
    /// 測試決定性（二）T2：lane 選擇與錯誤訊息同 `ActorHandle::request`；實時安全網改為 [`RigDeadline`]（自最後一次
    /// 進展起算 [`RIG_WAIT`]），注入延遲（T4）下排在積壓事件之後的請求不會被誤判為逾時。
    pub fn request(&self, req: SessionRequest) -> PyDict {
        let label = debug_prefix(&req, 240);
        match self.request_until_stalled(req) {
            Ok(d) => d,
            Err(message) => panic!(
                "session RPC 失敗：{}；{}",
                message,
                self.progress_diag(&label)
            ),
        }
    }

    fn request_until_stalled(&self, req: SessionRequest) -> Result<PyDict, String> {
        use crossbeam_channel::{RecvTimeoutError, SendTimeoutError};
        let (reply, rx) = bounded(1);
        let sender = if matches!(
            &req,
            SessionRequest::Release { .. } | SessionRequest::ReleaseWithAck { .. }
        ) {
            &self.actor.safety
        } else {
            &self.actor.control
        };
        let mut deadline = RigDeadline::new();
        let mut event = ControlEvent::Request { req, reply };
        loop {
            match sender.send_timeout(event, RIG_PROGRESS_POLL) {
                Ok(()) => break,
                Err(SendTimeoutError::Timeout(back)) => {
                    if deadline.expired(self) {
                        return Err("internal timeout".to_string());
                    }
                    event = back;
                }
                Err(SendTimeoutError::Disconnected(_)) => {
                    return Err("session actor stopped".to_string());
                }
            }
        }
        loop {
            match rx.recv_timeout(RIG_PROGRESS_POLL) {
                Ok(result) => {
                    self.own_requests.fetch_add(1, Ordering::SeqCst);
                    return result.map_err(|e| e.message);
                }
                Err(RecvTimeoutError::Timeout) => {
                    if deadline.expired(self) {
                        return Err("internal timeout".to_string());
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    // 同 `ActorHandle::request`：回覆通道斷線而 actor 正在結束時，短暫等它結束再判定。
                    let until = Instant::now() + Duration::from_millis(500);
                    while !self.actor.join.is_finished() && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    return Err(if self.actor.join.is_finished() {
                        "session actor stopped".to_string()
                    } else {
                        "internal timeout".to_string()
                    });
                }
            }
        }
    }

    /// [`RigDeadline`] 的進展鍵：假時鐘、actor 已分派的事件數（`Request` 扣除本測試台自己完成的同步請求，輪詢本身
    /// 不算進展）、RX 交付與 op 完成數、假裝置的 TX／RX 位元組數、WAL 序號。任一變動即視為仍有進展。
    fn progress_key(&self) -> Vec<u64> {
        let probe = &self.actor.probe;
        let mut key = vec![
            self.clock.mono_ns(),
            probe.data_items(),
            probe.op_finished_count(),
            self.dev.tx_len() as u64,
            self.dev.rx_bytes_read() as u64,
            self.wal.current_seq(),
        ];
        for label in ["Timer", "Tick", "Control", "Release", "WorkerStopped", "Shutdown"] {
            key.push(probe.entries(label).len() as u64);
        }
        let requests = probe.entries("Request").len() as u64;
        key.push(requests.wrapping_sub(self.own_requests.load(Ordering::SeqCst)));
        key
    }

    /// issue 351 的失敗診斷：同步 RPC 在 `RIG_WAIT` 內沒有回覆時，附上請求、假時鐘與 actor 的處理進度，
    /// 供區分「actor 卡在某個屏障或等待」與「主機飽和、actor 沒有被排程」。只讀短暫持有的鎖；
    /// `sleeps` 用 `try_lock`，避免測試正持有它凍結時鐘時診斷本身卡住。
    pub fn progress_diag(&self, request: &str) -> String {
        let probe = &self.actor.probe;
        let sleeps = match self.clock.sleeps.try_lock() {
            Ok(sleeps) => format!("{}", sleeps.len()),
            Err(_) => "被持有（時鐘凍結中）".to_string(),
        };
        let labels = [
            "Request", "Timer", "Tick", "Control", "Release", "WorkerStopped", "Shutdown",
        ]
        .iter()
        .map(|label| format!("{label}={}", probe.entries(label).len()))
        .collect::<Vec<_>>()
        .join(",");
        format!(
            "診斷：等待={request}；clock_ns={}；fake_sleeps={sleeps}；data_items={}；op_finished={}；\
             last_rx_dispatched={:?}；已分派事件 {labels}",
            self.clock.mono_ns(),
            probe.data_items(),
            probe.op_finished_count(),
            probe.last_rx_dispatched(),
        )
    }

    /// 非同步 RPC：回傳接收端（之後以 `try_recv`／`recv_timeout` 取回）。
    pub fn request_async(&self, req: SessionRequest) -> Receiver<Result<PyDict, PyErr>> {
        let (tx, rx) = bounded::<Result<PyDict, PyErr>>(1);
        let sender = if matches!(&req, SessionRequest::Release { .. }) {
            &self.actor.safety
        } else {
            &self.actor.control
        };
        let _ = sender.send(ControlEvent::Request { req, reply: tx });
        rx
    }

    /// `session` 子 dict（02 §6.1 欄位＋SC-04 兩欄）。
    pub fn get_state(&self) -> PyDict {
        let resp = self.request(SessionRequest::GetState);
        match resp.get("session") {
            Some(PyValue::Dict(s)) => s.clone(),
            other => panic!("GetState 回應應含 session dict，實際 {other:?}"),
        }
    }

    /// `command.get` 等價查詢（命令登錄表）。
    pub fn command_get(&self, id: &str) -> PyDict {
        self.reg
            .get(id)
            .unwrap_or_else(|| panic!("找不到命令 {id}"))
    }

    pub fn wal_rows(&self) -> Vec<PyDict> {
        let bytes = self.wfs.contents(&self.wal.wal_path()).unwrap_or_default();
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| match loads(l).expect("WAL 行應為合法 JSON") {
                PyValue::Dict(d) => d,
                other => panic!("WAL 行應為 object，實際 {other:?}"),
            })
            .collect()
    }

    /// WAL 內所有 `dir == "TX"` 紀錄的原始 payload（base64 解碼後）。
    pub fn wal_tx_payloads(&self) -> Vec<Vec<u8>> {
        self.wal_rows()
            .into_iter()
            .filter(|r| r.get("dir").and_then(|v| v.as_str()) == Some("TX"))
            .map(|r| {
                let b64 = r.get("payload_b64").and_then(|v| v.as_str()).unwrap_or("");
                b64_decode(b64)
            })
            .collect()
    }

    /// WAL 內 `dir == "META"` 紀錄的 `meta` 物件。
    pub fn wal_meta_events(&self) -> Vec<PyDict> {
        self.wal_rows()
            .into_iter()
            .filter(|r| r.get("dir").and_then(|v| v.as_str()) == Some("META"))
            .filter_map(|r| match r.get("meta") {
                Some(PyValue::Dict(m)) => Some(m.clone()),
                _ => None,
            })
            .collect()
    }

    /// `raw.mirror.log` 現行檔位元組內容。
    pub fn wal_mirror_bytes(&self) -> Vec<u8> {
        self.wfs.contents(&self.wal.mirror_path()).unwrap_or_default()
    }

    /// 現行 WAL 檔案的第一筆 `seq`（`WalWriter::available_from_seq()`）。
    pub fn wal_available_from_seq(&self) -> Option<i128> {
        self.wal.available_from_seq()
    }

    /// 分頁讀取現行 WAL（`WalWriter::tail_raw_with_meta()`）。
    pub fn wal_tail_raw_with_meta(
        &self,
        from_seq: Option<i128>,
        com: Option<&str>,
        limit: i128,
    ) -> sw_pal::PalResult<(Vec<PyDict>, bool)> {
        self.wal.tail_raw_with_meta(from_seq, com, limit)
    }

    /// WAL 目錄下已輪替出的 `raw.wal.ndjson.<ts>` 歸檔路徑（依檔名排序）。
    pub fn wal_archive_paths(&self) -> Vec<PathBuf> {
        let dir = self
            .wal
            .wal_path()
            .parent()
            .expect("WAL 路徑應有父目錄")
            .to_path_buf();
        let mut archives: Vec<PathBuf> = self
            .wfs
            .list_dir(&dir)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("raw.wal.ndjson."))
            })
            .collect();
        archives.sort();
        archives
    }

    /// 讀取指定 WAL 檔案（現行或歸檔）的所有 JSON 紀錄。
    pub fn wal_rows_at_path(&self, path: &Path) -> Vec<PyDict> {
        let bytes = self.wfs.contents(path).unwrap_or_default();
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| match loads(l).expect("WAL 行應為合法 JSON") {
                PyValue::Dict(d) => d,
                other => panic!("WAL 行應為 object，實際 {other:?}"),
            })
            .collect()
    }

    /// daemon stderr WARNING（`Effect::Warn`）收集結果。
    pub fn stderr_lines(&self) -> Vec<String> {
        self.stderr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 等 `session.state` 變為 `s`（逾時 panic，訊息含目前狀態）。
    pub fn wait_state(&self, s: &str) {
        let mut deadline = RigDeadline::new();
        loop {
            let cur = self
                .get_state()
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if cur == s {
                return;
            }
            assert!(
                !deadline.expired(self),
                "等待 state={s} 逾時（目前 {cur}）"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

// ===========================================================================
// P5-T16：SessionManager 測試支援（ManagerRig、RigSerial、RigFs；plan 06 Task 16 Step 0）。
//
// `ManagerRig` 以真的 `SessionManager::new` 組裝（不起 daemon、不碰 OS）：
// - 序列埠：`RigSerial` 包住 `FakeSerialBackend`，記錄 open／close 時序（`events()`）、open 次數，
//   並提供 `block_open` 閘門（plan「FakeSerial::block_open」）；open 以**真實路徑**鍵控（by-id 本身不進入 open）。
// - 檔案系統：`RigFs` 記憶體版 `FsOps`（state.json 寫入次數、一次性寫入失敗），避免依賴 P4 的 MemFs 寫入路徑。
// - UART 獨占診斷與 console 工廠：固定回傳無持有者（測試只需要 PTY 形式）。
// ===========================================================================

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Condvar;

use sw_core::session_manager::{ManagerDeps, SessionManager};
use sw_core::state_store::{load_state, LoadedState, StateStore};
use sw_pal::traits::{
    CancelToken, CloseImpl, CloseReceipt, CloseToken, ConsoleTransportFactory, DeviceInfo, FsOps,
    FsRead, HolderReport, HolderScanStatus, IoWaker, PalErrorKind, PalResult, ReadOutcome,
    SerialHandle, SerialReader, SerialWriter, SubmitGate, TxResult, UartExclusive,
};
use sw_pal::ConsoleKind;

/// 管理者測試的 state.json 路徑（只存在於 RigFs）。
pub const STATE_PATH: &str = "/fake/state/state.json";
/// 管理者測試的 WAL 目錄（只存在於 FakeWalFs）。
const RIG_WAL_DIR: &str = "/fake/wal";
/// 管理者測試用模板：`prpl-template`（prpl，prompt `root@prpl:`）、`others-template`（passthrough，SC-35 等價）、`t`（shell，prompt `root@t:`）。
const MANAGER_TEMPLATES: &str = "profiles:\n  prpl-template:\n    platform: prpl\n    prompt_regex: '(?m)^root@prpl:.*# '\n    timeout_s: 2.0\n  others-template:\n    platform: passthrough\n    prompt_regex: '.*'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n";
/// 一般 RPC 與 `wait_until` 無進展停滯上限（真實時間；對齊 T2 的 [`RIG_WAIT`]＝30 秒，避免插樁慢機誤逾時）。
pub const RIG_RPC_TIMEOUT: Duration = RIG_WAIT;

/// YAML：`MANAGER_TEMPLATES` 加上給定的 target 列（`{...}` 行內字典字串）；無 target 時省略 `targets:`。
pub fn manager_yaml(targets: &[&str]) -> String {
    let mut s = MANAGER_TEMPLATES.to_string();
    if !targets.is_empty() {
        s.push_str("targets:\n");
        for t in targets {
            s.push_str(&format!("  - {t}\n"));
        }
    }
    s
}

/// `state.json` 內容中是否含有指定字串（PyValue 遞迴搜尋）。
pub fn has_str(v: &PyValue, needle: &str) -> bool {
    match v {
        PyValue::Str(s) => s == needle,
        PyValue::List(l) => l.iter().any(|x| has_str(x, needle)),
        PyValue::Dict(d) => d.0.values().any(|x| has_str(x, needle)),
        _ => false,
    }
}

/// PyDict 字串欄位（不存在或非字串回 None）。
pub fn s_of(d: &PyDict, key: &str) -> Option<String> {
    d.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

/// 一次等待中，假時鐘前進多少以內算是進展（產品最長的期限為 30 秒，取其兩倍）。
const FAKE_PROGRESS_BUDGET_NS: u64 = 60_000_000_000;

/// [`wait_until`] 的進展觀察點（測試決定性（二）T2）：WAL 序號、落盤次數、序列埠替身的開關次數與假時鐘。
/// 自推時鐘下的登入流程只靠時間一小步一小步前進，注入延遲或主機忙時每一步都要等 actor，固定的實時上限會在流程
/// 仍在前進時先到；時鐘也可能被自由推進，所以只在 [`FAKE_PROGRESS_BUDGET_NS`] 之內算進展。
struct ManagerProgress {
    clock: Arc<FakeClock>,
    wal: Arc<WalWriter>,
    fs: Arc<RigFs>,
    serial: Arc<RigSerial>,
}

impl ManagerProgress {
    /// 登記本執行緒建立的 rig；回傳值由 rig 持有。
    fn track(
        clock: &Arc<FakeClock>,
        wal: &Arc<WalWriter>,
        fs: &Arc<RigFs>,
        serial: &Arc<RigSerial>,
    ) -> Arc<ManagerProgress> {
        let progress = Arc::new(ManagerProgress {
            clock: clock.clone(),
            wal: wal.clone(),
            fs: fs.clone(),
            serial: serial.clone(),
        });
        MANAGER_PROGRESS.with(|rigs| rigs.borrow_mut().push(Arc::downgrade(&progress)));
        progress
    }

    fn key(&self) -> [u64; 3] {
        let writes = self.fs.writes.lock().unwrap_or_else(|e| e.into_inner());
        [
            self.wal.current_seq(),
            writes.values().sum::<usize>() as u64,
            self.serial.events().len() as u64,
        ]
    }
}

thread_local! {
    /// 本測試執行緒建立、仍存活的 [`ManagerRig`]（[`wait_until`] 沒有 rig 參數；平行測試互不影響）。
    static MANAGER_PROGRESS: std::cell::RefCell<Vec<std::sync::Weak<ManagerProgress>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn manager_progress<T>(read: impl Fn(&ManagerProgress) -> T) -> Vec<T> {
    MANAGER_PROGRESS.with(|rigs| {
        let mut rigs = rigs.borrow_mut();
        rigs.retain(|rig| rig.strong_count() > 0);
        rigs.iter().filter_map(std::sync::Weak::upgrade).map(|rig| read(&rig)).collect()
    })
}

/// 反覆檢查直到條件成立（真實時間；逾時 panic 並附上描述）。上限自本執行緒的 [`ManagerRig`] 最後一次進展起算
/// （見 [`ManagerProgress`]），總計以 [`SETTLE_HARD_LIMIT`] 為限；沒有 rig 或沒有進展時仍在原上限失敗。
pub fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let started = Instant::now();
    let mut deadline = started + RIG_RPC_TIMEOUT;
    let clocks_at_start = manager_progress(|rig| rig.clock.mono_ns());
    let mut last = (manager_progress(ManagerProgress::key), clocks_at_start.clone());
    while !cond() {
        let clocks = manager_progress(|rig| rig.clock.mono_ns());
        let in_budget = clocks
            .iter()
            .zip(&clocks_at_start)
            .all(|(now, start)| now.saturating_sub(*start) <= FAKE_PROGRESS_BUDGET_NS);
        let seen = (manager_progress(ManagerProgress::key), clocks);
        if seen.0 != last.0 || (in_budget && seen.1 != last.1) {
            deadline = (Instant::now() + RIG_RPC_TIMEOUT).min(started + SETTLE_HARD_LIMIT);
            last = seen;
        }
        assert!(Instant::now() < deadline, "等待逾時：{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// shell target 的 login probe 與 ready_probe nonce 回應（與 `ActorRig::ready` 相同規則）。
pub fn install_shell_replies(dev: &FakeDevice) {
    dev.on_tx_reply(b"\n", b"root@t:/# ");
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect::<String>();
            let marker_nonce = text
                .split_once("&& printf '\\n__SW_ST_%s_OK__\\n' '")
                .and_then(|(_, rest)| rest.split('\'').next())
                .unwrap_or("");
            let expected = format!(
                "( echo __READY__{token} ) && printf '\\n__SW_ST_%s_OK__\\n' '{marker_nonce}'"
            );
            if token.len() == 8 && marker_nonce.len() == 32 && text.contains(&expected) {
                format!("__READY__{token}\r\n__SW_ST_{marker_nonce}_OK__\r\nroot@t:/# ")
                    .into_bytes()
            } else {
                format!("__READY__{token}\r\nroot@t:/# ").into_bytes()
            }
        }),
    );
}

fn rig_not_found() -> PalError {
    PalError::plain(PalErrorKind::NotFound, "No such file or directory")
}

/// 記憶體 `FsOps`：只實作 state.json 會用到的讀寫；寫入次數與一次性失敗可由測試觀測／注入。
#[derive(Default)]
pub struct RigFs {
    files: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    writes: Mutex<BTreeMap<PathBuf, usize>>,
    fail_next: Mutex<Option<PalError>>,
    /// 接續 `fail_next` 之後的連續失敗（錯誤、剩餘次數）；模擬持續 ENOSPC。
    fail_repeat: Mutex<Option<(PalError, usize)>>,
    before_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl RigFs {
    /// 下一次落盤前在鎖外暫停，供交接與 release 的確定性交錯使用。
    pub fn before_next_atomic_write(&self, hook: Box<dyn FnOnce() + Send>) {
        *self.before_write.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn new() -> Arc<RigFs> {
        Arc::new(RigFs::default())
    }

    /// 檔案目前內容（不存在回 None）。
    pub fn bytes(&self, path: &str) -> Option<Vec<u8>> {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(Path::new(path))
            .cloned()
    }

    /// 對指定路徑的成功 `atomic_write` 次數。
    pub fn write_count(&self, path: &str) -> usize {
        self.writes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(Path::new(path))
            .copied()
            .unwrap_or(0)
    }

    /// 下一次 `atomic_write` 失敗（一次性；state.json commit 失敗替身）。
    pub fn fail_next_atomic_write(&self, err: PalError) {
        *self.fail_next.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
    }

    /// 接下來連續 `n` 次 `atomic_write` 都以 `err` 失敗（持續 ENOSPC 替身）。
    pub fn fail_next_atomic_writes(&self, err: PalError, n: usize) {
        *self.fail_repeat.lock().unwrap_or_else(|e| e.into_inner()) = (n > 0).then_some((err, n));
    }
}

impl FsRead for RigFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(p)
            .cloned()
            .ok_or_else(rig_not_found)
    }

    fn exists(&self, p: &Path) -> bool {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(p)
    }

    fn is_dir(&self, _p: &Path) -> bool {
        false
    }

    fn is_file(&self, p: &Path) -> bool {
        self.exists(p)
    }

    fn list_dir(&self, _p: &Path) -> PalResult<Vec<String>> {
        Ok(Vec::new())
    }
}

impl FsOps for RigFs {
    fn atomic_write(&self, p: &Path, data: &[u8], _mode: Option<u32>) -> PalResult<()> {
        let hook = self
            .before_write
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(hook) = hook {
            hook();
        }
        if let Some(err) = self
            .fail_next
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            return Err(err);
        }
        {
            let mut repeat = self.fail_repeat.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((err, remaining)) = repeat.as_mut() {
                let err = err.clone();
                *remaining -= 1;
                if *remaining == 0 {
                    *repeat = None;
                }
                return Err(err);
            }
        }
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(p.to_path_buf(), data.to_vec());
        *self
            .writes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(p.to_path_buf())
            .or_insert(0) += 1;
        Ok(())
    }
}

/// 可注入掃描結果的獨占診斷（測試只需要 PTY 形式）。
pub struct RigExcl {
    reports: Arc<Mutex<BTreeMap<String, HolderReport>>>,
}

impl RigExcl {
    fn for_serial(serial: &RigSerial) -> Self {
        Self {
            reports: serial.probe_holders.clone(),
        }
    }
}

impl UartExclusive for RigExcl {
    fn probe_holders(&self, real_path: &str) -> HolderReport {
        self.reports
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(real_path)
            .cloned()
            .unwrap_or(HolderReport {
                pids: Vec::new(),
                holder_unknown: false,
                status: HolderScanStatus::Ok,
            })
    }
}

/// POSIX PTY 形式的 console 工廠（測試替身）。
pub struct RigConsole;

impl ConsoleTransportFactory for RigConsole {
    fn kind(&self) -> ConsoleKind {
        ConsoleKind::Pty
    }
}

/// 只用於 drop 的 reader／writer（`CloseToken::close` 需要實體；真正的 reader／writer 已由外層先行 drop）。
pub struct NoopReader;

impl SerialReader for NoopReader {
    fn read(
        &mut self,
        _buf: &mut [u8],
        _timeout: Option<Duration>,
    ) -> Result<ReadOutcome, ReadError> {
        unreachable!("NoopReader 只用於 drop")
    }
}

pub struct NoopWriter;

impl SerialWriter for NoopWriter {
    fn write_gated(
        &mut self,
        _data: &[u8],
        _cancel: &CancelToken,
        _gate: &dyn SubmitGate,
    ) -> TxResult {
        unreachable!("NoopWriter 只用於 drop")
    }
}

/// 記錄 close 時序；`excl_fail` 路徑的 close 回報 `excl_cleared:false`，並讓下一次 open 得 `Held`（外部持有者出現）。
struct LoggedClose {
    path: String,
    log: Arc<Mutex<Vec<String>>>,
    excl_fail: bool,
    held: Arc<Mutex<BTreeSet<String>>>,
    inner: CloseToken,
}

impl CloseImpl for LoggedClose {
    fn is_alive(&self) -> bool {
        self.inner.is_alive()
    }

    fn configure(&self, cfg: &SerialConfig) -> sw_pal::PalResult<()> {
        self.inner.configure(cfg)
    }

    fn close(self: Box<Self>) -> CloseReceipt {
        let me = *self;
        me.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("close:{}", me.path));
        let mut receipt = me.inner.close(Box::new(NoopReader), Box::new(NoopWriter));
        if me.excl_fail {
            receipt.excl_cleared = false;
            me.held
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(me.path.clone());
        }
        receipt
    }
}

struct RigHandle {
    inner: Box<dyn SerialHandle>,
    path: String,
    log: Arc<Mutex<Vec<String>>>,
    excl_fail: Arc<Mutex<BTreeSet<String>>>,
    held: Arc<Mutex<BTreeSet<String>>>,
}

impl SerialHandle for RigHandle {
    fn split(
        self: Box<Self>,
    ) -> (
        Box<dyn SerialReader>,
        Box<dyn SerialWriter>,
        Arc<dyn IoWaker>,
        CloseToken,
    ) {
        let me = *self;
        let (reader, writer, waker, token) = me.inner.split();
        let excl_fail = me
            .excl_fail
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&me.path);
        let wrapped = CloseToken::new(Box::new(LoggedClose {
            path: me.path,
            log: me.log,
            excl_fail,
            held: me.held,
            inner: token,
        }));
        (reader, writer, waker, wrapped)
    }

    fn set_baud(&self, baud: u32) -> PalResult<()> {
        self.inner.set_baud(baud)
    }

    fn is_alive(&self) -> bool {
        self.inner.is_alive()
    }
}

/// `FakeSerialBackend` 的觀測包裝（Task 16 Step 0）：open／close 時序、open 次數、`block_open` 閘門。
pub struct RigSerial {
    inner: Arc<FakeSerialBackend>,
    log: Arc<Mutex<Vec<String>>>,
    attempts: Mutex<BTreeMap<String, usize>>,
    next_open_errors: Mutex<BTreeMap<String, VecDeque<OpenError>>>,
    probe_holders: Arc<Mutex<BTreeMap<String, HolderReport>>>,
    gates: Mutex<BTreeSet<String>>,
    gate_cv: Condvar,
    /// 測試決定性（二）：`release_open` 每次放行前遞增（被閘門擋住的開埠以 stall 停放，T3）。
    gate_gen: Arc<std::sync::atomic::AtomicU64>,
    excl_fail: Arc<Mutex<BTreeSet<String>>>,
    held: Arc<Mutex<BTreeSet<String>>>,
    devices: Mutex<BTreeMap<String, FakeDevice>>,
}

impl RigSerial {
    pub fn new() -> Arc<RigSerial> {
        Arc::new(RigSerial {
            inner: FakeSerialBackend::new(),
            log: Arc::new(Mutex::new(Vec::new())),
            attempts: Mutex::new(BTreeMap::new()),
            next_open_errors: Mutex::new(BTreeMap::new()),
            probe_holders: Arc::new(Mutex::new(BTreeMap::new())),
            gates: Mutex::new(BTreeSet::new()),
            gate_cv: Condvar::new(),
            gate_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            excl_fail: Arc::new(Mutex::new(BTreeSet::new())),
            held: Arc::new(Mutex::new(BTreeSet::new())),
            devices: Mutex::new(BTreeMap::new()),
        })
    }

    /// 在 FakeSerialBackend 加入實體裝置（以真實路徑鍵控）。
    pub fn add_device(&self, real_path: &str) -> FakeDevice {
        let dev = self.inner.add_device(real_path);
        self.devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(real_path.to_string(), dev.clone());
        dev
    }

    /// 該真實路徑是否已加入裝置。
    pub fn has_device(&self, real_path: &str) -> bool {
        self.devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(real_path)
    }

    /// 以真實路徑取回已加入的裝置（未知路徑 panic）。
    pub fn device(&self, real_path: &str) -> FakeDevice {
        self.devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(real_path)
            .cloned()
            .unwrap_or_else(|| panic!("未登錄的裝置 {real_path}"))
    }

    /// 之後對該路徑的 `open_exclusive` 會阻塞於閘門（已越過 manager 的 gate 檢查之後）直到 `release_open`。
    pub fn block_open(&self, real_path: &str) {
        self.gates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(real_path.to_string());
    }

    /// 放行 `block_open` 的閘門。
    pub fn release_open(&self, real_path: &str) {
        self.gates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(real_path);
        self.gate_gen.fetch_add(1, Ordering::SeqCst);
        self.gate_cv.notify_all();
    }

    /// `open_exclusive` 進入次數（閘門之前計數，含被阻塞者）。
    pub fn open_attempts(&self, real_path: &str) -> usize {
        self.attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(real_path)
            .copied()
            .unwrap_or(0)
    }

    /// 等開埠進入事件；實時期限只用於測試失敗保護，不推進產品時鐘。
    pub fn wait_open_attempts(&self, real_path: &str, count: usize, timeout: Duration) {
        let gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
        let (_guard, elapsed) = self.gate_cv.wait_timeout_while(gates, timeout,
            |_| self.open_attempts(real_path) < count).unwrap_or_else(|e| e.into_inner());
        assert!(!elapsed.timed_out(), "等待開埠進入事件逾時");
    }

    /// 依序注入該路徑後續開埠結果；用盡後回到 FakeSerialBackend。
    pub fn fail_next_open(&self, real_path: &str, error: OpenError) {
        self.next_open_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(real_path.to_string())
            .or_default()
            .push_back(error);
    }

    /// 注入 `device.attach` 開埠前的 holder 預掃結果。
    pub fn set_probe_holders(&self, real_path: &str, report: HolderReport) {
        self.probe_holders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(real_path.to_string(), report);
    }

    /// 之後該路徑的 close 回報 `excl_cleared:false`，且下一次 open 得 `Held`（plan probe 變體）。
    pub fn fail_excl_clear(&self, real_path: &str) {
        self.excl_fail
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(real_path.to_string());
    }

    /// open／close 時序（`open:<路徑>`／`close:<路徑>`，依發生順序）。
    pub fn events(&self) -> Vec<String> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl SerialBackend for RigSerial {
    fn open_exclusive(
        &self,
        dev: &DevicePath,
        cfg: &SerialConfig,
    ) -> Result<Box<dyn SerialHandle>, OpenError> {
        let key = dev.0.clone();
        *self
            .attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.clone())
            .or_insert(0) += 1;
        {
            let mut gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
            self.gate_cv.notify_all();
            while gates.contains(&key) {
                // T3：測試刻意擋住開埠；`release_open` 推進世代之前不計入靜止。
                let seen = self.gate_gen.load(Ordering::SeqCst);
                let _park = settle::park(
                    ParkSpec::new("RigSerial block_open")
                        .stall()
                        .gen(&self.gate_gen, seen),
                );
                gates = self.gate_cv.wait(gates).unwrap_or_else(|e| e.into_inner());
            }
        }
        if let Some(error) = self
            .next_open_errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&key)
            .and_then(VecDeque::pop_front)
        {
            return Err(error);
        }
        let held_once = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if held_once {
            return Err(OpenError::Held(HolderReport {
                pids: vec![4242],
                holder_unknown: false,
                status: HolderScanStatus::Ok,
            }));
        }
        let handle = self.inner.open_exclusive(dev, cfg)?;
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("open:{key}"));
        Ok(Box::new(RigHandle {
            inner: handle,
            path: key,
            log: self.log.clone(),
            excl_fail: self.excl_fail.clone(),
            held: self.held.clone(),
        }))
    }
}

/// 測試台預設的裝置 by-id／by-path 目錄（`/s/by-id`、`/s/by-path`；BC-34 真實裝置宣告的判斷依據）。
pub fn rig_device_dirs() -> sw_core::device_declaration::DeviceDirs {
    sw_core::device_declaration::DeviceDirs {
        by_id_dir: "/s/by-id".to_string(),
        by_path_dir: "/s/by-path".to_string(),
    }
}

/// 組裝一個 `SessionManager`（真實 `new`）與其觀測面；`ManagerRig::with` 與 `restart` 共用。
fn assemble_manager(
    yaml: &str,
    loaded: LoadedState,
    fs: Arc<RigFs>,
    wfs: Arc<FakeWalFs>,
    clock: Arc<FakeClock>,
    serial: Arc<RigSerial>,
    warnings: Arc<Mutex<Vec<String>>>,
    console: Arc<dyn ConsoleTransportFactory>,
    admission: Option<Arc<sw_core::admission::AdmissionGate>>,
    device_dirs: sw_core::device_declaration::DeviceDirs,
    defer_override_warnings: bool,
) -> (Arc<SessionManager>, Arc<WalWriter>, Arc<CommandRegistry>) {
    let load = load_profiles(
        PROFILE_DIR,
        &MemProfileFs {
            yaml: yaml.to_string(),
        },
    )
    .expect("測試 manager YAML 應可載入");
    let wal = Arc::new(WalWriter::open(
        WalConfig {
            dir: PathBuf::from(RIG_WAL_DIR),
            rotate_bytes: 67_108_864,
        },
        wfs.clone(),
        clock.clone(),
    ));
    let warn_sink = warnings.clone();
    let registry = CommandRegistry::new();
    if let Some(gate) = admission {
        // 正式 admission 邊界於 manager 建構前掛上（daemon 的 `Service` 與 manager 共用同一登錄表的 gate）。
        assert!(registry.set_admission(gate), "admission gate 只可掛上一次");
    }
    let deps = ManagerDeps {
        serial: serial.clone(),
        uart_excl: Arc::new(RigExcl::for_serial(&serial)),
        console,
        console_ports: Default::default(),
        windows_serial_console: NEXT_SERIAL_CONSOLE.with(|next| next.borrow_mut().take()),
        caps: sw_pal::fakes::posix_caps(),
        wal: wal.clone(),
        registry: registry.clone(),
        state: StateStore::spawn_settled(PathBuf::from(STATE_PATH), fs.clone(), clock.settle_tracker()),
        loaded,
        load,
        clock: clock.clone(),
        env: Arc::new(FakeEnv::default()),
        fs: fs.clone(),
        warn: Arc::new(move |msg: String| {
            warn_sink
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(msg)
        }),
        // 測試台的裝置 by-id／by-path 目錄（BC-34 真實裝置宣告的判斷依據）。
        device_dirs,
        defer_override_warnings_to_first_scan: defer_override_warnings,
    };
    let manager = SessionManager::new(deps);
    manager.set_line_quiet_override_for_test(Some(0));
    (manager, wal, registry)
}

/// `SessionManager` 測試驅動（plan 06 Task 16 Step 0）：真 `SessionManager`＋RigSerial＋RigFs＋FakeWalFs＋FakeClock。
pub struct ManagerRig {
    pub mgr: Arc<SessionManager>,
    /// 第一個 target 的裝置（`primary` 未指定時為未登錄於快照的備用裝置）。
    pub dev: FakeDevice,
    pub clock: Arc<FakeClock>,
    pub wal: Arc<WalWriter>,
    pub serial: Arc<RigSerial>,
    pub fs: Arc<RigFs>,
    pub wfs: Arc<FakeWalFs>,
    /// manager 的命令登錄（等命令完成用；第三輪 F28 manager 接線回歸）。
    pub reg: Arc<CommandRegistry>,
    pub state_path: String,
    yaml: String,
    warnings: Arc<Mutex<Vec<String>>>,
    shared: Arc<RigShared>,
    console: Arc<dyn ConsoleTransportFactory>,
    /// manager 的裝置 by-id／by-path 目錄（`restart` 沿用）。
    device_dirs: sw_core::device_declaration::DeviceDirs,
    /// `ManagerDeps::defer_override_warnings_to_first_scan`（`restart` 沿用）。
    defer_override_warnings: bool,
    /// 只供持有：rig 結束後 [`wait_until`] 不再列入它的進展。
    _progress: Arc<ManagerProgress>,
}

impl Drop for ManagerRig {
    /// h4t：測試結束時收尾（見 [`teardown_manager`]）；否則每個 session 的 actor、rx reader、op lane 與 manager 自己的
    /// 背景 thread 都累積到行程結束。
    fn drop(&mut self) {
        teardown_manager(&self.mgr);
    }
}

/// h4t：收尾 `SessionManager`，等待有硬上限、panic 不外逸。
///
/// 實際工作在 helper thread 執行（`teardown_manager_inner`），呼叫端只用 `recv_timeout` 等它：
/// - 收尾會呼叫產品的 `SessionManager::shutdown`，路徑上有產品的鎖，以及測試以 `*_for_test` 安裝的鉤子；鉤子 panic、
///   或正在 unwind 的測試 thread 仍握著鉤子等待的東西時，直接在原 thread 執行會讓 Drop 無限等待或 panic
///   （unwind 中 panic 會 abort 整個 test binary、丟失其他測試的結果）。
/// - 呼叫端只等 [`RIG_TEARDOWN_CALLER_WAIT`]；helper thread 之後仍在背景用 [`RIG_TEARDOWN_WAIT`] 期限收完
///   （收不完就多留一條 thread，並印出報告），不拖慢測試。
///
/// 建立 helper thread 失敗時略過收尾（只印報告），不得 panic。
pub fn teardown_manager(mgr: &Arc<SessionManager>) {
    let test = rig_test_name();
    let helper_mgr = Arc::clone(mgr);
    let helper_test = test.clone();
    let (done_tx, done_rx) = bounded::<()>(1);
    let spawned = std::thread::Builder::new()
        .name("serialwrap-rig-teardown".into())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                teardown_manager_inner(&helper_mgr, &helper_test);
            }));
            let _ = done_tx.send(());
        });
    if spawned.is_err() {
        eprintln!("h4t: [{test}] 無法建立收尾 thread，略過 SessionManager 收尾");
        return;
    }
    if done_rx.recv_timeout(RIG_TEARDOWN_CALLER_WAIT).is_err() {
        eprintln!("h4t: [{test}] SessionManager 收尾超過 {RIG_TEARDOWN_CALLER_WAIT:?} 仍未結束，交給背景 thread 收完");
    }
}

/// h4t：`teardown_manager` 的實際內容。
///
/// 1. 產品停止序 `SessionManager::shutdown`（對每個需 drain 的 session actor 送 Shutdown、等回條、停 reaper／deliverer）。
/// 2. 產品停止序刻意只對 DETACHED／RELEASED 的 session 送 `ShutdownFlushWaiters`、不結束其 actor（行程結束時一併消失）；
///    測試行程要常駐到所有測試跑完，這些 actor 連同它們持有的 job queue、StateStore、`Shared` 會累積，
///    因此補送一次 `Shutdown` 並以回條為屏障。
///
/// 兩步共用同一個期限 [`RIG_TEARDOWN_WAIT`]。
fn teardown_manager_inner(mgr: &SessionManager, test: &str) {
    let deadline = Instant::now() + RIG_TEARDOWN_WAIT;
    let stalled: Vec<String> = mgr
        .shutdown(RIG_TEARDOWN_WAIT)
        .into_iter()
        .filter(|(_, ok)| !ok)
        .map(|(name, _)| name)
        .collect();
    if !stalled.is_empty() {
        eprintln!("h4t: [{test}] SessionManager 停止序回報未收斂：{stalled:?}");
    }
    let mut waits = Vec::new();
    for sid in mgr.session_ids() {
        let Some(control) = mgr.actor_control_for_test(&sid) else {
            continue;
        };
        let (reply, rx) = bounded(1);
        if control
            .send_timeout(ControlEvent::Shutdown { reply }, RIG_TEARDOWN_SEND)
            .is_ok()
        {
            waits.push((sid, rx));
        }
    }
    for (sid, rx) in waits {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Err(crossbeam_channel::RecvTimeoutError::Timeout) = rx.recv_timeout(left) {
            eprintln!("h4t: [{test}] session {sid} 的 actor 未在期限內回覆 Shutdown");
        }
    }
}

/// 快照與實體路徑登錄（restart 之間共享）。
#[derive(Default)]
struct RigShared {
    /// 裝置快照（by_id → DeviceInfo），順序＝列舉順序。
    devices: Mutex<Vec<(String, DeviceInfo)>>,
    /// 由測試產生的實體路徑計數（`/dev/ttyRIG<n>`）。
    next_real: Mutex<usize>,
}

impl ManagerRig {
    /// 以 YAML 與 `state.json` 初值建立；`primary` 為 `(by_id, 實體路徑)`，會登錄到快照並安裝 shell 回應。
    pub fn with(yaml: &str, loaded: LoadedState, primary: Option<(&str, &str)>) -> ManagerRig {
        ManagerRig::with_console(yaml, loaded, primary, Arc::new(RigConsole))
    }

    /// 同 [`ManagerRig::with`]，但以 `console` 作為哨兵 PTY 工廠（例如 `sw_pal::native().console`：POSIX 建真 PTY）。
    pub fn with_console(
        yaml: &str,
        loaded: LoadedState,
        primary: Option<(&str, &str)>,
        console: Arc<dyn ConsoleTransportFactory>,
    ) -> ManagerRig {
        ManagerRig::assemble(yaml, loaded, primary, console, None, rig_device_dirs())
    }

    /// 同 [`ManagerRig::with`]，但命令登錄表（manager 與 daemon `Service` 共用）的 admission gate 改用 `gate`
    /// （例如注入假時鐘的 gate，驗證正式交接凍結對送達者的影響）。
    pub fn with_admission_gate(
        yaml: &str,
        loaded: LoadedState,
        primary: Option<(&str, &str)>,
        gate: Arc<sw_core::admission::AdmissionGate>,
    ) -> ManagerRig {
        ManagerRig::assemble(
            yaml,
            loaded,
            primary,
            Arc::new(RigConsole),
            Some(gate),
            rig_device_dirs(),
        )
    }

    /// 同 [`ManagerRig::with`]（無 primary），但 manager 的裝置 by-id／by-path 目錄改用 `dirs`（例如暫存目錄下以真
    /// symlink 建立的掃描目錄，搭配正式 POSIX 掃描器 `posix_scan` 的輸出）。
    pub fn with_dirs(
        yaml: &str,
        loaded: LoadedState,
        dirs: sw_core::device_declaration::DeviceDirs,
    ) -> ManagerRig {
        ManagerRig::assemble(yaml, loaded, None, Arc::new(RigConsole), None, dirs)
    }

    /// 同 [`ManagerRig::with_dirs`]，但 manager 依 daemon 的啟動順序建構（建構後緊接初次掃描與 `update_devices`）：
    /// `ManagerDeps::defer_override_warnings_to_first_scan = true`，BC-34 Y7 的 WARNING 延到第一次 `update_devices`
    /// 依掃描結果分類。
    pub fn with_dirs_daemon_order(
        yaml: &str,
        loaded: LoadedState,
        dirs: sw_core::device_declaration::DeviceDirs,
    ) -> ManagerRig {
        ManagerRig::assemble_with(yaml, loaded, None, Arc::new(RigConsole), None, dirs, true)
    }

    fn assemble(
        yaml: &str,
        loaded: LoadedState,
        primary: Option<(&str, &str)>,
        console: Arc<dyn ConsoleTransportFactory>,
        admission: Option<Arc<sw_core::admission::AdmissionGate>>,
        device_dirs: sw_core::device_declaration::DeviceDirs,
    ) -> ManagerRig {
        ManagerRig::assemble_with(
            yaml,
            loaded,
            primary,
            console,
            admission,
            device_dirs,
            false,
        )
    }

    fn assemble_with(
        yaml: &str,
        loaded: LoadedState,
        primary: Option<(&str, &str)>,
        console: Arc<dyn ConsoleTransportFactory>,
        admission: Option<Arc<sw_core::admission::AdmissionGate>>,
        device_dirs: sw_core::device_declaration::DeviceDirs,
        defer_override_warnings: bool,
    ) -> ManagerRig {
        let serial = RigSerial::new();
        let shared = Arc::new(RigShared::default());
        let dev = match primary {
            Some((by_id, real)) => {
                let dev = serial.add_device(real);
                install_shell_replies(&dev);
                shared
                    .devices
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((
                        by_id.to_string(),
                        DeviceInfo {
                            usb: None,
                            by_id: by_id.to_string(),
                            real_path: real.to_string(),
                            aliases: Vec::new(),
                        },
                    ));
                dev
            }
            None => serial.add_device("/dev/ttyUNUSED"),
        };
        let fs = RigFs::new();
        let wfs = FakeWalFs::new();
        let clock = FakeClock::new();
        clock.settle_on_advance();
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let (mgr, wal, reg) = assemble_manager(
            yaml,
            loaded,
            fs.clone(),
            wfs.clone(),
            clock.clone(),
            serial.clone(),
            warnings.clone(),
            console.clone(),
            admission,
            device_dirs.clone(),
            defer_override_warnings,
        );
        ManagerRig {
            _progress: ManagerProgress::track(&clock, &wal, &fs, &serial),
            mgr,
            dev,
            clock,
            wal,
            serial,
            fs,
            wfs,
            reg,
            state_path: STATE_PATH.to_string(),
            yaml: yaml.to_string(),
            warnings,
            shared,
            console,
            device_dirs,
            defer_override_warnings,
        }
    }

    /// 建構前令啟動存檔（建構子尾端第一次 state.json commit）以 `err` 失敗；回傳 manager 與其 serial 替身。
    pub fn startup_commit_failure(
        yaml: &str,
        err: PalError,
    ) -> (Arc<SessionManager>, Arc<RigSerial>) {
        let serial = RigSerial::new();
        let _dev = serial.add_device("/dev/ttyOLD");
        let fs = RigFs::new();
        fs.fail_next_atomic_write(err);
        let (mgr, _wal, _reg) = assemble_manager(
            yaml,
            LoadedState::default(),
            fs,
            FakeWalFs::new(),
            FakeClock::new(),
            serial.clone(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(RigConsole),
            None,
            rig_device_dirs(),
            false,
        );
        (mgr, serial)
    }

    /// 只有 `manager_yaml` 模板、無 target（rank／動態 session 測試用）。
    pub fn templates_only() -> ManagerRig {
        ManagerRig::with(&manager_yaml(&[]), LoadedState::default(), None)
    }

    /// 單一 target（by_id `/s/by-id/usb-A`，實體路徑 `/dev/ttyOLD`），shell 回應已安裝；尚未 attach。
    pub fn single_target(yaml: &str) -> ManagerRig {
        ManagerRig::with(
            yaml,
            LoadedState::default(),
            Some(("/s/by-id/usb-A", "/dev/ttyOLD")),
        )
    }

    /// 快照 → `update_devices` → `bootstrap_attach` → 等 COM0 READY。
    pub fn ready(self) -> ManagerRig {
        self.mgr.update_devices(&self.snapshot());
        self.mgr.bootstrap_attach();
        self.wait_state("COM0", "READY");
        self
    }

    /// 以測試替身登錄動態裝置（實體路徑自動配號；不安裝回應，預設偵測會落到 fallback）。
    pub fn devices(&self, keys: &[&str]) {
        for key in keys {
            let n = {
                let mut next = self
                    .shared
                    .next_real
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let n = *next;
                *next += 1;
                n
            };
            self.add_device_at(key, &format!("/dev/ttyRIG{n}"));
        }
    }

    /// 登錄指定 by_id 與實體路徑的裝置（實體裝置＋快照；不安裝回應）；回傳實體裝置替身。
    pub fn add_device_at(&self, by_id: &str, real_path: &str) -> FakeDevice {
        let dev = self.serial.add_device(real_path);
        self.shared
            .devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((
                by_id.to_string(),
                DeviceInfo {
                    usb: None,
                    by_id: by_id.to_string(),
                    real_path: real_path.to_string(),
                    aliases: Vec::new(),
                },
            ));
        dev
    }

    /// 快照中的 by_id 清單（列舉順序）。
    pub fn device_keys(&self) -> Vec<String> {
        self.snapshot().into_iter().map(|(k, _)| k).collect()
    }

    /// 目前裝置快照（`update_devices` 的輸入）。
    pub fn snapshot(&self) -> Vec<(String, DeviceInfo)> {
        self.shared
            .devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 快照中某 by_id 的實體路徑。
    pub fn real_of(&self, by_id: &str) -> String {
        self.snapshot()
            .into_iter()
            .find(|(k, _)| k == by_id)
            .map(|(_, info)| info.real_path)
            .unwrap_or_else(|| panic!("快照中無 {by_id}"))
    }

    /// 實體路徑對應的裝置替身。
    pub fn device(&self, real_path: &str) -> FakeDevice {
        self.serial.device(real_path)
    }

    /// 讓該實體裝置在偵測探針（`\n`）時回應 `prompt`。
    pub fn reply_probe(&self, real_path: &str, prompt: &[u8]) {
        self.device(real_path).on_tx_reply(b"\n", prompt);
    }

    /// 等 `counts().0 >= n`（session 數）。
    pub fn wait_sessions(&self, n: usize) {
        wait_until(&format!("session 數 >= {n}"), || self.mgr.counts().0 >= n);
    }

    /// 等 session 的 `profile_source` 出現並回傳（偵測／pin／sticky 結果）。
    pub fn wait_profile_source(&self, sel: &str) -> String {
        wait_until(&format!("{sel} profile_source"), || {
            self.find_session(sel)
                .and_then(|s| s_of(&s, "profile_source"))
                .is_some()
        });
        s_of(&self.session(sel), "profile_source").expect("profile_source")
    }

    /// `device_by_id → com` 對應（僅含有 device_by_id 的 session）。
    pub fn com_by_id(&self) -> HashMap<String, String> {
        self.mgr
            .list_sessions()
            .iter()
            .filter_map(|s| Some((s_of(s, "device_by_id")?, s_of(s, "com")?)))
            .collect()
    }

    /// 熱插拔替身：以新實體路徑取代快照中 by_id 的實體路徑，安裝 shell 回應，送 `update_devices`，
    /// 並等到新路徑被 open（drain 與重開的順序由 `events()` 斷言）。
    pub fn retarget_by_id(&self, by_id: &str, new_real: &str) {
        self.retarget_by_id_no_wait(by_id, new_real);
        let want = format!("open:{new_real}");
        wait_until(&want, || self.events().iter().any(|e| *e == want));
    }

    /// 同 `retarget_by_id`，但不等新路徑 open，供測試自行協調改指。
    pub fn retarget_by_id_no_wait(&self, by_id: &str, new_real: &str) {
        let dev = self.serial.add_device(new_real);
        install_shell_replies(&dev);
        {
            let mut devs = self
                .shared
                .devices
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (key, info) in devs.iter_mut() {
                if key == by_id {
                    info.real_path = new_real.to_string();
                }
            }
        }
        self.mgr.update_devices(&self.snapshot());
    }

    /// 以 selector 找 session 的 `state`（找不到回 None）。
    pub fn state_of(&self, sel: &str) -> Option<String> {
        self.find_session(sel).and_then(|s| s_of(&s, "state"))
    }

    /// 等 selector 的 session `state == state`。
    pub fn wait_state(&self, com: &str, state: &str) {
        wait_until(&format!("{com} state={state}"), || {
            self.state_of(com).as_deref() == Some(state)
        });
    }

    /// 等到靜止（T1）：manager、actor、reader、TX、op lane、JobQueue 等受追蹤執行緒都停在等待點；測試自行推進假時鐘
    /// 或注入 RX 之前呼叫。
    pub fn settle(&self, what: &str) {
        self.clock.settle(what);
    }

    /// 推進假時鐘（測試決定性（二）T1）：推進前、推進後都等到靜止；不送 Tick（`on_tick` 由測試按原寫法自行呼叫）。
    pub fn advance(&self, d: Duration) {
        self.clock.settle("ManagerRig::advance 推進前");
        self.clock.advance(d);
        self.clock.settle("ManagerRig::advance 推進後");
    }

    /// open／close 時序（`RigSerial::events`）。
    pub fn events(&self) -> Vec<String> {
        self.serial.events()
    }

    /// selector 對應的 session 公開欄位（找不到 panic）。
    pub fn session(&self, sel: &str) -> PyDict {
        self.find_session(sel)
            .unwrap_or_else(|| panic!("找不到 session {sel}"))
    }

    /// 同 [`ManagerRig::session`]，但查不到時回 `None`（actor 忙到快照查詢逾時時用於輪詢）。
    pub fn try_session(&self, sel: &str) -> Option<PyDict> {
        self.find_session(sel)
    }

    fn find_session(&self, sel: &str) -> Option<PyDict> {
        let sid = self.mgr.resolve(sel)?;
        self.mgr
            .list_sessions()
            .into_iter()
            .find(|s| s_of(s, "session_id").as_deref() == Some(sid.as_str()))
    }

    /// selector 對應 session 的 `last_error`（字串；None 表示 null 或查無）。
    pub fn session_last_error(&self, sel: &str) -> Option<String> {
        self.find_session(sel).and_then(|s| s_of(&s, "last_error"))
    }

    /// session 的 `last_error` 變更歷史（test-fakes 掛鉤）。
    pub fn last_error_history(&self, com: &str) -> Vec<String> {
        self.mgr.last_error_history(com)
    }

    /// daemon stderr WARNING 收集（`ManagerDeps.warn`）。
    pub fn warnings(&self) -> Vec<String> {
        self.warnings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// `state.json` 原始文字（不存在回空字串）。
    pub fn state_text(&self) -> String {
        String::from_utf8_lossy(&self.fs.bytes(&self.state_path).unwrap_or_default()).into_owned()
    }

    /// `state.json` 寫入次數（成功的 atomic_write）。
    pub fn state_writes(&self) -> usize {
        self.fs.write_count(&self.state_path)
    }

    /// 以 `load_state` 讀回目前磁碟上的 `state.json`（不存在時為預設值）。
    pub fn load_state_now(&self) -> LoadedState {
        load_state(Path::new(&self.state_path), &*self.fs)
            .map(|(s, _)| s)
            .unwrap_or_default()
    }

    /// 讓之後所有 WAL 寫入失敗（磁碟滿替身；Review Focus 3）。
    pub fn fail_wal_writes(&self, err: PalError) {
        self.wfs
            .fail_next_writes(&self.wal.wal_path(), WAL_FAIL_FOREVER, err);
    }

    /// 讓之後所有 mirror 寫入失敗，保留 WAL 主檔寫入能力（BC-22 列 149）。
    pub fn fail_mirror_writes(&self, err: PalError) {
        self.wfs
            .fail_next_writes(&self.wal.mirror_path(), WAL_FAIL_FOREVER, err);
    }

    /// WAL 內所有行（JSON 物件）。
    pub fn wal_rows(&self) -> Vec<PyDict> {
        let bytes = self.wfs.contents(&self.wal.wal_path()).unwrap_or_default();
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| match loads(l).expect("WAL 行應為合法 JSON") {
                PyValue::Dict(d) => d,
                other => panic!("WAL 行應為 object，實際 {other:?}"),
            })
            .collect()
    }

    /// 以同一 `state.json`、同一裝置與 WAL 目錄重建 manager（「重啟」）；快照沿用。
    pub fn restart(&self) -> ManagerRig {
        let (loaded, _) =
            load_state(Path::new(&self.state_path), &*self.fs).expect("state.json 應可載入");
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let (mgr, wal, reg) = assemble_manager(
            &self.yaml,
            loaded,
            self.fs.clone(),
            self.wfs.clone(),
            self.clock.clone(),
            self.serial.clone(),
            warnings.clone(),
            self.console.clone(),
            None,
            self.device_dirs.clone(),
            self.defer_override_warnings,
        );
        ManagerRig {
            _progress: ManagerProgress::track(&self.clock, &wal, &self.fs, &self.serial),
            mgr,
            dev: self.dev.clone(),
            clock: self.clock.clone(),
            wal,
            serial: self.serial.clone(),
            fs: self.fs.clone(),
            wfs: self.wfs.clone(),
            reg,
            state_path: self.state_path.clone(),
            yaml: self.yaml.clone(),
            warnings,
            shared: self.shared.clone(),
            console: self.console.clone(),
            device_dirs: self.device_dirs.clone(),
            defer_override_warnings: self.defer_override_warnings,
        }
    }
}

// ── P6 Slice 2.2 harness 簽章（07 Task 1；本體由 Task 6／7／9／10 的測試作者補齊）────────────────────────
pub mod hub;

use sw_core::human_console::human_tx::HumanTxTag;
use sw_core::human_console::{ConsoleScanSnapshot, ConsoleTransportKind, ReplayHold, ScanSource};
use sw_core::op_runner::OpSpec;
use sw_core::session_core::{Effects, FgAdmission, LeaseIndexOp, PtyInfo};
use sw_core::tx_writer::{FenceReject, TxClass, TxPermit, TxReport};
use sw_pal::traits::TxOutcome;

/// P6 harness 的記錄狀態（`CoreHarness.p6`）。
pub struct P6HarnessState {
    auto_complete: bool,
    human_tx: Vec<(TxClass, String, Vec<u8>)>,
    last_permit: Option<TxPermit>,
    unsettled: std::collections::VecDeque<(HumanTxTag, TxPermit)>,
    tx_order: Vec<(TxClass, Vec<u8>)>,
    warns: Vec<String>,
    kinds: Vec<&'static str>,
    lease_ops: Vec<LeaseIndexOp>,
    /// issue 329：core 要求的輸入屏障 token（`Effect::ConsoleInputBarrier`；CoreHarness 沒有 hub，由測試以
    /// `deliver_input_barrier` 投遞）。
    input_barriers: Vec<u64>,
    next_token: u64,
    next_lifetime: u64,
    peers: std::collections::BTreeSet<String>,
    input_epoch_pub: Arc<std::sync::atomic::AtomicU64>,
}

impl P6HarnessState {
    pub fn new(input_epoch_pub: Arc<std::sync::atomic::AtomicU64>) -> P6HarnessState {
        P6HarnessState {
            auto_complete: true,
            human_tx: Vec::new(),
            last_permit: None,
            unsettled: std::collections::VecDeque::new(),
            tx_order: Vec::new(),
            warns: Vec::new(),
            kinds: Vec::new(),
            lease_ops: Vec::new(),
            input_barriers: Vec::new(),
            next_token: 0,
            next_lifetime: 1000,
            peers: std::collections::BTreeSet::new(),
            input_epoch_pub,
        }
    }
}

fn effect_kind(e: &Effect) -> &'static str {
    match e {
        Effect::Reply(..) => "Reply",
        Effect::WatchBindConsole { .. } => "WatchBindConsole",
        Effect::PublishBinding { .. } => "PublishBinding",
        Effect::AdoptBridge { .. } => "AdoptBridge",
        Effect::OpenBridge { .. } => "OpenBridge",
        Effect::BeginDrain { .. } => "BeginDrain",
        Effect::StartLogin { .. } => "StartLogin",
        Effect::StartOp { .. } => "StartOp",
        Effect::Schedule { .. } => "Schedule",
        Effect::WalMeta { .. } => "WalMeta",
        Effect::Persist { .. } => "Persist",
        Effect::Notify(_) => "Notify",
        Effect::Warn(_) => "Warn",
        Effect::SettleTx { .. } => "SettleTx",
        Effect::ConsoleOut { .. } => "ConsoleOut",
        Effect::WakeConsoleHub => "WakeConsoleHub",
        Effect::ConsoleClose { .. } => "ConsoleClose",
        Effect::ConsoleCloseAll => "ConsoleCloseAll",
        Effect::ConsoleStopSerial => "ConsoleStopSerial",
        Effect::ConsoleCloseAllExcept { .. } => "ConsoleCloseAllExcept",
        Effect::ConsoleInputBarrier { .. } => "ConsoleInputBarrier",
        Effect::ConsoleAdopt { .. } => "ConsoleAdopt",
        Effect::ConsoleDiscard { .. } => "ConsoleDiscard",
        Effect::HumanTx { .. } => "HumanTx",
        Effect::LeaseIndex(_) => "LeaseIndex",
        Effect::RetryProfileAttach { .. } => "RetryProfileAttach",
        Effect::Reattach { .. } => "Reattach",
        Effect::ClaimCustody { .. } => "ClaimCustody",
        Effect::ClaimForStop { .. } => "ClaimForStop",
        Effect::ClaimByIdForRelease { .. } => "ClaimByIdForRelease",
        Effect::ClaimOffered { .. } => "ClaimOffered",
        Effect::PollCustody { .. } => "PollCustody",
        Effect::PrepareHandoffWorker => "PrepareHandoffWorker",
        Effect::OpenPlaceholderRaw { .. } => "OpenPlaceholderRaw",
        Effect::RetirePlaceholder { .. } => "RetirePlaceholder",
        Effect::DiscardHandoffWorker { .. } => "DiscardHandoffWorker",
        Effect::SessionEvent(_) => "SessionEvent",
        Effect::PrepareSessionEvent(_) => "PrepareSessionEvent",
    }
}

/// StartOp 會送 UART 的 (class, 預定 bytes)。
fn start_op_tx(spec: &OpSpec) -> Option<(TxClass, Vec<u8>)> {
    let line = |s: &str| {
        let mut b = s.as_bytes().to_vec();
        if !s.ends_with('\n') {
            b.push(b'\n');
        }
        b
    };
    match spec {
        OpSpec::Command(q) => Some((TxClass::Command, line(&q.req.command))),
        OpSpec::InteractiveOpenCmd { command, .. } => {
            Some((TxClass::InteractiveOpenCmd, line(command)))
        }
        OpSpec::InteractiveSend { payload, .. } => Some((TxClass::LeaseOwner, payload.clone())),
        OpSpec::SelfTestProbe { probe, .. } => Some((TxClass::SelfTestProbe, line(probe))),
        OpSpec::Recover { .. } => Some((TxClass::SystemRecoverKey, Vec::new())),
        _ => None,
    }
}

/// 依測試用 YAML 載入單一 target profile，供需覆寫 loader 正規化欄位的案例使用。
pub fn profile_from_yaml(profile_yaml: &str) -> SessionProfile {
    let fs = MemProfileFs {
        yaml: profile_yaml.to_string(),
    };
    let loaded = load_profiles(PROFILE_DIR, &fs).expect("測試 profile YAML 應可載入");
    assert_eq!(loaded.profiles.len(), 1, "targets 必須恰好一個");
    loaded.profiles.into_iter().next().expect("一個 target")
}

impl CoreHarness {
    /// 記錄 P6 效果；回傳需要投遞的後續事件（auto-complete 的 `HumanTxCompleted`）。
    fn record_p6(&mut self, effect: &Effect) -> Option<ControlEvent> {
        self.p6.kinds.push(effect_kind(effect));
        match effect {
            Effect::Warn(w) => self.p6.warns.push(w.clone()),
            Effect::LeaseIndex(op) => self.p6.lease_ops.push(op.clone()),
            Effect::ConsoleInputBarrier { token } => self.p6.input_barriers.push(*token),
            Effect::StartOp { spec, .. } => {
                if let Some(tx) = start_op_tx(spec) {
                    self.p6.tx_order.push(tx);
                }
            }
            Effect::HumanTx {
                tag,
                permit,
                payload,
            } => {
                self.p6
                    .human_tx
                    .push((permit.class, permit.source.clone(), payload.clone()));
                self.p6.tx_order.push((permit.class, payload.clone()));
                self.p6.last_permit = Some(permit.clone());
                if self.p6.auto_complete {
                    // 以提交當下的 fence 狀態判定（等價 FenceSubmitGate），通過即 Completed(len)。
                    let reject = self.fence.with(|st| Fence::admit(st, permit).err());
                    let outcome = match reject {
                        None => TxOutcome::Completed(payload.len()),
                        Some(_) => TxOutcome::NotSubmitted,
                    };
                    return Some(ControlEvent::HumanTxCompleted {
                        tag: tag.clone(),
                        report: human_report(permit, outcome, reject),
                    });
                }
                self.p6.unsettled.push_back((tag.clone(), permit.clone()));
            }
            _ => {}
        }
        None
    }

    /// 直接呼叫 core 方法所得的效果，比照 `deliver` 處理並回傳其餘效果。
    fn handle_direct(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
        let mut rest = Vec::new();
        let mut follow = Vec::new();
        for effect in effects {
            if let Some(ev) = self.record_p6(&effect) {
                follow.push(ev);
            }
            match effect {
                Effect::Reply(tx, result) => {
                    let _ = tx.try_send(result);
                }
                Effect::Schedule { at, ev } => self.scheduled.push((at, ev)),
                Effect::SettleTx { epoch, op_id } => {
                    if let Some(worker) = self.workers.get(&epoch) {
                        let _ = worker.tx().settle(op_id);
                    }
                    rest.push(Effect::SettleTx { epoch, op_id });
                }
                Effect::BeginDrain { stop_id, epoch } => {
                    self.last_stop = Some((epoch, stop_id));
                    if let Some(worker) = self.workers.get(&epoch) {
                        worker.begin_stop();
                    }
                    rest.push(Effect::BeginDrain { stop_id, epoch });
                }
                other => rest.push(other),
            }
        }
        for ev in follow {
            rest.extend(self.feed(ev));
        }
        rest
    }

    fn console_lifetime(&self, cid: &str) -> u64 {
        self.core
            .human_console()
            .consoles
            .get(cid)
            .map(|c| c.client_lifetime)
            .unwrap_or_default()
    }

    /// `SessionRequest::ConsoleAttach`（harness 配 `PtyInfo` token 與 client id）＋`ConsoleScan`。
    pub fn attach_pty_console(&mut self, cid: &str, peer: bool) -> PyDict {
        self.p6.next_token += 1;
        let token = self.p6.next_token;
        let slave_path = format!("/dev/pts/{}", 100 + token);
        let reply = self
            .rpc(SessionRequest::ConsoleAttach {
                label: None,
                pty: Some(PtyInfo {
                    token,
                    slave_path: slave_path.clone(),
                    client_id: cid.to_string(),
                }),
            })
            .expect("console attach");
        if peer {
            self.p6.peers.insert(slave_path);
        }
        let held: Vec<String> = self.p6.peers.iter().cloned().collect();
        let held: Vec<&str> = held.iter().map(String::as_str).collect();
        self.scan(Some(&held));
        reply
    }
    /// `ControlEvent::ConsoleConnected`；回 lifetime。
    pub fn connect_stream_console(&mut self, cid: &str, kind: ConsoleTransportKind) -> u64 {
        self.p6.next_lifetime += 1;
        let lifetime = self.p6.next_lifetime;
        let peer = format!("127.0.0.1:{}", 50000 + lifetime);
        self.feed(ControlEvent::ConsoleConnected {
            client_id: cid.into(),
            client_lifetime: lifetime,
            label: peer.clone(),
            vtty: peer,
            kind,
            close_gen: self.core.human_console().close_gen,
        });
        lifetime
    }
    /// `DataEvent::ConsoleInputBytes`（目前 `input_epoch` 與 lifetime）。
    pub fn input(&mut self, cid: &str, bytes: &[u8]) -> Vec<Effect> {
        let lifetime = self.console_lifetime(cid);
        let epoch = self.core.generations().input_epoch;
        self.input_with(cid, lifetime, epoch, bytes)
    }
    pub fn input_with(
        &mut self,
        cid: &str,
        lifetime: u64,
        epoch: u64,
        bytes: &[u8],
    ) -> Vec<Effect> {
        self.data(DataEvent::ConsoleInputBytes {
            client_id: cid.into(),
            client_lifetime: lifetime,
            input_epoch: epoch,
            bytes: bytes.to_vec(),
        })
    }
    /// `DataEvent::ConsoleDisconnected`。
    pub fn disconnect(&mut self, cid: &str) -> Vec<Effect> {
        let lifetime = self.console_lifetime(cid);
        self.data(DataEvent::ConsoleDisconnected {
            client_id: cid.into(),
            client_lifetime: lifetime,
        })
    }
    /// issue 329：core 要求過的輸入屏障 token（依序）。
    pub fn input_barrier_tokens(&self) -> Vec<u64> {
        self.p6.input_barriers.clone()
    }
    /// issue 329：投遞最後一個要求的輸入屏障（hub 在屏障前讀到的輸入為 `dropped`）。
    pub fn deliver_input_barrier(&mut self, dropped: Vec<sw_core::mailbox::BarrierDrop>) -> Vec<Effect> {
        let token = *self.p6.input_barriers.last().expect("core 尚未要求輸入屏障");
        self.data(DataEvent::ConsoleInputBarrier { token, dropped })
    }
    /// `ControlEvent::ConsoleScan{source: Hub}`。
    pub fn scan(&mut self, held: Option<&[&str]>) -> Vec<Effect> {
        let now = self.clock.mono_ns();
        self.feed(ControlEvent::ConsoleScan {
            scan: ConsoleScanSnapshot {
                held: held.map(|h| h.iter().map(|s| s.to_string()).collect()),
                taken_at: now,
            },
            source: ScanSource::Hub,
        })
    }
    /// true（預設）：每筆 `Effect::HumanTx` 立即回 `Completed(len)`（fence 拒絕者回 `NotSubmitted`）。
    pub fn set_auto_complete_human_tx(&mut self, on: bool) {
        self.p6.auto_complete = on;
    }
    /// 對尚未結算的那筆 human TX 回報結果。
    pub fn complete_human_tx(
        &mut self,
        outcome: TxOutcome,
        reject: Option<FenceReject>,
    ) -> Vec<Effect> {
        let (tag, permit) = self
            .p6
            .unsettled
            .pop_front()
            .expect("沒有未結算的 human TX");
        self.feed(ControlEvent::HumanTxCompleted {
            tag,
            report: human_report(&permit, outcome, reject),
        })
    }
    /// 已發出的 HumanTx：(class, source, payload)。
    pub fn human_tx(&self) -> Vec<(TxClass, String, Vec<u8>)> {
        self.p6.human_tx.clone()
    }
    /// 最近一筆 HumanTx 的 permit（斷言 replay_hold／input_epoch）。
    pub fn last_human_permit(&self) -> Option<TxPermit> {
        self.p6.last_permit.clone()
    }
    /// `SessionCore::foreground_busy()`（07 D-22(2)）。
    pub fn foreground_busy(&self) -> bool {
        self.core.foreground_busy()
    }
    /// `HumanConsoleState.replay_hold`。
    pub fn replay_hold(&self) -> Option<ReplayHold> {
        self.core.human_console().replay_hold.clone()
    }
    /// `FenceState.replay_auth`。
    pub fn fence_replay_auth(&self) -> Option<u64> {
        self.fence.with(|f| f.replay_auth)
    }
    /// 私有 DeferredBuffer 的 `len_for`（test-fakes 讀取器）。
    pub fn deferred_len(&self, cid: &str) -> usize {
        self.core.human_console().deferred_len_for(cid)
    }
    /// 依 effect 發出順序：HumanTx 的 (class, payload) 與 StartOp 會送 UART 的 (class, 預定 bytes)。
    pub fn tx_order(&self) -> Vec<(TxClass, Vec<u8>)> {
        self.p6.tx_order.clone()
    }
    /// HumanTx＋StartOp 中會送 UART 的 spec 數。
    pub fn tx_effect_count(&self) -> usize {
        self.p6.tx_order.len()
    }
    /// `Effect::Warn` 的文字。
    pub fn warns(&self) -> Vec<String> {
        self.p6.warns.clone()
    }
    pub fn lease_index_ops(&self) -> Vec<LeaseIndexOp> {
        self.p6.lease_ops.clone()
    }
    /// 依序的 Effect 變體名稱（驗證 LeaseIndex 在 Reply 前）。
    pub fn effect_kinds(&self) -> Vec<&'static str> {
        self.p6.kinds.clone()
    }
    /// `pyjson::dumps(RPC_WIRE)`，不含尾端換行。
    pub fn wire(&self, d: &PyDict) -> String {
        sw_proto::pyjson::dumps_dict(d, &sw_proto::pyjson::RPC_WIRE)
            .trim_end_matches('\n')
            .to_string()
    }
    /// 固定 seed rng 依序產生的 32-hex。
    pub fn ids(&self) -> Vec<String> {
        todo!("P6 Task 7")
    }
    /// `= advance(Duration::from_secs_f64(s))`（投遞 Tick 與到期 timer）。
    pub fn advance_s(&mut self, s: f64) -> Vec<Effect> {
        self.advance(Duration::from_secs_f64(s))
    }
}

fn human_report(permit: &TxPermit, outcome: TxOutcome, reject: Option<FenceReject>) -> TxReport {
    TxReport {
        op_id: permit.op_id,
        epoch: permit.epoch,
        result: sw_pal::traits::TxResult {
            outcome,
            error: None,
        },
        wal: None,
        reject,
    }
}

/// P6 Task 6 追加的 harness helper（Task 1 簽章之外；直接呼叫 core 方法並經 harness 處理效果）。
impl CoreHarness {
    /// `SessionCore::fg_begin`；回 (admission, 經 harness 處理後的其餘效果)。
    pub fn fg_begin(&mut self, source_is_agent: bool) -> (FgAdmission, Vec<Effect>) {
        let mut fx = Effects(Vec::new());
        let adm = self.core.fg_begin(source_is_agent, &mut fx);
        (adm, self.handle_direct(fx.0))
    }
    pub fn fg_finish(&mut self, adm: FgAdmission) -> Vec<Effect> {
        let mut fx = Effects(Vec::new());
        self.core.fg_finish(adm, &mut fx);
        self.handle_direct(fx.0)
    }
    pub fn human_suspend_begin(&mut self) -> (bool, Vec<Effect>) {
        let mut fx = Effects(Vec::new());
        let s = self.core.human_suspend_begin(&mut fx);
        (s, self.handle_direct(fx.0))
    }
    pub fn human_suspend_end(&mut self, suspended: bool) -> Vec<Effect> {
        let mut fx = Effects(Vec::new());
        self.core.human_suspend_end(suspended, &mut fx);
        self.handle_direct(fx.0)
    }
    /// 確認探測結束：取出期間暫存的輸入（不跑登入流程，`login_probe_guard` 由測試自行清除）。
    pub fn login_probe_ended(&mut self) -> Vec<Effect> {
        let now = self.clock.mono_ns();
        let fx = self.core.route_login_probe_deferred_for_test(now);
        self.handle_direct(fx.0)
    }
    /// `SessionCore::invalidate_human_input`。
    pub fn invalidate(&mut self, reason: sw_core::deferred::InvalidateReason) -> Vec<Effect> {
        let mut fx = Effects(Vec::new());
        self.core.invalidate_human_input(reason, &mut fx);
        self.handle_direct(fx.0)
    }
    /// `SessionCore::begin_stop(kind, None, now)`。
    pub fn begin_stop(&mut self, kind: sw_core::drain::StopKind) -> Vec<Effect> {
        let now = self.clock.mono_ns();
        let fx = self.core.begin_stop(kind, None, now);
        self.handle_direct(fx.0)
    }
    /// ATTACHED 救援的 bridge 健康（running／serial_alive／vtty_alive）。
    pub fn set_bridge_health(&mut self, running: bool, serial_alive: bool, vtty_alive: bool) {
        self.core
            .set_worker_health(Arc::new(move || sw_core::uart_bridge::WorkerSnapshot {
                running,
                serial_alive,
            }));
        self.core
            .set_self_test_probes(sw_core::self_test::SelfTestProbes {
                holders: None,
                vtty_alive: Some(Arc::new(move || Some(vtty_alive))),
                ..Default::default()
            });
    }
    /// 該 console 目前的 `client_lifetime`。
    pub fn lifetime(&self, cid: &str) -> u64 {
        self.console_lifetime(cid)
    }
    /// `CoreDeps.input_epoch_pub` 目前值。
    pub fn input_epoch_pub(&self) -> u64 {
        self.p6.input_epoch_pub.load(Ordering::Acquire)
    }
    /// registry 中最近一筆 source 以 `human:` 開頭的命令紀錄。
    pub fn last_human_command(&self) -> Option<PyDict> {
        self.reg.records_for_test().into_iter().rev().find(|r| {
            r.get("source")
                .and_then(PyValue::as_str)
                .is_some_and(|s| s.starts_with("human:"))
        })
    }
    /// 直接在 DeferredBuffer 為該 client 附加 bytes（現值 epoch／lifetime；test-fakes）。
    pub fn seed_deferred(&mut self, cid: &str, bytes: &[u8]) {
        self.core.seed_deferred_for_test(cid, bytes);
    }
}

pub fn open_req(
    owner: &str,
    timeout_s: f64,
    command: &str,
    allow_attached: bool,
) -> SessionRequest {
    SessionRequest::InteractiveOpen {
        owner: owner.into(),
        timeout_s,
        command: command.into(),
        allow_attached,
    }
}

pub fn status_req(id: &str, screen_chars: i128) -> SessionRequest {
    SessionRequest::InteractiveStatus {
        interactive_id: id.into(),
        screen_chars,
    }
}

pub fn send_req(id: &str, data: &str, encoding: &str) -> SessionRequest {
    SessionRequest::InteractiveSend {
        interactive_id: id.into(),
        data: data.into(),
        encoding: encoding.into(),
    }
}

pub fn close_req(id: &str) -> SessionRequest {
    SessionRequest::InteractiveClose {
        interactive_id: id.into(),
    }
}

/// TxWriter＋Fence 的 human permit 測試台（06 Task 1 的 FakeDevice；`spawn_tx_writer`＋`FakeWalFs`）。
pub struct TxRig {
    pub fence: Arc<Fence>,
    pub dev: FakeDevice,
    handle: TxWriterHandle,
    wfs: Arc<FakeWalFs>,
    next_op: std::sync::atomic::AtomicU64,
    _ctl: sw_core::mailbox::ControlReceiver,
}

const TXRIG_EPOCH: u64 = 7;

impl TxRig {
    pub fn new() -> TxRig {
        let be = FakeSerialBackend::new();
        let dev = be.add_device("/dev/txrig");
        let h = be
            .open_exclusive(
                &DevicePath("/dev/txrig".into()),
                &SerialConfig::from_uart_profile(115_200, 8, "N", 1, "none", false),
            )
            .expect("fake serial open");
        let (_r, w, waker, _c) = h.split();
        let wfs = FakeWalFs::new();
        let wal = Arc::new(WalWriter::open(
            WalConfig {
                dir: PathBuf::from("/w"),
                rotate_bytes: 1 << 26,
            },
            wfs.clone(),
            FakeClock::at(1, 1),
        ));
        let fence = Fence::new();
        fence.with(|s| s.active_epoch = Some(TXRIG_EPOCH));
        let cancel = sw_pal::CancelToken::new(waker);
        let (ctl_tx, ctl_rx) = sw_core::mailbox::control_channel(1024);
        let (handle, _stop, _join) = sw_core::tx_writer::spawn_tx_writer(
            "COM0".into(),
            w,
            cancel,
            fence.clone(),
            wal,
            TxWriterContext {
                rx: sw_core::uart_bridge::RxShared::new(65_536, 0),
                epoch: TXRIG_EPOCH,
                control: ctl_tx,
                clock: FakeClock::new(),
            },
        );
        std::mem::forget(_stop);
        TxRig {
            fence,
            dev,
            handle,
            wfs,
            next_op: std::sync::atomic::AtomicU64::new(0),
            _ctl: ctl_rx,
        }
    }
    /// `replay_hold` 一律 `None`。
    pub fn permit(
        &self,
        class: TxClass,
        owner_gen: u64,
        input_epoch: Option<u64>,
        source: &str,
    ) -> TxPermit {
        let op = self.next_op.fetch_add(1, Ordering::SeqCst) + 1;
        TxPermit {
            op_id: sw_core::tx_writer::OpId(op),
            epoch: TXRIG_EPOCH,
            owner_gen,
            fsm_gen: 0,
            class,
            source: source.into(),
            cmd_id: None,
            log: true,
            secret_tx: None,
            input_epoch,
            replay_hold: None,
            probe_id: None,
        }
    }
    /// class HumanReplay、`input_epoch` Some、`replay_hold` Some(hold)（07 D-22）。
    pub fn replay_permit(
        &self,
        owner_gen: u64,
        input_epoch: u64,
        hold: u64,
        source: &str,
    ) -> TxPermit {
        let mut p = self.permit(TxClass::HumanReplay, owner_gen, Some(input_epoch), source);
        p.replay_hold = Some(hold);
        p
    }
    pub fn submit(&self, p: TxPermit, payload: &[u8]) -> Receiver<TxReport> {
        let (tx, rx) = bounded(1);
        self.handle
            .jobs
            .send(sw_core::tx_writer::TxJob {
                permit: p,
                payload: payload.to_vec(),
                reply: tx,
                aggregate: None,
            })
            .expect("TxWriter 接收 job");
        rx
    }
    pub fn wal_tx(&self) -> Vec<PyDict> {
        let text = String::from_utf8(
            self.wfs
                .contents(std::path::Path::new("/w/raw.wal.ndjson"))
                .unwrap_or_default(),
        )
        .expect("WAL UTF-8");
        text.lines()
            .filter_map(|l| match sw_proto::pyjson::loads(l) {
                Ok(PyValue::Dict(d)) if d.get("dir").and_then(PyValue::as_str) == Some("TX") => {
                    Some(d)
                }
                _ => None,
            })
            .collect()
    }
}
