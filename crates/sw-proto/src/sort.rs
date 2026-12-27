//! E11：只對索引排序，避免每種元素與閉包各產生一份穩定排序實作。
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// 逐筆建立有序表，避免 `FromIterator` 先產生一份泛型穩定排序；重複鍵的值以後者為準。
pub fn collect_btree_map<K: Ord, V>(rows: impl IntoIterator<Item = (K, V)>) -> BTreeMap<K, V> {
    let mut map = BTreeMap::new();
    for (key, value) in rows {
        map.insert(key, value);
    }
    map
}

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

// 擦除比較閉包型別：所有呼叫端共用 usize 排序。以原索引打破同鍵平手，
// 即使底層使用不穩定排序，結果仍與穩定排序相同；不使用平方時間插入排序。
#[inline(never)]
fn sorted_indices(len: usize, compare: &mut dyn FnMut(usize, usize) -> Ordering) -> Vec<usize> {
    let mut order: Vec<_> = (0..len).collect();
    order.sort_unstable_by(|&a, &b| compare(a, b).then_with(|| a.cmp(&b)));
    order
}
