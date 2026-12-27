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
