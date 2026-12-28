//! `sw_pal::ordered`：排序與標準庫的穩定排序相同；`OrdMap`／`OrdSet` 與 `BTreeMap`／`BTreeSet` 逐步對照。
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use sw_pal::ordered::{stable_sort, stable_sort_by, stable_sort_by_key, OrdMap, OrdSet};

/// 固定種子的亂數；失敗時可重現。
struct Seed(u64);
impl Seed {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        (self.0 >> 33) % limit
    }
}

#[test]
fn sorting_matches_slice_for_every_short_length() {
    let mut seed = Seed(11);
    for len in 0..70usize {
        for shape in 0..4 {
            let input: Vec<(u64, usize)> = (0..len)
                .map(|i| {
                    let key = match shape {
                        0 => seed.below(5),
                        1 => i as u64 / 3,
                        2 => (len - i) as u64 / 2,
                        _ => seed.below(1 << 30),
                    };
                    (key, i)
                })
                .collect();
            let mut expected = input.clone();
            expected.sort_by_key(|row| row.0);
            let mut actual = input.clone();
            stable_sort_by_key(&mut actual, |row| row.0);
            assert_eq!(actual, expected, "長度 {len}、形狀 {shape}");
            let mut actual = input;
            stable_sort(&mut actual);
            expected.sort();
            assert_eq!(actual, expected, "長度 {len}、形狀 {shape}");
        }
    }
}

#[test]
fn sorting_keeps_values_when_comparator_panics_and_stays_n_log_n() {
    let mut values = vec![String::from("丙"), String::from("甲"), String::from("乙")];
    let before = values.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stable_sort_by(&mut values, |_, _| panic!("比較中止"));
    }));
    assert!(result.is_err());
    assert_eq!(values, before);

    let mut seed = Seed(3);
    let mut values: Vec<u64> = (0..4096).map(|_| seed.below(1 << 30)).collect();
    let mut comparisons = 0;
    stable_sort_by(&mut values, |a, b| {
        comparisons += 1;
        a.cmp(b)
    });
    assert!(comparisons <= 4096 * 14, "比較次數 {comparisons}");
}

fn assert_same(map: &OrdMap<String, u64>, model: &BTreeMap<String, u64>) {
    assert_eq!(map.len(), model.len());
    assert_eq!(map.is_empty(), model.is_empty());
    assert_eq!(map.iter().collect::<Vec<_>>(), model.iter().collect::<Vec<_>>());
    assert_eq!(map.iter().rev().collect::<Vec<_>>(), model.iter().rev().collect::<Vec<_>>());
    assert_eq!(map.keys().collect::<Vec<_>>(), model.keys().collect::<Vec<_>>());
    assert_eq!(map.values().collect::<Vec<_>>(), model.values().collect::<Vec<_>>());
}

#[test]
fn map_operations_match_btreemap_step_by_step() {
    let mut seed = Seed(29);
    let (mut map, mut model) = (OrdMap::<String, u64>::new(), BTreeMap::<String, u64>::new());
    assert_same(&map, &model);
    for step in 0..4000u64 {
        // 鍵的長度不一，涵蓋字典序與數值序不同的情形。
        let key = format!("COM{}", seed.below(23));
        match seed.below(5) {
            0 | 1 => assert_eq!(map.insert(key.clone(), step), model.insert(key.clone(), step)),
            2 | 3 => assert_eq!(map.remove(key.as_str()), model.remove(key.as_str())),
            _ => {
                let mut called = false;
                let got = *map.get_or_insert_with(key.clone(), || {
                    called = true;
                    step
                });
                assert_eq!(called, !model.contains_key(&key), "只在鍵不存在時建立值");
                assert_eq!(got, *model.entry(key.clone()).or_insert(step));
            }
        }
        assert_eq!(map.get(key.as_str()), model.get(key.as_str()));
        assert_eq!(map.contains_key(key.as_str()), model.contains_key(key.as_str()));
        assert_same(&map, &model);
    }
    assert!(!map.is_empty(), "對照須結束在非空表");
    assert_eq!(format!("{map:?}"), format!("{model:?}"));
    assert_eq!(format!("{map:#?}"), format!("{model:#?}"));
    let first = model.keys().next().unwrap().clone();
    assert_eq!(map[first.as_str()], model[first.as_str()]);
    assert_eq!(map.clone(), map);
    assert_eq!(map.into_iter().collect::<Vec<_>>(), model.into_iter().collect::<Vec<_>>());
}

#[test]
#[should_panic(expected = "no entry found for key")]
fn map_index_panics_on_missing_key() {
    let map = OrdMap::<u64, u64>::new();
    let _ = map[&7];
}

/// 鍵相等但可分辨時保留原本的鍵；被換掉、移除的鍵與值各釋放一次。
#[test]
fn replaced_and_removed_rows_are_released_once() {
    #[derive(Clone, Debug)]
    struct Key(u32, &'static str);
    impl PartialEq for Key {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }
    impl Eq for Key {}
    impl PartialOrd for Key {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Key {
        fn cmp(&self, other: &Self) -> Ordering {
            self.0.cmp(&other.0)
        }
    }
    let (old, new) = (Rc::new(()), Rc::new(()));
    let mut map = OrdMap::new();
    map.insert(Key(1, "先"), Rc::clone(&old));
    assert!(map.insert(Key(1, "後"), Rc::clone(&new)).is_some());
    assert_eq!(map.keys().map(|key| key.1).collect::<Vec<_>>(), ["先"], "與 BTreeMap 相同：保留原本的鍵");
    assert_eq!((Rc::strong_count(&old), Rc::strong_count(&new)), (1, 2));
    drop(map.remove(&Key(1, "")));
    assert_eq!(Rc::strong_count(&new), 1);
    map.insert(Key(2, ""), Rc::clone(&new));
    drop(map);
    assert_eq!(Rc::strong_count(&new), 1);
}

#[test]
fn set_operations_match_btreeset_step_by_step() {
    let mut seed = Seed(41);
    let (mut set, mut model) = (OrdSet::<u64>::default(), BTreeSet::<u64>::new());
    for _ in 0..2000 {
        let key = seed.below(17);
        if seed.below(2) == 0 {
            assert_eq!(set.insert(key), model.insert(key));
        } else {
            assert_eq!(set.remove(&key), model.remove(&key));
        }
        assert_eq!(set.contains(&key), model.contains(&key));
        assert_eq!(set.is_empty(), model.is_empty());
        assert_eq!(set.iter().collect::<Vec<_>>(), model.iter().collect::<Vec<_>>());
    }
    assert!(!set.is_empty());
    assert_eq!(set.into_vec(), model.into_iter().collect::<Vec<_>>());
}
