//! 為 `serialwrapd` 準備的行程配置器（v053 裁決 M1～M5）。
//!
//! **目前沒有任何發布的執行檔採用。** M6 量測觸發規格 12.12 的停損：8 路全速 RX 的 CPU 為系統配置器的 1.16 倍，
//! 放寬級距後仍不過，所以 `serialwrapd` 維持系統配置器。只有 `tests/heap_stress.rs` 與 `tests/alloc_fork_safety.rs`
//! 以 `#[global_allocator]` 宣告它。重新啟用要先重量（例如 D1 合併後）並取得裁決，再在 `crates/sw-daemon/src/main.rs`
//! 加回宣告；`tests/test_rust_allocator_guards.py` 的 M1 守門也要一起改。
//!
//! # Linux
//!
//! 全行程一個 dlmalloc heap、一把鎖（取代 glibc 每執行緒一個 arena），前面加每執行緒的小區塊快取：
//!
//! - 256 位元組以下、對齊 16 以下的請求以 16 位元組為一級走快取；落空時上鎖一次取 [`REFILL`] 個。
//! - 每執行緒快取上限 [`THREAD_BUDGET`]。超過時該次釋放直接還 heap，並在同一次上鎖把快取降到 [`LOW_WATER`]：只負責
//!   釋放的執行緒（別人配置、它釋放）因此每次上鎖還一批，不是每塊各上鎖一次。執行緒結束時全部歸還。
//! - 其餘請求上鎖後直接走 heap。
//!
//! 配置與釋放路徑的限制（M3）：
//!
//! - **不遞迴**：快取放在常數初始化、沒有解構子的 TLS（std 登記 TLS 解構子時可能配置記憶體）；歸還動作掛在
//!   `pthread_key` 的解構函式。持有 heap 鎖期間只呼叫 dlmalloc 與它的 `mmap`／`mremap`／`munmap`。
//! - **不 panic**：dlmalloc 帶大小的 `free`／`realloc` 會以 `assert!` 核對區塊大小；持鎖時 panic，panic hook 再配置就會自鎖，
//!   所以一律用不核對的 `c_*` 介面。配置失敗回 null，由呼叫端走標準的 `handle_alloc_error`。
//!
//! fork 安全（M4）：glibc 的 malloc 在 fork 時會接管自己的鎖，這裡沒有。子行程在 fork 後、exec 前走到 heap 鎖，而鎖正由
//! 別的執行緒持有時，就會永遠卡住。因此 `pre_exec` closure 與非同步訊號 handler 一律不得配置記憶體，由
//! `tests/alloc_fork_safety.rs` 與 `tests/test_rust_allocator_guards.py` 守門。
//!
//! # 其他平台
//!
//! 逐一轉給 `std::alloc::System`，行為與沒有宣告 `#[global_allocator]` 相同。

/// 可當 `#[global_allocator]` 的配置器；沒有環境變數或執行期開關（M5）。
pub struct ProcessHeap;

#[cfg(target_os = "linux")]
mod linux {
    use std::alloc::{GlobalAlloc, Layout};
    use std::cell::Cell;
    use std::ptr;
    use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

    use dlmalloc::Dlmalloc;

    use super::ProcessHeap;

    /// 級距；也是 dlmalloc 保證的自然對齊（`2 * size_of::<usize>()`）。
    const GRANULE: usize = 2 * size_of::<usize>();
    const CLASSES: usize = 16;
    /// 走快取的最大請求。
    const MAX_SMALL: usize = 256;
    /// 每執行緒快取的總量上限。
    const THREAD_BUDGET: usize = 4096;
    /// 快取落空時一次向 heap 取的個數（多取的放進快取），降低上鎖次數。
    const REFILL: usize = 4;
    /// 快取滿了必須還 heap 時，同一次上鎖還到剩下這個量。
    const LOW_WATER: usize = THREAD_BUDGET / 2;

    const _: () = assert!(GRANULE * CLASSES == MAX_SMALL && GRANULE >= size_of::<*mut u8>());
    // 有解構子的 TLS 會在首次使用時登記解構函式，可能配置記憶體而遞迴。
    const _: () = assert!(!std::mem::needs_drop::<Cache>());

    static HEAP: Mutex<Dlmalloc> = Mutex::new(Dlmalloc::new());

    /// 持有 heap 鎖期間的操作；全部只呼叫 dlmalloc 不會 panic 的 `c_*` 介面。
    struct Heap(MutexGuard<'static, Dlmalloc>);

    impl Heap {
        fn lock() -> Self {
            #[cfg(test)]
            probe::count_lock();
            // 持鎖期間沒有會 panic 的程式，中毒旗標不代表資料損壞。
            Self(HEAP.lock().unwrap_or_else(PoisonError::into_inner))
        }

        /// 配置失敗回 null。`align` 必須是 2 的次方。
        fn take(&mut self, size: usize, align: usize) -> *mut u8 {
            #[cfg(test)]
            if probe::should_fail() {
                return ptr::null_mut();
            }
            // SAFETY: `c_memalign` 對大小沒有前提，過大時回 null；`align` 來自合法的 `Layout`，必為 2 的次方。
            let block = unsafe { self.0.c_memalign(align, size) };
            #[cfg(test)]
            probe::count_taken(block);
            block
        }

        /// # Safety
        ///
        /// `block` 必須由本 heap 配置、尚未釋放，且之後不再使用。
        unsafe fn give(&mut self, block: *mut u8) {
            #[cfg(test)]
            probe::count_given();
            // SAFETY: 由呼叫端保證。
            unsafe { self.0.c_free(block) }
        }

        /// 失敗回 null 且 `block` 仍有效；成功時 `block` 失效。
        ///
        /// # Safety
        ///
        /// `block` 必須由本 heap 配置且尚未釋放；結果只保證自然對齊，所以原請求的對齊不得超過 [`GRANULE`]。
        unsafe fn resize(&mut self, block: *mut u8, new_size: usize) -> *mut u8 {
            #[cfg(test)]
            if probe::should_fail() {
                return ptr::null_mut();
            }
            // SAFETY: 由呼叫端保證。
            unsafe { self.0.c_realloc(block, new_size) }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Phase {
        /// 尚未登記執行緒結束時的歸還動作。
        New,
        /// 已登記，可使用快取。
        Active,
        /// 登記中、登記失敗或執行緒結束中：一律直接走 heap，快取保持空的。
        Direct,
    }

    /// 每執行緒快取。每一級是一條單向鏈，空閒區塊以自己的前 8 位元組存下一個指標；鏈上每塊都由 heap 以該級的大小配置。
    struct Cache {
        heads: [Cell<*mut u8>; CLASSES],
        /// 鏈上區塊的總大小，恆 ≤ [`THREAD_BUDGET`]。
        bytes: Cell<usize>,
        phase: Cell<Phase>,
    }

    thread_local! {
        static CACHE: Cache = const {
            Cache {
                heads: [const { Cell::new(ptr::null_mut()) }; CLASSES],
                bytes: Cell::new(0),
                phase: Cell::new(Phase::New),
            }
        };
    }

    impl Cache {
        fn usable(&self) -> bool {
            match self.phase.get() {
                Phase::Active => true,
                Phase::Direct => false,
                Phase::New => self.register(),
            }
        }

        /// 本執行緒第一次使用時登記歸還動作。登記失敗就不用快取，否則執行緒結束時會洩漏。
        #[cold]
        fn register(&self) -> bool {
            // 先標成 Direct：登記期間若有人配置記憶體，直接走 heap，不會重入這裡。
            self.phase.set(Phase::Direct);
            let Some(key) = exit_key() else {
                return false;
            };
            // SAFETY: `key` 由 `pthread_key_create` 建立且從不刪除；值只需非 null，解構函式不解參考它。
            // glibc 若為此配置記憶體，用的是自己的 malloc，不經過本配置器。
            let registered = unsafe { libc::pthread_setspecific(key, ptr::from_ref(self).cast()) } == 0;
            if registered {
                self.phase.set(Phase::Active);
            }
            registered
        }

        fn pop(&self, class: usize) -> *mut u8 {
            let Some(head) = self.heads.get(class) else {
                return ptr::null_mut();
            };
            let block = head.get();
            if !block.is_null() {
                // SAFETY: 非 null 的鏈首由 `push` 放入：區塊至少 16 位元組、對齊 16，前 8 位元組是有效的下一個指標；
                // 快取只由本執行緒存取。
                head.set(unsafe { block.cast::<*mut u8>().read() });
                self.bytes.set(self.bytes.get().saturating_sub(class_size(class)));
            }
            block
        }

        /// 放得下就收進快取；回傳是否已收下。
        ///
        /// # Safety
        ///
        /// `block` 必須由 heap 以 `class_size(class)` 配置，且呼叫端不再使用（收下時所有權移交快取）。
        unsafe fn push(&self, block: *mut u8, class: usize) -> bool {
            let bytes = self.bytes.get().saturating_add(class_size(class));
            let Some(head) = self.heads.get(class).filter(|_| bytes <= THREAD_BUDGET) else {
                return false;
            };
            // SAFETY: 呼叫端保證區塊已無人使用、至少 16 位元組且對齊 16，可放下一個指標。
            unsafe { block.cast::<*mut u8>().write(head.get()) };
            head.set(block);
            self.bytes.set(bytes);
            true
        }

        /// 收進快取；放不下時上鎖一次，把這塊連同快取裡的區塊還給 heap，直到快取量不超過 [`LOW_WATER`]。
        /// 先還同一級，再依序還其他級。
        ///
        /// # Safety
        ///
        /// 同 [`Cache::push`]；呼叫後區塊一律不歸呼叫端。
        unsafe fn keep(&self, block: *mut u8, class: usize) {
            // SAFETY: 由呼叫端保證。
            if unsafe { self.push(block, class) } {
                return;
            }
            let mut heap = Heap::lock();
            // SAFETY: 區塊沒有收進快取，所有權仍在這裡；由呼叫端保證來自 heap 且不再使用。
            unsafe { heap.give(block) };
            for offset in 0..CLASSES {
                let class = (class + offset) % CLASSES;
                while self.bytes.get() > LOW_WATER {
                    let spare = self.pop(class);
                    if spare.is_null() {
                        break;
                    }
                    // SAFETY: `pop` 交出的區塊已離開快取；鏈上區塊都由 heap 配置，沒有其他使用者。
                    unsafe { heap.give(spare) };
                }
            }
        }

        /// 上鎖一次，取一塊給呼叫端，再視額度多取幾塊放進快取。
        fn refill(&self, class: usize) -> *mut u8 {
            let size = class_size(class);
            let mut heap = Heap::lock();
            let first = heap.take(size, GRANULE);
            for _ in 1..REFILL {
                if first.is_null() || self.bytes.get().saturating_add(size) > THREAD_BUDGET {
                    break;
                }
                let block = heap.take(size, GRANULE);
                if block.is_null() {
                    break;
                }
                // SAFETY: `block` 剛由 heap 以這一級的大小配置，沒有其他使用者。
                if !unsafe { self.push(block, class) } {
                    // SAFETY: 同上；沒有收進快取，所有權仍在這裡。
                    unsafe { heap.give(block) };
                    break;
                }
            }
            first
        }

        /// 把整條快取還給 heap；之後本執行緒的配置與釋放都直接走 heap。
        fn retire(&self) {
            self.phase.set(Phase::Direct);
            let mut heap = Heap::lock();
            for head in &self.heads {
                let mut block = head.replace(ptr::null_mut());
                while !block.is_null() {
                    // SAFETY: 鏈上區塊由 `push` 放入，前 8 位元組是有效的下一個指標；先讀出再釋放。
                    let next = unsafe { block.cast::<*mut u8>().read() };
                    // SAFETY: 鏈上區塊由 heap 配置，已自鏈上移除，不會再被使用。
                    unsafe { heap.give(block) };
                    block = next;
                }
            }
            self.bytes.set(0);
        }
    }

    /// 執行緒結束時觸發歸還的 key，全行程一個、不刪除。建立失敗回 `None`，所有執行緒改為直接走 heap。
    fn exit_key() -> Option<libc::pthread_key_t> {
        #[cfg(test)]
        if probe::key_unavailable() {
            return None;
        }
        // `OnceLock` 以 futex 等待，不配置記憶體。
        static KEY: OnceLock<Option<libc::pthread_key_t>> = OnceLock::new();
        *KEY.get_or_init(|| {
            let mut key: libc::pthread_key_t = 0;
            // SAFETY: `key` 是有效的輸出位置；`on_thread_exit` 符合解構函式的簽章，且在行程存續期間有效。
            (unsafe { libc::pthread_key_create(&mut key, Some(on_thread_exit)) } == 0).then_some(key)
        })
    }

    /// `pthread_key` 解構函式。glibc 先跑 `__cxa_thread_atexit_impl` 登記的 TLS 解構子，再跑這裡；之後仍可能有其他 key 的
    /// 解構函式釋放記憶體，由 [`Phase::Direct`] 接住。
    unsafe extern "C" fn on_thread_exit(_registered: *mut libc::c_void) {
        // 沒有解構子的 TLS 在執行緒結束前都可存取，`try_with` 不會失敗。
        let _ = CACHE.try_with(Cache::retire);
    }

    const fn class_size(class: usize) -> usize {
        class.saturating_add(1).saturating_mul(GRANULE)
    }

    /// 走快取的級別；不走快取回 `None`。大小 0 視為最小一級（`GlobalAlloc` 不允許，仍給出一致的結果）。
    const fn class_of(size: usize) -> Option<usize> {
        if size <= MAX_SMALL {
            Some(size.saturating_sub(1) / GRANULE)
        } else {
            None
        }
    }

    /// 對齊不超過 [`GRANULE`] 的配置；失敗回 null。
    #[inline(never)]
    extern "C" fn allocate(size: usize) -> *mut u8 {
        let Some(class) = class_of(size) else {
            return allocate_direct(size, GRANULE);
        };
        CACHE
            .try_with(|cache| {
                cache.usable().then(|| {
                    let block = cache.pop(class);
                    if block.is_null() {
                        cache.refill(class)
                    } else {
                        block
                    }
                })
            })
            .ok()
            .flatten()
            .unwrap_or_else(|| allocate_direct(class_size(class), GRANULE))
    }

    /// 不經快取，直接向 heap 要；失敗回 null。對齊超過 [`GRANULE`] 的配置一律走這裡。
    #[inline(never)]
    extern "C" fn allocate_direct(size: usize, align: usize) -> *mut u8 {
        Heap::lock().take(size, align)
    }

    /// # Safety
    ///
    /// `block` 必須由 [`allocate`] 或 [`reallocate`] 以同一個 `size` 取得且尚未釋放，之後不再使用。
    #[inline(never)]
    unsafe extern "C" fn release(block: *mut u8, size: usize) {
        if let Some(class) = class_of(size) {
            let handled = CACHE.try_with(|cache| {
                let usable = cache.usable();
                if usable {
                    // SAFETY: 同一個大小必得同一級，該區塊當初就是以這一級的大小配置；所有權由呼叫端交出。
                    unsafe { cache.keep(block, class) };
                }
                usable
            });
            if handled.unwrap_or(false) {
                return;
            }
        }
        // SAFETY: 呼叫端保證區塊來自本 heap 且不再使用；不能用快取。
        unsafe { release_direct(block) }
    }

    /// 不經快取，直接還給 heap。
    ///
    /// # Safety
    ///
    /// `block` 必須來自本 heap 且尚未釋放，之後不再使用。
    #[inline(never)]
    unsafe extern "C" fn release_direct(block: *mut u8) {
        // SAFETY: 由呼叫端保證。
        unsafe { Heap::lock().give(block) }
    }

    /// 失敗回 null 且 `block` 仍有效；成功時改用回傳的區塊。
    ///
    /// # Safety
    ///
    /// 同 [`release`]，但失敗時 `block` 仍歸呼叫端。
    #[inline(never)]
    unsafe extern "C" fn reallocate(block: *mut u8, size: usize, new_size: usize) -> *mut u8 {
        match (class_of(size), class_of(new_size)) {
            (Some(old), Some(new)) if old == new => return block,
            // SAFETY: 兩邊都不是小區塊，`block` 直接來自 heap、只要求自然對齊，由呼叫端保證仍有效。
            (None, None) => return unsafe { Heap::lock().resize(block, new_size) },
            _ => {}
        }
        // 跨級，或大小區塊互換：另外配置再搬。
        let moved = allocate(new_size);
        if !moved.is_null() {
            // SAFETY: 新舊區塊不重疊，複製長度不超過任一方；搬完後舊區塊不再使用。
            unsafe {
                ptr::copy_nonoverlapping(block, moved, size.min(new_size));
                release(block, size);
            }
        }
        moved
    }

    /// 失敗回 null 且 `block` 仍有效；成功時改用回傳的區塊。
    ///
    /// # Safety
    ///
    /// 同 [`release_direct`]，但失敗時 `block` 仍歸呼叫端；`size` 是 `block` 目前的大小，`align` 是配置時的對齊。
    #[inline(never)]
    unsafe extern "C" fn reallocate_aligned(block: *mut u8, size: usize, align: usize, new_size: usize) -> *mut u8 {
        // `c_realloc` 只保證自然對齊，所以一律另外配置再搬。
        let moved = allocate_direct(new_size, align);
        if !moved.is_null() {
            // SAFETY: 新舊區塊不重疊，複製長度不超過任一方；搬完後舊區塊不再使用。
            unsafe {
                ptr::copy_nonoverlapping(block, moved, size.min(new_size));
                release_direct(block);
            }
        }
        moved
    }

    // 四個入口內聯，實際工作在上面不內聯的函式：呼叫點的對齊幾乎都是編譯期常數，內聯後只剩一次直接呼叫，
    // 不必傳 `self` 與對齊；快取路徑若也展開到每個配置點，執行檔會明顯變大。工作函式宣告為 `extern "C"`：
    // `GlobalAlloc` 不允許 unwind，這個 ABI 讓萬一發生的 panic 直接中止，呼叫點也就不必產生清理碼。
    //
    // SAFETY: 回傳的區塊不是 null 就至少有請求的大小與對齊（小區塊取整級、自然對齊 16；其餘由 `c_memalign` 保證），
    // 在釋放前不會再交給別人：快取只由本執行緒存取，heap 由鎖序列化。同一區塊的 `layout.align()` 不變，所以配置、
    // 重新配置與釋放必定走同一組函式。四個入口都不會 unwind。
    unsafe impl GlobalAlloc for ProcessHeap {
        #[inline]
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            match layout.align() {
                ..=GRANULE => allocate(layout.size()),
                align => allocate_direct(layout.size(), align),
            }
        }

        #[inline]
        unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
            // SAFETY: 由 `GlobalAlloc::dealloc` 的呼叫端保證區塊有效且 `layout` 與配置時相同。
            unsafe {
                match layout.align() {
                    ..=GRANULE => release(block, layout.size()),
                    _ => release_direct(block),
                }
            }
        }

        #[inline]
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            // SAFETY: 前提與 `alloc` 相同，由呼叫端保證。
            let block = unsafe { self.alloc(layout) };
            if !block.is_null() {
                // 在鎖外清零。SAFETY: 區塊至少有 `layout.size()` 位元組，剛配置、沒有其他使用者。
                unsafe { block.write_bytes(0, layout.size()) };
            }
            block
        }

        #[inline]
        unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            // SAFETY: 由 `GlobalAlloc::realloc` 的呼叫端保證區塊有效且 `layout` 與配置時相同。
            unsafe {
                match layout.align() {
                    ..=GRANULE => reallocate(block, layout.size(), new_size),
                    align => reallocate_aligned(block, layout.size(), align, new_size),
                }
            }
        }
    }

    /// 單元測試用的計數與故障注入；不進任何產品執行檔。
    #[cfg(test)]
    mod probe {
        use std::cell::Cell;
        use std::sync::atomic::{AtomicIsize, Ordering};

        /// 已向 heap 取用、尚未歸還的區塊數（含停在各執行緒快取裡的）。
        static LIVE: AtomicIsize = AtomicIsize::new(0);

        thread_local! {
            static LOCKS: Cell<usize> = const { Cell::new(0) };
            /// 還可以成功幾次；`None` 表示不注入失敗。
            static FAIL_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
            static NO_KEY: Cell<bool> = const { Cell::new(false) };
        }

        pub(super) fn count_lock() {
            LOCKS.set(LOCKS.get() + 1);
        }

        pub(super) fn count_taken(block: *mut u8) {
            if !block.is_null() {
                LIVE.fetch_add(1, Ordering::SeqCst);
            }
        }

        pub(super) fn count_given() {
            LIVE.fetch_sub(1, Ordering::SeqCst);
        }

        pub(super) fn should_fail() -> bool {
            match FAIL_AFTER.get() {
                None => false,
                Some(0) => true,
                Some(left) => {
                    FAIL_AFTER.set(Some(left - 1));
                    false
                }
            }
        }

        pub(super) fn key_unavailable() -> bool {
            NO_KEY.get()
        }

        /// 本執行緒取 heap 鎖的次數。
        pub(super) fn locks() -> usize {
            LOCKS.get()
        }

        pub(super) fn live() -> isize {
            LIVE.load(Ordering::SeqCst)
        }

        pub(super) fn fail_after(successes: Option<usize>) {
            FAIL_AFTER.set(successes);
        }

        pub(super) fn deny_key() {
            NO_KEY.set(true);
        }
    }

    #[cfg(test)]
    mod tests {
        use std::collections::HashSet;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;

        use super::*;

        /// Miri 逐指令解譯，次數縮小。
        const fn times(native: usize, miri: usize) -> usize {
            if cfg!(miri) {
                miri
            } else {
                native
            }
        }

        /// 未歸還區塊數是全行程的計數，所以測試逐一執行。
        fn serial() -> MutexGuard<'static, ()> {
            static GATE: Mutex<()> = Mutex::new(());
            GATE.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// 在新執行緒（快取全空）執行，並等到執行緒結束的歸還動作也跑完。
        fn on_fresh_thread<T: Send>(work: impl FnOnce() -> T + Send) -> T {
            std::thread::scope(|scope| scope.spawn(work).join().unwrap())
        }

        /// 一塊寫滿圖樣的區塊；讀寫都涵蓋請求的每個位元組。
        struct Block {
            at: *mut u8,
            layout: Layout,
            seed: u8,
        }
        // SAFETY: 測試把整塊的所有權移交給另一條執行緒，不會同時存取。
        unsafe impl Send for Block {}

        impl Block {
            fn new(size: usize, align: usize, seed: u8) -> Self {
                let layout = Layout::from_size_align(size, align).unwrap();
                // SAFETY: 本配置器接受大小 0（視為最小一級）；其餘符合 `alloc` 的前提。
                let at = unsafe { ProcessHeap.alloc(layout) };
                assert!(!at.is_null() && at.addr().is_multiple_of(align), "{layout:?}");
                let block = Self { at, layout, seed };
                block.fill();
                block
            }

            fn fill(&self) {
                for offset in 0..self.layout.size() {
                    // SAFETY: `offset` 在請求的大小內。
                    unsafe { self.at.add(offset).write(self.seed ^ offset as u8) };
                }
            }

            fn check(&self, len: usize) {
                for offset in 0..len {
                    // SAFETY: `offset` 在請求的大小內，且已由 `fill` 寫入。
                    let found = unsafe { self.at.add(offset).read() };
                    assert_eq!(found, self.seed ^ offset as u8, "{:?} 第 {offset} 位元組", self.layout);
                }
            }

            /// 失敗時回傳 false，原區塊不變。
            fn resize(&mut self, new_size: usize) -> bool {
                // SAFETY: 區塊以 `self.layout` 配置且未釋放。
                let moved = unsafe { ProcessHeap.realloc(self.at, self.layout, new_size) };
                if moved.is_null() {
                    self.check(self.layout.size());
                    return false;
                }
                assert!(moved.addr().is_multiple_of(self.layout.align()));
                let kept = self.layout.size().min(new_size);
                self.at = moved;
                self.layout = Layout::from_size_align(new_size, self.layout.align()).unwrap();
                self.check(kept);
                self.fill();
                true
            }

            fn free(self) {
                self.check(self.layout.size());
                // SAFETY: 區塊以 `self.layout` 配置且未釋放；`self` 已被消耗。
                unsafe { ProcessHeap.dealloc(self.at, self.layout) }
            }
        }

        /// 本執行緒快取的（記帳位元組數，沿鏈實算位元組數）。
        fn cached() -> (usize, usize) {
            CACHE.with(|cache| {
                let mut actual = 0;
                for (class, head) in cache.heads.iter().enumerate() {
                    let mut block = head.get();
                    while !block.is_null() {
                        actual += class_size(class);
                        // SAFETY: 鏈上區塊的前 8 位元組是下一個指標。
                        block = unsafe { block.cast::<*mut u8>().read() };
                    }
                }
                (cache.bytes.get(), actual)
            })
        }

        /// 兩種算法必須一致且不超過上限，回傳目前快取量。
        fn cached_within_budget() -> usize {
            let (recorded, actual) = cached();
            assert_eq!(recorded, actual, "記帳與鏈上實際大小不符");
            assert!(actual <= THREAD_BUDGET, "快取 {actual} 位元組，超過上限");
            actual
        }

        struct Random(u64);
        impl Random {
            fn below(&mut self, limit: usize) -> usize {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                (self.0 % limit as u64) as usize
            }
        }

        #[test]
        fn class_table_covers_boundaries() {
            for (size, expected) in [
                (0, Some(0)),
                (1, Some(0)),
                (16, Some(0)),
                (17, Some(1)),
                (32, Some(1)),
                (240, Some(14)),
                (241, Some(15)),
                (256, Some(15)),
                (257, None),
                (usize::MAX, None),
            ] {
                assert_eq!(class_of(size), expected, "大小 {size}");
                if let Some(class) = expected {
                    assert!(class < CLASSES && size <= class_size(class));
                }
            }
        }

        #[test]
        fn every_size_and_alignment_is_usable() {
            let _gate = serial();
            let baseline = probe::live();
            on_fresh_thread(|| {
                for align in [1, 2, 8, 16, 32, 64, 4096] {
                    for size in (0..=300).step_by(times(1, 23)).chain([1023, 4096, 70_000]) {
                        let first = Block::new(size, align, 0x5a);
                        let second = Block::new(size, align, 0xa5);
                        let before = cached();
                        first.free();
                        assert!(align <= GRANULE || cached() == before, "對齊 {align} 的區塊不得進快取");
                        // 剛寫過圖樣的區塊會被重用；清零配置必須真的清掉。
                        let layout = Layout::from_size_align(size, align).unwrap();
                        // SAFETY: 同 `Block::new`。
                        let zeroed = unsafe { ProcessHeap.alloc_zeroed(layout) };
                        assert!(!zeroed.is_null() && zeroed.addr().is_multiple_of(align));
                        for offset in 0..size {
                            // SAFETY: `offset` 在請求的大小內，且已清零。
                            assert_eq!(unsafe { zeroed.add(offset).read() }, 0, "{layout:?}");
                        }
                        // SAFETY: 以同一組 layout 配置，只釋放一次。
                        unsafe { ProcessHeap.dealloc(zeroed, layout) };
                        second.free();
                    }
                }
            });
            assert_eq!(probe::live(), baseline);
        }

        #[test]
        fn realloc_across_classes_keeps_contents() {
            let _gate = serial();
            let baseline = probe::live();
            on_fresh_thread(|| {
                let sizes = [1, 16, 17, 255, 256, 257, 4096, 70_000];
                for align in [1, 16, 64] {
                    for from in sizes {
                        for to in sizes {
                            let mut block = Block::new(from, align, 0x3c);
                            assert!(block.resize(to));
                            block.free();
                            cached_within_budget();
                        }
                    }
                }
            });
            assert_eq!(probe::live(), baseline);
        }

        /// H1：暖機後的小區塊配置與釋放不上鎖。
        #[test]
        fn warm_small_blocks_never_lock() {
            let _gate = serial();
            for class in 0..CLASSES {
                let locks = on_fresh_thread(|| {
                    let size = class_size(class);
                    Block::new(size, 16, 1).free();
                    let warmed = probe::locks();
                    for round in 0..times(10_000, 50) {
                        Block::new(size, 16, round as u8).free();
                    }
                    probe::locks() - warmed
                });
                assert_eq!(locks, 0, "{} 位元組級", class_size(class));
            }
        }

        /// 落空時一次上鎖多取幾塊，連續配置的上鎖次數才會低於配置次數。
        #[test]
        fn refill_batches_blocks_under_one_lock() {
            let _gate = serial();
            on_fresh_thread(|| {
                let before = probe::locks();
                let blocks: Vec<_> = (0..REFILL * 8).map(|_| Block::new(48, 8, 7)).collect();
                assert_eq!(probe::locks() - before, 8);
                blocks.into_iter().for_each(Block::free);
            });
        }

        /// H2：隨機操作的每一步，快取都不超過上限且記帳正確。
        #[test]
        fn cache_never_exceeds_budget() {
            let _gate = serial();
            let baseline = probe::live();
            let peak = on_fresh_thread(|| {
                let mut random = Random(0x9e37_79b9_7f4a_7c15);
                let mut held = Vec::new();
                let mut peak = 0;
                for step in 0..times(20_000, 400) {
                    if held.len() < 200 && random.below(2) == 0 {
                        held.push(Block::new(random.below(300), 1 << random.below(6), step as u8));
                    } else if !held.is_empty() {
                        let mut block = held.swap_remove(random.below(held.len()));
                        if random.below(4) == 0 {
                            assert!(block.resize(random.below(300)));
                        }
                        block.free();
                    }
                    peak = peak.max(cached_within_budget());
                }
                held.into_iter().for_each(Block::free);
                peak.max(cached_within_budget())
            });
            assert!(peak > THREAD_BUDGET / 2, "快取最多只有 {peak} 位元組，沒有測到上限附近");
            assert_eq!(probe::live(), baseline);
        }

        /// H2：由別的執行緒釋放時，區塊進釋放者的快取，同樣受上限約束。
        #[test]
        fn cross_thread_frees_respect_budget() {
            let _gate = serial();
            let baseline = probe::live();
            let (sender, receiver) = mpsc::sync_channel(64);
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    for index in 0..times(4_000, 200) {
                        sender.send(Block::new(index % 280, 8, index as u8)).unwrap();
                    }
                });
                let freed = scope.spawn(move || {
                    let mut peak = 0;
                    for block in receiver {
                        block.free();
                        peak = peak.max(cached_within_budget());
                    }
                    peak
                });
                assert!(freed.join().unwrap() > THREAD_BUDGET / 2);
            });
            // 作用域結束只保證 closure 返回；生產者的歸還動作可能還在跑。
            wait_until(|| probe::live() == baseline);
        }

        /// H2：只負責釋放的執行緒（別人配置、它釋放）快取滿了以後，一次上鎖把快取降到上限的一半，之後的釋放又先進快取；
        /// 不是每塊各上鎖一次。快取被另一級占滿時也一樣。
        #[test]
        fn full_cache_returns_a_batch_under_one_lock() {
            let _gate = serial();
            let baseline = probe::live();
            let count = times(2_000, 200);
            for (prefill, size) in [(None, 64), (Some(64), 32)] {
                let blocks = on_fresh_thread(|| (0..count).map(|index| Block::new(size, 8, index as u8)).collect::<Vec<_>>());
                let held = prefill.map_or_else(Vec::new, |other| {
                    on_fresh_thread(|| (0..THREAD_BUDGET / other).map(|_| Block::new(other, 8, 1)).collect::<Vec<_>>())
                });
                let locks = on_fresh_thread(|| {
                    if !held.is_empty() {
                        held.into_iter().for_each(Block::free);
                        assert_eq!(cached_within_budget(), THREAD_BUDGET, "沒有先用另一級把快取填滿");
                    }
                    let before = probe::locks();
                    for block in blocks {
                        block.free();
                        cached_within_budget();
                    }
                    probe::locks() - before
                });
                // 每次上鎖至少還 (THREAD_BUDGET / 2) / size 塊；第一次之前先要填滿一次快取。
                let batch = THREAD_BUDGET / 2 / size;
                assert!(locks <= count / batch + 2, "釋放 {count} 塊 {size} 位元組（先放滿 {prefill:?} 位元組級）上鎖 {locks} 次");
            }
            assert_eq!(probe::live(), baseline);
        }

        fn wait_until(done: impl Fn() -> bool) {
            for _ in 0..10_000 {
                if done() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            panic!("等待逾時");
        }

        /// H3：執行緒結束時歸還全部快取；反覆建立執行緒不累積。
        #[test]
        fn finished_threads_leave_nothing_behind() {
            let _gate = serial();
            let baseline = probe::live();
            for _ in 0..times(1_000, 20) {
                let kept = on_fresh_thread(|| {
                    let blocks: Vec<_> = (0..40).map(|index| Block::new(index * 7, 8, 9)).collect();
                    blocks.into_iter().for_each(Block::free);
                    cached_within_budget()
                });
                assert!(kept > 0, "結束前快取應有內容，否則沒有測到歸還");
                assert_eq!(probe::live(), baseline);
            }
        }

        /// H3：區塊的主人先結束，之後才由別的執行緒釋放。
        #[test]
        fn blocks_outlive_their_thread() {
            let _gate = serial();
            let baseline = probe::live();
            let blocks = on_fresh_thread(|| (0..64).map(|index| Block::new(index * 9, 8, 3)).collect::<Vec<_>>());
            let addresses: HashSet<_> = blocks.iter().map(|block| block.at.addr()).collect();
            assert_eq!(addresses.len(), blocks.len());
            on_fresh_thread(|| blocks.into_iter().for_each(Block::free));
            assert_eq!(probe::live(), baseline);
        }

        /// H3：歸還動作跑完後，同一執行緒的其他解構函式仍可配置與釋放，而且不會再留在快取裡。
        #[test]
        fn frees_after_retirement_go_straight_to_the_heap() {
            struct FreeOnDrop(Cell<Option<Block>>);
            impl Drop for FreeOnDrop {
                fn drop(&mut self) {
                    self.0.take().unwrap().free();
                    Block::new(100, 8, 4).free();
                }
            }
            thread_local!(static STD_TLS: FreeOnDrop = const { FreeOnDrop(Cell::new(None)) });

            static AFTER_RETIREMENT: AtomicUsize = AtomicUsize::new(0);
            unsafe extern "C" fn late(value: *mut libc::c_void) {
                // SAFETY: 值由下方的 `Box::into_raw` 交出，只在這裡收回一次。
                let block = *unsafe { Box::from_raw(value.cast::<Block>()) };
                let retired = CACHE.with(|cache| cache.phase.get() == Phase::Direct);
                block.free();
                Block::new(24, 8, 6).free();
                if retired && cached() == (0, 0) {
                    AFTER_RETIREMENT.fetch_add(1, Ordering::SeqCst);
                }
            }

            let _gate = serial();
            // 先讓配置器建立自己的 key；較晚建立的 key 由 glibc 較晚呼叫。
            on_fresh_thread(|| Block::new(8, 8, 0).free());
            let baseline = probe::live();
            let mut key: libc::pthread_key_t = 0;
            // SAFETY: `key` 是有效的輸出位置，`late` 在行程存續期間有效。
            assert_eq!(unsafe { libc::pthread_key_create(&mut key, Some(late)) }, 0);
            on_fresh_thread(|| {
                STD_TLS.with(|slot| slot.0.set(Some(Block::new(40, 8, 5))));
                let value = Box::into_raw(Box::new(Block::new(200, 8, 2)));
                // SAFETY: `key` 剛建立；`value` 的所有權移交給 `late`。
                assert_eq!(unsafe { libc::pthread_setspecific(key, value.cast()) }, 0);
            });
            // SAFETY: 之後沒有執行緒再使用這個 key。
            assert_eq!(unsafe { libc::pthread_key_delete(key) }, 0);
            assert_eq!(AFTER_RETIREMENT.load(Ordering::SeqCst), 1);
            assert_eq!(probe::live(), baseline);
        }

        #[test]
        fn exhausted_heap_returns_null_and_recovers() {
            let _gate = serial();
            let baseline = probe::live();
            on_fresh_thread(|| {
                for (size, align) in [(64, 8), (64, 64), (5_000, 8)] {
                    let layout = Layout::from_size_align(size, align).unwrap();
                    probe::fail_after(Some(0));
                    // SAFETY: 大小非 0。
                    assert!(unsafe { ProcessHeap.alloc(layout) }.is_null());
                    // SAFETY: 同上；失敗時不得清零 null。
                    assert!(unsafe { ProcessHeap.alloc_zeroed(layout) }.is_null());
                    probe::fail_after(None);
                    Block::new(size, align, 8).free();
                }
                // 補貨中途失敗：第一塊照樣交出，已取得的留在快取。
                for successes in 1..REFILL {
                    let before = cached_within_budget();
                    probe::fail_after(Some(successes));
                    let block = Block::new(100 + successes * 16, 8, 8);
                    probe::fail_after(None);
                    let gained = cached_within_budget() - before;
                    assert_eq!(gained, (successes - 1) * class_size(class_of(100 + successes * 16).unwrap()));
                    block.free();
                }
            });
            assert_eq!(probe::live(), baseline);
        }

        #[test]
        fn failed_realloc_keeps_the_original_block() {
            let _gate = serial();
            let baseline = probe::live();
            on_fresh_thread(|| {
                for (from, to, align) in [(32, 200, 8), (200, 5_000, 8), (5_000, 90_000, 8), (5_000, 100, 8), (64, 128, 64)] {
                    let mut block = Block::new(from, align, 0x77);
                    probe::fail_after(Some(0));
                    assert!(!block.resize(to), "{from}→{to}");
                    probe::fail_after(None);
                    assert!(block.resize(to));
                    block.free();
                }
            });
            assert_eq!(probe::live(), baseline);
        }

        /// 作業系統真的給不出記憶體時（不是注入），同樣回 null 而不 panic。
        #[test]
        fn impossible_sizes_return_null() {
            let _gate = serial();
            for size in [isize::MAX as usize & !4095, 1 << 62] {
                for align in [1, 4096] {
                    let layout = Layout::from_size_align(size, align).unwrap();
                    // SAFETY: 大小非 0。
                    assert!(unsafe { ProcessHeap.alloc(layout) }.is_null());
                    let mut block = Block::new(300, align, 1);
                    // SAFETY: 區塊有效；`size` 進位到對齊後不超過 `isize::MAX`。
                    assert!(unsafe { ProcessHeap.realloc(block.at, block.layout, size) }.is_null());
                    assert!(block.resize(400));
                    block.free();
                }
            }
        }

        /// 無法登記歸還動作時不得使用快取，否則執行緒結束就洩漏。
        #[test]
        fn without_exit_hook_the_cache_stays_empty() {
            let _gate = serial();
            let baseline = probe::live();
            on_fresh_thread(|| {
                probe::deny_key();
                let before = probe::locks();
                for size in [8, 256, 300] {
                    Block::new(size, 8, 2).free();
                    assert_eq!(cached(), (0, 0));
                    assert_eq!(probe::live(), baseline);
                }
                assert_eq!(probe::locks() - before, 6);
            });
        }
    }
}

/// Windows 等平台：維持系統配置器。四個方法都要轉，否則清零與重新配置會落到 `GlobalAlloc` 較慢的預設實作。
#[cfg(not(target_os = "linux"))]
mod system {
    use std::alloc::{GlobalAlloc, Layout, System};

    use super::ProcessHeap;

    // SAFETY: 四個方法都以相同引數轉給 `System`，契約由它保證。
    unsafe impl GlobalAlloc for ProcessHeap {
        #[inline]
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: 由呼叫端保證。
            unsafe { System.alloc(layout) }
        }

        #[inline]
        unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
            // SAFETY: 由呼叫端保證；區塊來自 `System`。
            unsafe { System.dealloc(block, layout) }
        }

        #[inline]
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            // SAFETY: 由呼叫端保證。
            unsafe { System.alloc_zeroed(layout) }
        }

        #[inline]
        unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            // SAFETY: 由呼叫端保證；區塊來自 `System`。
            unsafe { System.realloc(block, layout, new_size) }
        }
    }
}
