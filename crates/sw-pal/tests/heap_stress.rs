//! H4：整個測試行程改用 `serialwrapd` 的配置器，多執行緒隨機操作並逐位元組核對。
//!
//! 圖樣用來抓「同一塊交給兩個人」「重新配置漏搬」「快取鏈寫進使用中的區塊」。Miri 下只縮小次數。
#![cfg(target_os = "linux")]

use std::alloc::{alloc, alloc_zeroed, dealloc, realloc, Layout};
use std::process::Command;
use std::sync::mpsc;

#[global_allocator]
static HEAP: sw_pal::heap::ProcessHeap = sw_pal::heap::ProcessHeap;

const THREADS: usize = 8;
const STEPS: usize = if cfg!(miri) { 150 } else { 60_000 };

struct Random(u64);
impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    /// 大多落在快取的級距內，其餘涵蓋 257 位元組以上到數十 KiB。
    fn size(&mut self) -> usize {
        match self.below(10) {
            0..=6 => 1 + self.below(300),
            7 | 8 => 1 + self.below(5_000),
            _ => 1 + self.below(if cfg!(miri) { 9_000 } else { 90_000 }),
        }
    }

    fn align(&mut self) -> usize {
        match self.below(4) {
            0 => 1 << self.below(13),
            _ => 1 << self.below(5),
        }
    }
}

struct Block {
    at: *mut u8,
    layout: Layout,
    seed: u8,
}
// SAFETY: 整塊的所有權隨訊息移交，不會同時存取。
unsafe impl Send for Block {}

impl Block {
    fn new(random: &mut Random) -> Self {
        let layout = Layout::from_size_align(random.size(), random.align()).unwrap();
        let zeroed = random.below(4) == 0;
        // SAFETY: 大小至少 1。
        let at = unsafe { if zeroed { alloc_zeroed(layout) } else { alloc(layout) } };
        assert!(!at.is_null() && at.addr().is_multiple_of(layout.align()), "{layout:?}");
        let block = Self { at, layout, seed: random.below(256) as u8 };
        if zeroed {
            assert!(block.bytes().iter().all(|byte| *byte == 0), "清零配置留有舊內容：{layout:?}");
        }
        block.fill();
        block
    }

    /// 只在內容已初始化（清零或 `fill`）後呼叫。
    fn bytes(&self) -> &[u8] {
        // SAFETY: 區塊有效、已初始化，且只有這裡存取。
        unsafe { std::slice::from_raw_parts(self.at, self.layout.size()) }
    }

    fn fill(&self) {
        for offset in 0..self.layout.size() {
            // SAFETY: `offset` 在區塊內。
            unsafe { self.at.add(offset).write(self.seed.wrapping_add(offset as u8)) };
        }
    }

    fn check(&self, len: usize) {
        for (offset, byte) in self.bytes()[..len].iter().enumerate() {
            assert_eq!(*byte, self.seed.wrapping_add(offset as u8), "{:?} 第 {offset} 位元組", self.layout);
        }
    }

    fn resize(&mut self, random: &mut Random) {
        let new_size = random.size();
        let kept = self.layout.size().min(new_size);
        self.check(self.layout.size());
        // SAFETY: 區塊以 `self.layout` 配置；新大小至少 1，進位到對齊後遠小於 `isize::MAX`。
        self.at = unsafe { realloc(self.at, self.layout, new_size) };
        assert!(!self.at.is_null() && self.at.addr().is_multiple_of(self.layout.align()));
        self.layout = Layout::from_size_align(new_size, self.layout.align()).unwrap();
        for offset in 0..kept {
            // SAFETY: 前 `kept` 位元組由 `realloc` 搬來，已初始化。
            assert_eq!(unsafe { self.at.add(offset).read() }, self.seed.wrapping_add(offset as u8));
        }
        self.fill();
    }

    fn free(self) {
        self.check(self.layout.size());
        // SAFETY: 區塊以 `self.layout` 配置，`self` 已被消耗，只釋放一次。
        unsafe { dealloc(self.at, self.layout) }
    }
}

/// 每條執行緒隨機配置、重新配置、釋放，並把部分區塊交給下一條執行緒釋放；結束時手上還有的交給主執行緒，
/// 在配置者都結束之後才釋放。
#[test]
fn random_operations_across_threads_keep_every_byte() {
    let (leftover, survivors) = mpsc::channel::<Block>();
    let (senders, receivers): (Vec<_>, Vec<_>) = (0..THREADS).map(|_| mpsc::channel::<Block>()).unzip();
    let threads: Vec<_> = receivers
        .into_iter()
        .enumerate()
        .map(|(index, inbox)| {
            let neighbour = senders[(index + 1) % THREADS].clone();
            let leftover = leftover.clone();
            std::thread::spawn(move || {
                let mut random = Random(0x9e37_79b9_7f4a_7c15 ^ (index as u64 + 1));
                let mut held = Vec::new();
                for _ in 0..STEPS {
                    match random.below(10) {
                        0..=4 if held.len() < 256 => held.push(Block::new(&mut random)),
                        _ if held.is_empty() => {}
                        5 | 6 => {
                            let index = random.below(held.len());
                            held[index].resize(&mut random);
                        }
                        // 鄰居可能已經結束；這時由自己釋放。
                        7 => {
                            let block = held.swap_remove(random.below(held.len()));
                            if let Err(returned) = neighbour.send(block) {
                                returned.0.free();
                            }
                        }
                        _ => held.swap_remove(random.below(held.len())).free(),
                    }
                    inbox.try_iter().for_each(Block::free);
                }
                held.into_iter().for_each(|block| leftover.send(block).unwrap());
                // 信箱裡剩的隨 `inbox` 丟棄前也要核對。
                inbox.try_iter().for_each(Block::free);
            })
        })
        .collect();
    drop((senders, leftover));
    for thread in threads {
        thread.join().unwrap();
    }
    let mut survived = 0;
    for block in survivors {
        block.free();
        survived += 1;
    }
    assert!(survived > 0, "沒有測到「配置者結束後才釋放」");
}

/// 給不出來的大小走標準的失敗回報，之後配置器照常可用。
#[test]
fn impossible_reservation_is_an_error_not_a_crash() {
    let mut buffer = vec![7u8; 300];
    assert!(buffer.try_reserve_exact(1 << 62).is_err());
    assert_eq!(buffer, [7u8; 300]);
    buffer.try_reserve_exact(5_000).unwrap();
    buffer.resize(5_000, 9);
    assert_eq!((buffer[299], buffer[300], buffer[4_999]), (7, 9, 9));
}

const EXHAUST_CHILD: &str = "SW_HEAP_STRESS_EXHAUST_CHILD";

/// 沒有處理失敗的配置由標準的 `handle_alloc_error` 結束行程，不會變成 panic 或卡在配置器鎖。
#[test]
#[cfg_attr(miri, ignore = "Miri 不支援產生子行程")]
fn unhandled_exhaustion_aborts_through_handle_alloc_error() {
    use std::os::unix::process::ExitStatusExt;

    if std::env::var_os(EXHAUST_CHILD).is_some() {
        // 預期中的 abort 不必留 core dump（部分主機寫一份要數十秒）。
        // SAFETY: 只改本行程的 dumpable 旗標。
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) }, 0);
        std::hint::black_box(Vec::<u8>::with_capacity(1 << 62));
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "unhandled_exhaustion_aborts_through_handle_alloc_error", "--nocapture"])
        .env(EXHAUST_CHILD, "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.signal(), Some(6), "{stderr}");
    assert!(stderr.contains("memory allocation of 4611686018427387904 bytes failed"), "{stderr}");
}
