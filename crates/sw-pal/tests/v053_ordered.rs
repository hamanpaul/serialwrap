//! `sw_pal::ordered`：排序與標準庫的穩定排序相同。
use sw_pal::ordered::{stable_sort, stable_sort_by, stable_sort_by_key};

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
