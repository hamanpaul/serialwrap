//! 小型有序表與共用排序：避免每種元素各產生一份標準庫的排序與樹狀表實作（docs/rust-link-size.md 第 5 節）。
//!
//! sw-pal 不依賴 sw-proto（arch §1.3），所以排序與 `sw_proto::sort` 各有一份（索引排序各約 1 KB）；修改時兩邊要一致。
use std::borrow::Borrow;
use std::cmp::Ordering;

/// 保持相同鍵的輸入順序；比較 O(n log n)，額外空間 O(n)。
pub fn stable_sort<T: Ord>(values: &mut [T]) {
    stable_sort_by(values, T::cmp);
}

/// 與 slice 的穩定鍵排序相同，不快取鍵，也不改變相同鍵的先後。
pub fn stable_sort_by_key<T, K: Ord>(values: &mut [T], mut key: impl FnMut(&T) -> K) {
    stable_sort_by(values, |a, b| key(a).cmp(&key(b)));
}

/// 比較器須提供全序。比較完成後才移動元素；比較器 panic 時原切片維持原狀。
pub fn stable_sort_by<T>(values: &mut [T], mut compare: impl FnMut(&T, &T) -> Ordering) {
    if values.len() < 2 {
        return;
    }
    let order = sorted_indices(values.len(), &mut |a, b| compare(&values[a], &values[b]));
    // order[目的位置] = 來源位置；先反轉成每個來源的目的位置再沿環交換。
    let mut destinations = vec![0; order.len()];
    for (destination, source) in order.into_iter().enumerate() {
        destinations[source] = destination;
    }
    for i in 0..destinations.len() {
        while destinations[i] != i {
            let other = destinations[i];
            values.swap(i, other);
            destinations.swap(i, other);
        }
    }
}

// 擦除比較閉包型別，所有呼叫端共用一份由下而上的合併排序：同鍵取左段，本身即穩定；比較 O(n log n)，
// 已有序的輸入只比較 n-1 次。標準庫的排序即使元素同為 usize 也要約 4 KB，這裡約 1 KB。
#[inline(never)]
fn sorted_indices(len: usize, compare: &mut dyn FnMut(usize, usize) -> Ordering) -> Vec<usize> {
    let mut from: Vec<usize> = (0..len).collect();
    if (1..len).all(|i| compare(i - 1, i) != Ordering::Greater) {
        return from;
    }
    let mut to = from.clone();
    let mut width = 1;
    while width < len {
        for start in (0..len).step_by(width * 2) {
            let (mid, end) = ((start + width).min(len), (start + width * 2).min(len));
            // 兩段首尾已有序時只複製，近乎有序的輸入不逐一比較。
            let ordered = mid == end || compare(from[mid - 1], from[mid]) != Ordering::Greater;
            let (mut left, mut right) = (start, mid);
            for slot in &mut to[start..end] {
                let take_left = left < mid
                    && (ordered || right == end || compare(from[left], from[right]) != Ordering::Greater);
                let next = if take_left { &mut left } else { &mut right };
                *slot = from[*next];
                *next += 1;
            }
        }
        std::mem::swap(&mut from, &mut to);
        width *= 2;
    }
    from
}

/// 依鍵排序的小型表：與 `BTreeMap` 相同的鍵序、覆寫與移除語意，以排序的 `Vec` 保存。
///
/// 每種 `BTreeMap<K, V>` 會各產生 3～8 KB 的節點分裂與合併程式碼；這裡只有二分搜尋與 `Vec` 的插入、移除。
/// 插入與移除會搬移後方元素（O(n)），只用於列數不多的表；其餘情況用標準庫的 `BTreeMap`。
/// 鍵遞增到達只讓插入便宜，從前端逐筆移除仍要搬移其後全部的列。
#[derive(Clone, PartialEq, Eq)]
pub struct OrdMap<K, V> {
    rows: Vec<(K, V)>,
}

impl<K, V> Default for OrdMap<K, V> {
    fn default() -> Self {
        Self { rows: Vec::new() }
    }
}

impl<K: std::fmt::Debug, V: std::fmt::Debug> std::fmt::Debug for OrdMap<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

// 擦除鍵型別的二分搜尋：`probe(i)` 回傳第 i 列的鍵相對於目標的順序。
#[inline(never)]
fn search(len: usize, probe: &mut dyn FnMut(usize) -> Ordering) -> Result<usize, usize> {
    let (mut low, mut high) = (0, len);
    while low < high {
        let mid = low + (high - low) / 2;
        match probe(mid) {
            Ordering::Less => low = mid + 1,
            Ordering::Equal => return Ok(mid),
            Ordering::Greater => high = mid,
        }
    }
    Err(low)
}

impl<K: Ord, V> OrdMap<K, V> {
    pub fn new() -> Self {
        Self::default()
    }

    fn find<Q: Ord + ?Sized>(&self, key: &Q) -> Result<usize, usize>
    where
        K: Borrow<Q>,
    {
        search(self.rows.len(), &mut |i| self.rows[i].0.borrow().cmp(key))
    }

    /// 鍵已存在時換掉值並回傳舊值，保留原本的鍵。
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        match self.find(&key) {
            Ok(i) => Some(std::mem::replace(&mut self.rows[i].1, value)),
            Err(i) => {
                self.rows.insert(i, (key, value));
                None
            }
        }
    }

    /// 鍵不存在時才呼叫 `value`；等同 `entry(key).or_insert_with(value)`。
    pub fn get_or_insert_with(&mut self, key: K, value: impl FnOnce() -> V) -> &mut V {
        let i = match self.find(&key) {
            Ok(i) => i,
            Err(i) => {
                self.rows.insert(i, (key, value()));
                i
            }
        };
        &mut self.rows[i].1
    }

    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let i = self.find(key).ok()?;
        Some(self.rows.remove(i).1)
    }

    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.find(key).ok().map(|i| &self.rows[i].1)
    }

    pub fn contains_key<Q: Ord + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.find(key).is_ok()
    }
}

impl<K, V> OrdMap<K, V> {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&K, &V)> + ExactSizeIterator {
        self.rows.iter().map(|(key, value)| (key, value))
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> + ExactSizeIterator {
        self.rows.iter().map(|(key, _)| key)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> + ExactSizeIterator {
        self.rows.iter().map(|(_, value)| value)
    }
}

impl<K: Ord + Borrow<Q>, Q: Ord + ?Sized, V> std::ops::Index<&Q> for OrdMap<K, V> {
    type Output = V;

    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

impl<K, V> IntoIterator for OrdMap<K, V> {
    type Item = (K, V);
    type IntoIter = std::vec::IntoIter<(K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.rows.into_iter()
    }
}

/// 依序排列、不重複的小型集合；語意與適用範圍同 [`OrdMap`]。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrdSet<K> {
    rows: Vec<K>,
}

impl<K> Default for OrdSet<K> {
    fn default() -> Self {
        Self { rows: Vec::new() }
    }
}

impl<K: Ord> OrdSet<K> {
    fn find(&self, key: &K) -> Result<usize, usize> {
        search(self.rows.len(), &mut |i| self.rows[i].cmp(key))
    }

    /// 新加入時回傳 true；已存在時保留原本的元素。
    pub fn insert(&mut self, key: K) -> bool {
        match self.find(&key) {
            Ok(_) => false,
            Err(i) => {
                self.rows.insert(i, key);
                true
            }
        }
    }

    pub fn remove(&mut self, key: &K) -> bool {
        self.find(key).map(|i| self.rows.remove(i)).is_ok()
    }

    pub fn contains(&self, key: &K) -> bool {
        self.find(key).is_ok()
    }
}

impl<K> OrdSet<K> {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, K> {
        self.rows.iter()
    }

    /// 依序取出全部元素。
    pub fn into_vec(self) -> Vec<K> {
        self.rows
    }
}
