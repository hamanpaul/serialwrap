//! Windows ConsoleMux：以 `WSAPoll` 等待 TCP socket 與 loopback socket waker。

use crate::console_mux::{ConsoleMux, MuxEntry, MuxEvent, MuxHandle, MuxHandleInner, MuxId};
use crate::console_pty::{ConsoleIo, ConsoleListener};
use crate::console_tcp::windows::{read_socket, write_socket};
use crate::traits::{IoWaker, PalError, PalErrorKind, PalResult, ReadOutcome};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::io::AsRawSocket;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinSock::{
    WSAGetLastError, WSAPoll, POLLERR, POLLHUP, POLLRDNORM, POLLWRNORM, SOCKET, WSAEINTR, WSAPOLLFD,
};

enum Slot {
    Io(Box<dyn ConsoleIo>),
    Listener(Box<dyn ConsoleListener>),
}

struct Entry {
    socket: Option<SOCKET>,
    write_interest: bool,
    slot: Slot,
}

/// Winsock socket pair。pending 閘門讓連續 `wake()` 最多送出一個 byte。
pub(crate) struct WinWakePair {
    reader: TcpStream,
    writer: TcpStream,
    pending: Mutex<bool>,
}

impl WinWakePair {
    pub(crate) fn new() -> PalResult<Arc<WinWakePair>> {
        crate::console_tcp::windows::ensure_winsock()?;
        let listener =
            TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).map_err(map_std_io_error)?;
        let address = listener.local_addr().map_err(map_std_io_error)?;
        let writer = TcpStream::connect(address).map_err(map_std_io_error)?;
        let (reader, _) = listener.accept().map_err(map_std_io_error)?;
        reader.set_nonblocking(true).map_err(map_std_io_error)?;
        writer.set_nonblocking(true).map_err(map_std_io_error)?;
        Ok(Arc::new(WinWakePair {
            reader,
            writer,
            pending: Mutex::new(false),
        }))
    }

    pub(crate) fn read_socket(&self) -> SOCKET {
        self.reader.as_raw_socket() as SOCKET
    }

    pub(crate) fn drain(&self) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut buffer = [0u8; 128];
        loop {
            match (&self.reader).read(&mut buffer) {
                Ok(count) if count > 0 => continue,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                _ => break,
            }
        }
        *pending = false;
    }
}

impl IoWaker for WinWakePair {
    fn wake(&self) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *pending {
            return;
        }
        match (&self.writer).write(&[1]) {
            Ok(count) if count > 0 => *pending = true,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => *pending = true,
            _ => {}
        }
    }
}

/// 在 `WSAPoll` 上等待 socket 集合；逾時採毫秒向上取整並以單調時鐘維持期限。
pub(crate) fn poll_sockets(
    descriptors: &mut [WSAPOLLFD],
    timeout: Option<Duration>,
) -> PalResult<bool> {
    let start = Instant::now();
    let deadline = timeout.map(|duration| start.checked_add(duration));
    loop {
        for descriptor in descriptors.iter_mut() {
            descriptor.revents = 0;
        }
        let timeout_ms = match deadline {
            None => -1,
            Some(None) => i32::MAX,
            Some(Some(limit)) => duration_ms(limit.saturating_duration_since(Instant::now())),
        };
        // SAFETY: descriptors 是有效的 WSAPOLLFD 陣列，socket 由對應 listener／stream 持有。
        let status = unsafe {
            WSAPoll(
                descriptors.as_mut_ptr(),
                descriptors.len() as u32,
                timeout_ms,
            )
        };
        if status > 0 {
            if descriptors.iter().any(|descriptor| descriptor.revents != 0) {
                return Ok(true);
            }
            continue;
        }
        if status == 0 {
            match deadline {
                Some(Some(limit)) if Instant::now() >= limit => return Ok(false),
                _ => continue,
            }
        }
        // SAFETY: 讀取目前執行緒最近一次 Winsock 錯誤。
        let code = unsafe { WSAGetLastError() };
        if code == WSAEINTR {
            continue;
        }
        return Err(crate::traits::windows_wsa_error(code));
    }
}

fn duration_ms(remaining: Duration) -> i32 {
    if remaining.is_zero() {
        return 0;
    }
    remaining
        .as_nanos()
        .div_ceil(1_000_000)
        .min(i32::MAX as u128) as i32
}

pub struct WinConsoleMux {
    entries: BTreeMap<MuxId, Entry>,
    wake: Arc<WinWakePair>,
}

impl WinConsoleMux {
    pub fn create() -> PalResult<Box<dyn ConsoleMux>> {
        Ok(Box::new(WinConsoleMux {
            entries: BTreeMap::new(),
            wake: WinWakePair::new()?,
        }))
    }

    fn insert(
        &mut self,
        id: MuxId,
        handle: MuxHandle,
        slot: Slot,
        allow_com0com: bool,
    ) -> PalResult<()> {
        if self.entries.contains_key(&id) {
            return Err(PalError::plain(
                PalErrorKind::InvalidInput,
                format!("ConsoleMux：id {id} 已登記"),
            ));
        }
        let socket = match handle.0 {
            MuxHandleInner::WinSocket(socket) => Some(socket as SOCKET),
            MuxHandleInner::Com0com(channel) if allow_com0com => {
                crate::console_com0com::windows::bind_mux_waker(channel, &self.wake)?;
                None
            }
            _ => {
                return Err(PalError::plain(
                    PalErrorKind::Unsupported,
                    "ConsoleMux：handle 不屬於此 PAL",
                ));
            }
        };
        self.entries.insert(
            id,
            Entry {
                socket,
                write_interest: false,
                slot,
            },
        );
        Ok(())
    }
}

fn unknown_id(id: MuxId) -> PalError {
    PalError::plain(
        PalErrorKind::NotFound,
        format!("ConsoleMux：未登記的 io id {id}"),
    )
}

impl ConsoleMux for WinConsoleMux {
    fn add_io(&mut self, id: MuxId, io: Box<dyn ConsoleIo>) -> PalResult<()> {
        let handle = io.mux_handle();
        self.insert(id, handle, Slot::Io(io), true)
    }

    fn add_listener(&mut self, id: MuxId, listener: Box<dyn ConsoleListener>) -> PalResult<()> {
        let handle = listener.mux_handle();
        self.insert(id, handle, Slot::Listener(listener), false)
    }

    fn remove(&mut self, id: MuxId) -> Option<MuxEntry> {
        self.entries.remove(&id).map(|entry| {
            if let Slot::Io(io) = &entry.slot {
                if let MuxHandleInner::Com0com(channel) = io.mux_handle().0 {
                    crate::console_com0com::windows::unbind_mux_waker(channel);
                }
            }
            match entry.slot {
                Slot::Io(io) => MuxEntry::Io(io),
                Slot::Listener(listener) => MuxEntry::Listener(listener),
            }
        })
    }

    fn set_write_interest(&mut self, id: MuxId, on: bool) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.write_interest = on;
        }
    }

    fn wait(&mut self, timeout: Duration) -> PalResult<Vec<MuxEvent>> {
        let mut events = self.com0com_events();
        let mut descriptors = Vec::with_capacity(self.entries.len() + 1);
        descriptors.push(WSAPOLLFD {
            fd: self.wake.read_socket(),
            events: POLLRDNORM,
            revents: 0,
        });
        let mut socket_ids = Vec::with_capacity(self.entries.len());
        for (&id, entry) in &self.entries {
            let Some(socket) = entry.socket else {
                continue;
            };
            let mut events = POLLRDNORM;
            if entry.write_interest && matches!(entry.slot, Slot::Io(_)) {
                events |= POLLWRNORM;
            }
            descriptors.push(WSAPOLLFD {
                fd: socket,
                events,
                revents: 0,
            });
            socket_ids.push(id);
        }
        // com0com 的 level-ready 事件不能略過 socket poll；已有 serial event 時仍用零
        // timeout 合併同一輪已 ready 的 TCP listener／client events，避免餓死 TCP。
        let poll_timeout = if events.is_empty() {
            Some(timeout)
        } else {
            Some(Duration::ZERO)
        };
        // 測試決定性（二）：真實 WSAPoll 也是靜止判定的停放點（hub 的附加條件經 hint 併入）。以零逾時 WSAPoll 同一組
        // socket 判斷是否已有事件待處理；com0com 的到達經 mux waker 寫入喚醒 socket，同樣涵蓋。
        #[cfg(feature = "test-fakes")]
        let settle_park = {
            let watched: Vec<_> = descriptors.iter().map(|d| (d.fd, d.events)).collect();
            crate::fakes::settle::park(crate::fakes::settle::ParkSpec::new("ConsoleMux WSAPoll").pending(
                move || {
                    let mut probe: Vec<WSAPOLLFD> = watched
                        .iter()
                        .map(|&(fd, events)| WSAPOLLFD { fd, events, revents: 0 })
                        .collect();
                    // SAFETY: probe 為有效 WSAPOLLFD 陣列；零逾時不阻塞。停放守衛在 wait 返回前即 drop（drop 與本
                    // 述詞同在追蹤器鎖下），故 socket 於述詞執行期間仍由 mux 持有。
                    unsafe { WSAPoll(probe.as_mut_ptr(), probe.len() as u32, 0) > 0 }
                },
            ))
        };
        let polled = poll_sockets(&mut descriptors, poll_timeout);
        #[cfg(feature = "test-fakes")]
        drop(settle_park);
        if !polled? {
            return Ok(events);
        }
        if descriptors[0].revents != 0 {
            self.wake.drain();
            events.push(MuxEvent::Woken);
        }
        for (descriptor, id) in descriptors[1..].iter().zip(socket_ids) {
            let ready = descriptor.revents;
            if ready == 0 {
                continue;
            }
            let is_listener = matches!(
                self.entries.get(&id).map(|entry| &entry.slot),
                Some(Slot::Listener(_))
            );
            if is_listener {
                if ready & POLLRDNORM != 0 {
                    events.push(MuxEvent::Acceptable(id));
                }
                continue;
            }
            if ready & POLLRDNORM != 0 {
                events.push(MuxEvent::Readable(id));
            } else if ready & (POLLHUP | POLLERR) != 0 {
                events.push(MuxEvent::Hangup(id));
            }
            if ready & POLLWRNORM != 0 {
                events.push(MuxEvent::Writable(id));
            }
        }
        for event in self.com0com_events() {
            if !events.contains(&event) {
                events.push(event);
            }
        }
        Ok(events)
    }

    fn read(&mut self, id: MuxId, buffer: &mut [u8]) -> PalResult<ReadOutcome> {
        let entry = self.entries.get_mut(&id).ok_or_else(|| unknown_id(id))?;
        match &mut entry.slot {
            Slot::Io(io) => match io.mux_handle().0 {
                MuxHandleInner::WinSocket(socket) => read_socket(socket as SOCKET, buffer),
                MuxHandleInner::Com0com(_) => io.read(buffer, Some(Duration::ZERO)),
                _ => Err(unknown_id(id)),
            },
            Slot::Listener(_) => Err(unknown_id(id)),
        }
    }

    fn try_write(&mut self, id: MuxId, data: &[u8]) -> PalResult<usize> {
        let entry = self.entries.get_mut(&id).ok_or_else(|| unknown_id(id))?;
        match &mut entry.slot {
            Slot::Io(io) => match io.mux_handle().0 {
                MuxHandleInner::WinSocket(socket) => write_socket(socket as SOCKET, data),
                MuxHandleInner::Com0com(_) => io.try_write(data),
                _ => Err(unknown_id(id)),
            },
            Slot::Listener(_) => Err(unknown_id(id)),
        }
    }

    fn accept(&mut self, id: MuxId) -> PalResult<Option<(Box<dyn ConsoleIo>, String)>> {
        match self.entries.get_mut(&id) {
            Some(Entry {
                slot: Slot::Listener(listener),
                ..
            }) => listener.accept(Duration::ZERO),
            _ => Err(PalError::plain(
                PalErrorKind::NotFound,
                format!("ConsoleMux：未登記的 listener id {id}"),
            )),
        }
    }

    fn waker(&self) -> Arc<dyn IoWaker> {
        Arc::clone(&self.wake) as Arc<dyn IoWaker>
    }
}

impl WinConsoleMux {
    fn com0com_events(&self) -> Vec<MuxEvent> {
        self.entries
            .iter()
            .filter_map(|(&id, entry)| match &entry.slot {
                Slot::Io(io) => match io.mux_handle().0 {
                    MuxHandleInner::Com0com(channel)
                        if crate::console_com0com::windows::writer_failed(channel) =>
                    {
                        Some(MuxEvent::Hangup(id))
                    }
                    MuxHandleInner::Com0com(channel)
                        if crate::console_com0com::windows::collect_readable(channel) =>
                    {
                        Some(MuxEvent::Readable(id))
                    }
                    _ => None,
                },
                Slot::Listener(_) => None,
            })
            .collect()
    }
}

fn map_std_io_error(error: std::io::Error) -> PalError {
    error
        .raw_os_error()
        .map(crate::traits::windows_wsa_error)
        .unwrap_or_else(|| PalError::plain(PalErrorKind::Io, error.to_string()))
}

#[cfg(test)]
mod coverage_v053 {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ForeignListener {
        handle: MuxHandleInner,
        dropped: Arc<AtomicBool>,
    }
    impl Drop for ForeignListener {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }
    impl ConsoleListener for ForeignListener {
        fn endpoint(&self) -> String {
            "測試用無 socket listener".into()
        }
        fn accept(&mut self, _: Duration) -> PalResult<Option<(Box<dyn ConsoleIo>, String)>> {
            Ok(None)
        }
        fn mux_handle(&self) -> MuxHandle {
            MuxHandle(self.handle)
        }
    }

    #[test]
    fn invalid_handles_duplicates_and_wrong_slot_kinds_are_rejected_and_dropped() {
        let mut mux = WinConsoleMux::create().unwrap();
        for handle in [MuxHandleInner::Fake(123), MuxHandleInner::Com0com(u64::MAX)] {
            let dropped = Arc::new(AtomicBool::new(false));
            let error = mux
                .add_listener(
                    1,
                    Box::new(ForeignListener {
                        handle,
                        dropped: dropped.clone(),
                    }),
                )
                .unwrap_err();
            assert_eq!(error.kind, PalErrorKind::Unsupported);
            assert_eq!(error.py_message, "ConsoleMux：handle 不屬於此 PAL");
            assert!(dropped.load(Ordering::SeqCst));
            assert!(mux.remove(1).is_none());
        }
        let listener = crate::console_tcp::windows::bind().unwrap();
        let endpoint = listener.endpoint();
        mux.add_listener(1, listener).unwrap();
        let dropped = Arc::new(AtomicBool::new(false));
        let error = mux
            .add_listener(
                1,
                Box::new(ForeignListener {
                    handle: MuxHandleInner::Fake(123),
                    dropped: dropped.clone(),
                }),
            )
            .unwrap_err();
        assert_eq!(error.kind, PalErrorKind::InvalidInput);
        assert_eq!(error.py_message, "ConsoleMux：id 1 已登記");
        assert!(dropped.load(Ordering::SeqCst));
        for id in [1, 99] {
            let error = mux.read(id, &mut [0; 1]).unwrap_err();
            assert_eq!(error.kind, PalErrorKind::NotFound);
            assert_eq!(error.py_message, format!("ConsoleMux：未登記的 io id {id}"));
            let error = mux.try_write(id, b"x").unwrap_err();
            assert_eq!(error.kind, PalErrorKind::NotFound);
            assert_eq!(error.py_message, format!("ConsoleMux：未登記的 io id {id}"));
        }
        let error = mux.accept(99).err().unwrap();
        assert_eq!(error.kind, PalErrorKind::NotFound);
        assert_eq!(error.py_message, "ConsoleMux：未登記的 listener id 99");
        match mux.remove(1) {
            Some(MuxEntry::Listener(listener)) => assert_eq!(listener.endpoint(), endpoint),
            _ => panic!("拒絕重複 id 不得覆蓋原 listener"),
        }
        assert!(mux.remove(1).is_none());
    }

    #[test]
    fn loopback_events_payload_and_coalesced_wake_are_observed() {
        let mut mux = WinConsoleMux::create().unwrap();
        let listener = crate::console_tcp::windows::bind().unwrap();
        let endpoint = listener.endpoint().parse().unwrap();
        mux.add_listener(1, listener).unwrap();
        let mut peer = TcpStream::connect_timeout(&endpoint, Duration::from_secs(120)).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        assert!(mux
            .wait(Duration::from_secs(120))
            .unwrap()
            .contains(&MuxEvent::Acceptable(1)));
        let (io, address) = mux.accept(1).unwrap().unwrap();
        assert_eq!(address, peer.local_addr().unwrap().to_string());
        mux.add_io(2, io).unwrap();
        assert!(mux.accept(1).unwrap().is_none());
        let error = mux.accept(2).err().unwrap();
        assert_eq!(error.kind, PalErrorKind::NotFound);
        assert_eq!(error.py_message, "ConsoleMux：未登記的 listener id 2");
        let mut buffer = [0; 4];
        assert_eq!(mux.read(2, &mut buffer).unwrap(), ReadOutcome::TimedOut);
        peer.write_all(b"read").unwrap();
        let mut count = 0;
        while count < buffer.len() {
            assert!(mux
                .wait(Duration::from_secs(120))
                .unwrap()
                .contains(&MuxEvent::Readable(2)));
            match mux.read(2, &mut buffer[count..]).unwrap() {
                ReadOutcome::Data(n) if n > 0 => count += n,
                other => panic!("可讀事件必須交回資料：{other:?}"),
            }
        }
        assert_eq!(&buffer, b"read");
        mux.set_write_interest(2, true);
        let mut count = 0;
        while count < 4 {
            assert!(mux
                .wait(Duration::from_secs(120))
                .unwrap()
                .contains(&MuxEvent::Writable(2)));
            let written = mux.try_write(2, &b"sent"[count..]).unwrap();
            assert!(written > 0);
            count += written;
        }
        mux.set_write_interest(2, false);
        peer.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"sent");
        assert!(matches!(mux.remove(2), Some(MuxEntry::Io(_))));
        assert_eq!(
            peer.read(&mut buffer).unwrap(),
            0,
            "移出後 Drop 必須關閉連線"
        );
        assert!(matches!(mux.remove(1), Some(MuxEntry::Listener(_))));
        let wake = mux.waker();
        wake.wake();
        wake.wake();
        assert_eq!(
            mux.wait(Duration::from_secs(120)).unwrap(),
            vec![MuxEvent::Woken]
        );
        assert!(mux.wait(Duration::ZERO).unwrap().is_empty());
    }

    #[test]
    fn native_and_plain_io_errors_keep_their_fields() {
        let error = map_std_io_error(std::io::Error::from_raw_os_error(10061));
        assert_eq!(error.kind, PalErrorKind::ConnectionRefused);
        assert_eq!(error.winerror, Some(10061));
        assert_eq!(error.os_code, Some(10061));
        let error = map_std_io_error(std::io::Error::other("本測試的自訂錯誤"));
        assert_eq!(error.kind, PalErrorKind::Io);
        assert_eq!(error.winerror, None);
        assert_eq!(error.py_message, "本測試的自訂錯誤");
    }
}
