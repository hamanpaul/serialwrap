//! Stage 2 承接：daemon 核心狀態機、I/O 協調與 Python 相容行為。

#[cfg(all(test, feature = "test-fakes"))]
extern crate self as sw_core;

/// `Clock::mono_ns()` 的單位（納秒）。
pub type Mono = u64;

/// 目前交付的切片識別字串（P8-T14：Slice 2.4 承接 `daemon.handoff_stop`）。
pub const SLICE: &str = "2.4";

pub mod actor;
pub mod admission;
pub mod alias_registry;
pub mod arbiter;
pub mod capture;
pub mod command_completion;
pub mod custody;
pub mod daemon_log;
pub mod drain;
pub mod event_engine;
pub mod deferred;
pub mod device_declaration;
pub mod file_transfer;
pub mod flash_endpoint;
pub mod generations;
pub mod human_console;
pub mod lane;
pub mod lease;
pub mod login_fsm;
pub mod login_run;
pub mod login_wait;
pub mod mailbox;
pub mod mcu_patterns;
pub mod mono;
pub mod op_runner;
pub mod quiet_gate;
#[doc(hidden)]
pub mod line_quiet;
pub mod recover;
pub mod reprobe;
pub mod rescue;
pub mod resources;
pub mod rx_hold;
pub mod self_test;
pub mod session_auth;
pub mod session_core;
pub mod session_manager;
pub mod spool;
pub mod state_store;
pub mod telnet_console;
pub mod template_patterns;
pub mod transport_stall;
pub mod tx_writer;
pub mod uart_bridge;
pub mod wal;

pub mod profile_catalog;

#[cfg(all(test, feature = "test-fakes"))]
#[path = "../tests/coverage/auxiliary.rs"]
mod coverage_auxiliary;

#[cfg(all(test, feature = "test-fakes"))]
#[path = "../tests/coverage/command_runner.rs"]
mod coverage_command_runner;
