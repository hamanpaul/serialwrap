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
    writes: Arc<Mutex<Vec<u8>>>,
    pump_entered: Arc<AtomicU64>,
}

struct AckWriter(Arc<Mutex<Vec<u8>>>);
impl ConsoleWriteHalf for AckWriter {
    fn try_write(&mut self, data: &[u8]) -> PalResult<usize> {
        lock(&self.0).extend_from_slice(data);
        Ok(data.len())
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
            Ok(Box::new(AckWriter(self.writes.clone())))
        }
    }
    fn wait_readable(&mut self, _: Option<Duration>) -> PalResult<Readiness> {
        self.pump_entered.fetch_add(1, Ordering::SeqCst);
        panic!("pump wait_readable 測試中斷")
    }
}

#[test]
fn writer_failure_and_pump_panic_both_clear_run_and_notify_holder_gone() {
    for (writer_fails, spawn_fails, joined) in [(true, false, true), (false, false, true),
        (false, false, false), (false, true, true)] {
        let m = support::ManagerRig::with(support::SHELL_PROFILE, Default::default(), None);
        let factory = Arc::new(FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty));
        let pair = factory.create_pty().unwrap();
        let writes = Arc::new(Mutex::new(Vec::new()));
        let pump_entered = Arc::new(AtomicU64::new(0));
        let mut io = FlashPtyIo {
            master: Box::new(FaultConsole {
                inner: pair.master,
                writer_fails,
                writes: writes.clone(),
                pump_entered: pump_entered.clone(),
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
        coord.test.holder_spawn_fail.store(spawn_fails, Ordering::SeqCst);
        *lock(&coord.test.holder_join) = Some(Box::new(move |holder| {
            let (done, received) = bounded(1);
            std::thread::spawn(move || {
                let _ = done.send(holder.join());
            });
            received.recv_timeout(Duration::from_secs(30))
                .expect("取消後 holder 必須退出").expect("holder 不可 panic");
            joined
        }));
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
        assert_eq!(result.is_ok(), writer_fails || spawn_fails);
        if let Err(panic) = result {
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"pump wait_readable 測試中斷"));
        }
        assert_eq!(pump_entered.load(Ordering::SeqCst), u64::from(!writer_fails && !spawn_fails));
        assert_eq!(*lock(&writes), if writer_fails || spawn_fails { b"".to_vec() } else { b"ACK".to_vec() });
        assert!(run.is_cancelled());
        assert!(!shutdown.is_set(), "單次失敗不得停止整個端點");
        assert_eq!(coord.phase.load(Ordering::SeqCst), PHASE_FINALLY);
        assert!(lock(&coord.master_writer).is_none());
        assert!(lock(&coord.shared).active_com.is_none());
        assert!(!lock(&coord.shared).rx_buffers.contains_key("COM0"));
        assert_eq!(*lock(&coord.stalled), if joined { vec![] } else { vec!["holder"] });
        assert_eq!(
            coord.flash_events_for_test(),
            vec![FlashEventRecord {
                com: "COM0".into(),
                kind: "FlashHolderGone",
                probe_id: 87,
            }]
        );
        if spawn_fails {
            assert!(m.warnings().iter().any(|text| text.contains("holder 測試啟動失敗")));
        }
        if !joined {
            assert!(m.warnings().iter().any(|text| text.contains("holder watch thread 未在")));
        }
        if writer_fails {
            assert!(m
                .warnings()
                .iter()
                .any(|text| text.contains("writer refused")));
        }
    }
}
