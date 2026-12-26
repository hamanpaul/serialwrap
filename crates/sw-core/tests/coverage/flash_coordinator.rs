//! 只用 PAL console 替身驗證 flash 的 finally，不建立主機端點。
#[path = "../support/mod.rs"]
mod support;

use super::*;
use std::collections::HashSet;
use sw_pal::console_mux::MuxHandle;
use sw_pal::console_pty::Readiness;
use sw_pal::fakes::console::FakeConsoleFactory;
use sw_pal::fakes::serial::FakeUartExclusive;
use sw_pal::traits::{PalError, PalErrorKind, PalResult, ReadOutcome};

struct FaultConsole {
    inner: Box<dyn ConsoleIo>,
    writer_fails: bool,
}

struct PanicWriter;
impl ConsoleWriteHalf for PanicWriter {
    fn try_write(&mut self, _: &[u8]) -> PalResult<usize> {
        panic!("pump 測試中斷")
    }
}

impl ConsoleIo for FaultConsole {
    fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> PalResult<ReadOutcome> {
        self.inner.read(buf, timeout)
    }
    fn try_write(&mut self, data: &[u8]) -> PalResult<usize> {
        self.inner.try_write(data)
    }
    fn waker(&self) -> Arc<dyn IoWaker> {
        self.inner.waker()
    }
    fn has_external_peer(&self, held: Option<&HashSet<String>>) -> bool {
        self.inner.has_external_peer(held)
    }
    fn close(self: Box<Self>) {
        self.inner.close();
    }
    fn mux_handle(&self) -> MuxHandle {
        self.inner.mux_handle()
    }
    fn clone_writer(&self) -> PalResult<Box<dyn ConsoleWriteHalf>> {
        if self.writer_fails {
            Err(PalError::plain(PalErrorKind::Io, "writer refused"))
        } else {
            Ok(Box::new(PanicWriter))
        }
    }
    fn wait_readable(&mut self, _: Option<Duration>) -> PalResult<Readiness> {
        panic!("pump 測試中斷")
    }
}

#[test]
fn writer_failure_and_pump_panic_both_clear_run_and_notify_holder_gone() {
    for writer_fails in [true, false] {
        let m = support::ManagerRig::with(support::SHELL_PROFILE, Default::default(), None);
        let factory = Arc::new(FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty));
        let pair = factory.create_pty().unwrap();
        let mut io = FlashPtyIo {
            master: Box::new(FaultConsole {
                inner: pair.master,
                writer_fails,
            }),
            slave_path: pair.slave_path,
            slave_ref: pair.slave_ref,
        };
        let shutdown = EndpointShutdown::new(io.master.waker());
        let run = FlashRunCancel::new(&shutdown, io.master.waker());
        let coord = FlashCoordinator::new(
            m.mgr.clone(),
            Arc::new(McuPatternRegistry::default_registry()),
            m.clock.clone(),
            Arc::new(FakeUartExclusive {
                report: Mutex::new(HashMap::new()),
            }),
            factory,
            shutdown.clone(),
        );
        lock(&coord.shared)
            .rx_buffers
            .insert("COM0".into(), "舊資料".as_bytes().to_vec());
        let result = catch_unwind(AssertUnwindSafe(|| {
            coord.flash_session(
                &mut io,
                &run,
                "COM0",
                Held {
                    com: "COM0".into(),
                    probe_id: 87,
                    epoch: 3,
                },
                Some(115200),
                b"ACK",
            )
        }));
        assert_eq!(result.is_ok(), writer_fails);
        if let Err(panic) = result {
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"pump 測試中斷"));
        }
        assert!(run.is_cancelled());
        assert!(!shutdown.is_set(), "單次失敗不得停止整個端點");
        assert_eq!(coord.phase.load(Ordering::SeqCst), PHASE_FINALLY);
        assert!(lock(&coord.master_writer).is_none());
        assert!(lock(&coord.shared).active_com.is_none());
        assert!(!lock(&coord.shared).rx_buffers.contains_key("COM0"));
        assert!(lock(&coord.stalled).is_empty());
        assert_eq!(
            coord.flash_events_for_test(),
            vec![FlashEventRecord {
                com: "COM0".into(),
                kind: "FlashHolderGone",
                probe_id: 87,
            }]
        );
        if writer_fails {
            assert!(m
                .warnings()
                .iter()
                .any(|text| text.contains("writer refused")));
        }
    }
}
