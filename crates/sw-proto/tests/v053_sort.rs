//! E12：共用排序保持同鍵插入序，排列套用不得遺失或重複釋放元素。
use std::cmp::Ordering;
use sw_proto::sort::{stable_sort, stable_sort_by, stable_sort_by_key};

#[test]
fn stable_order_matches_slice_for_boundary_and_duplicate_keys() {
    for keys in [vec![], vec![1], vec![0, 1, 2], vec![2, 1, 0], vec![2, 1, 2, 0, 1, 2]] {
        let input: Vec<_> = keys.into_iter().enumerate().map(|(i, k)| (k, format!("列{i}"))).collect();
        let mut expected = input.clone();
        expected.sort_by_key(|row| row.0);
        let mut actual = input.clone();
        stable_sort_by_key(&mut actual, |row| row.0);
        assert_eq!(actual, expected);
        let mut actual = input.clone();
        stable_sort_by(&mut actual, |a, b| a.0.cmp(&b.0));
        assert_eq!(actual, expected);
        let mut actual = input.clone();
        stable_sort_by(&mut actual, |_, _| Ordering::Equal);
        assert_eq!(actual, input);
        let mut actual = input.clone();
        let mut expected = input;
        stable_sort(&mut actual);
        expected.sort();
        assert_eq!(actual, expected);
    }
}

#[test]
fn long_permutation_matches_stable_oracle_without_quadratic_comparisons() {
    let mut seed = 17u64;
    let mut actual: Vec<_> = (0..16384).map(|i| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed % 257, i)
    }).collect();
    let mut expected = actual.clone();
    expected.sort_by_key(|row| row.0);
    let mut comparisons = 0;
    stable_sort_by(&mut actual, |a, b| {
        comparisons += 1;
        a.0.cmp(&b.0)
    });
    assert_eq!(actual, expected);
    assert!(comparisons < actual.len() * 64, "比較次數 {comparisons}");
}

/// 合併的每一種段長與不滿整段的尾端：各長度與輸入形狀都和標準庫的穩定排序相同。
#[test]
fn every_short_length_matches_slice_for_each_input_shape() {
    let mut seed = 5u64;
    for len in 0..70usize {
        for shape in 0..4 {
            let input: Vec<(u64, usize)> = (0..len)
                .map(|i| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let key = match shape {
                        0 => (seed >> 33) % 5,
                        1 => i as u64 / 3,
                        2 => (len - i) as u64 / 2,
                        _ => seed >> 33,
                    };
                    (key, i)
                })
                .collect();
            let mut expected = input.clone();
            expected.sort_by_key(|row| row.0);
            let mut actual = input;
            stable_sort_by_key(&mut actual, |row| row.0);
            assert_eq!(actual, expected, "長度 {len}、形狀 {shape}");
        }
    }
}

/// 命令紀錄淘汰等輸入平常就依時間排好：不得多花比較。
#[test]
fn sorted_input_is_compared_once_per_neighbour() {
    let mut values: Vec<usize> = (0..512).map(|i| i / 2).collect();
    let mut comparisons = 0;
    stable_sort_by(&mut values, |a, b| {
        comparisons += 1;
        a.cmp(b)
    });
    assert_eq!(comparisons, 511);
}

#[test]
fn comparator_panic_leaves_owned_values_intact() {
    let mut values = vec![String::from("丙"), String::from("甲"), String::from("乙")];
    let before = values.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stable_sort_by(&mut values, |_, _| panic!("比較中止"));
    }));
    assert!(result.is_err());
    assert_eq!(values, before);
}

#[test]
fn tree_collection_matches_sorted_keys_and_last_duplicate_value() {
    for keys in [vec![], vec![1], vec![0, 1, 2], vec![2, 1, 0], vec![2, 1, 2, 0, 1, 2]] {
        let rows: Vec<_> = keys.into_iter().enumerate().map(|(i, k)| (k.to_string(), i)).collect();
        let expected: std::collections::BTreeMap<_, _> = rows.clone().into_iter().collect();
        let actual = sw_proto::sort::collect_btree_map(rows);
        assert_eq!(actual.iter().collect::<Vec<_>>(), expected.iter().collect::<Vec<_>>());
    }
    let env = sw_proto::runtime_paths::EnvSnapshot::from_pairs_fold_upper([
        ("Path".to_string(), "先".to_string()),
        ("PATH".to_string(), "後".to_string()),
    ]);
    assert_eq!(env.get("path"), Some("後"));
}
