//! regex 引擎的行為一致性（v053 裁決「執行檔瘦身」R2／R4）。
//!
//! daemon 用 lazy DFA＋字面前置過濾、CLI 只留 PikeVM；lazy DFA 的快取塞滿、反覆清快取或放棄時，
//! `regex-automata` 的 meta 引擎必須自動退回 PikeVM，結果與不用 lazy DFA 時完全相同，也不得漏掉任何命中。
//!
//! 每個案例都是「確定性輸入（SplitMix64）＋ CPython `re.finditer` 的結果（命中數、區間雜湊、前三筆區間）」，
//! 期望值由 `scripts/rust/goldens/gen_regex_engine_fallback.py` 產生。同一份期望值在三種建置下都必須成立：
//! 起點版本（所有引擎）、`cargo test -p sw-proto`（PikeVM）、`cargo test -p sw-proto --features regex-lazy-dfa,regex-perf`（daemon）。
//!
//! 案例刻意讓 lazy DFA 吃力：定長重複造成狀態集合爆量、大型 Unicode 類別（pyre 展開成明確範圍）、不命中而整份掃完、
//! IGNORECASE 與多文字系統輸入，另有走 fancy-regex 自己回溯的反向參照與環視。
//! 輸入長度分兩組，由環境變數 `SW_REGEX_FALLBACK_SCALE` 選擇（平台 cfg 邊界不放行依建置模式分支，見 `scripts/rust/check_cfg_boundary.py`）：
//! 未設定（預設，dev profile 與 CI 用）跑短輸入，dev profile 的 PikeVM 掃大型類別很慢；設成 `large` 跑長輸入，
//! 讓 lazy DFA 的快取真的被塞滿並清掉，要搭配 `--release`。長輸入的期望值是同一支 CPython 腳本另外算的。

use sw_proto::pyre::{self, PyFlags, PyRegex};

/// 是否跑長輸入：`SW_REGEX_FALLBACK_SCALE=large`。其他值（含未設定）一律跑短輸入，不靜默放大。
fn large_scale() -> bool {
    matches!(std::env::var("SW_REGEX_FALLBACK_SCALE").as_deref(), Ok("large"))
}

struct Expect {
    count: usize,
    digest: u64,
    first: &'static [(usize, usize)],
}

struct Case {
    name: &'static str,
    text: &'static str,
    pattern: &'static str,
    flags: u32,
    small: Expect,
    large: Expect,
}

// BEGIN GENERATED CASES
const CASES: &[Case] = &[
    // 狀態集合爆量：lazy DFA 反覆清快取
    Case { name: "exp_state_match", text: "ab", pattern: r#"a[ab]{15}b{11}"#, flags: 0,
        small: Expect { count: 7, digest: 115269461265, first: &[(3731, 3758), (7577, 7604), (9679, 9706)] },
        large: Expect { count: 48, digest: 6527082109520, first: &[(3731, 3758), (7577, 7604), (9679, 9706)] } },
    // 同上，整份輸入掃完都不命中
    Case { name: "exp_state_nomatch", text: "ab", pattern: r#"a[ab]{15}c"#, flags: 0,
        small: Expect { count: 0, digest: 0, first: &[] },
        large: Expect { count: 0, digest: 0, first: &[] } },
    // 大型 Unicode 類別的定長重複
    Case { name: "uni_class_digit", text: "multi", pattern: r#"\w{14}\d\d"#, flags: 0,
        small: Expect { count: 5, digest: 18466073944, first: &[(774, 790), (3222, 3238), (4183, 4199)] },
        large: Expect { count: 120, digest: 9536008145800, first: &[(774, 790), (3222, 3238), (4183, 4199)] } },
    // CJK 起頭
    Case { name: "uni_class_cjk", text: "multi", pattern: r#"[\u4e00-\u9fff]\w{8}\s\d"#, flags: 0,
        small: Expect { count: 1, digest: 2389009567, first: &[(2389, 2400)] },
        large: Expect { count: 23, digest: 1652563610481, first: &[(2389, 2400), (16699, 16710), (18597, 18608)] } },
    // 不命中、整份掃完
    Case { name: "uni_class_nomatch", text: "multi", pattern: r#"\w{40}\s\d{3}!"#, flags: 0,
        small: Expect { count: 0, digest: 0, first: &[] },
        large: Expect { count: 0, digest: 0, first: &[] } },
    // IGNORECASE 與西里爾、希臘字母
    Case { name: "fold_ignorecase", text: "fold", pattern: r#"(?i)σ\w{8}ж"#, flags: 2,
        small: Expect { count: 40, digest: 183057732628, first: &[(579, 589), (694, 704), (1059, 1069)] },
        large: Expect { count: 428, digest: 17326363309456, first: &[(579, 589), (694, 704), (1059, 1069)] } },
    // IGNORECASE 字元類別
    Case { name: "fold_class", text: "fold", pattern: r#"(?i)[α-ω]{6}я"#, flags: 2,
        small: Expect { count: 4, digest: 15174060724, first: &[(2313, 2320), (2466, 2473), (2752, 2759)] },
        large: Expect { count: 42, digest: 1437131748798, first: &[(2313, 2320), (2466, 2473), (2752, 2759)] } },
    // 反向參照（fancy-regex 自己的回溯）
    Case { name: "fancy_backref", text: "ab", pattern: r#"(\w)\1{11,}"#, flags: 0,
        small: Expect { count: 11, digest: 152520610224, first: &[(3331, 3344), (3747, 3759), (4212, 4225)] },
        large: Expect { count: 68, digest: 9298036192878, first: &[(3331, 3344), (3747, 3759), (4212, 4225)] } },
    // lookahead
    Case { name: "fancy_lookahead", text: "multi", pattern: r#"\w{14}(?=\d{2})"#, flags: 0,
        small: Expect { count: 5, digest: 18466073934, first: &[(774, 788), (3222, 3236), (4183, 4197)] },
        large: Expect { count: 120, digest: 9536008145560, first: &[(774, 788), (3222, 3236), (4183, 4197)] } },
    // lookbehind＋負向 lookahead
    Case { name: "fancy_lookbehind", text: "multi", pattern: r#"(?<=\d)\w{10}(?!\w)"#, flags: 0,
        small: Expect { count: 18, digest: 47009188216, first: &[(124, 134), (169, 179), (416, 426)] },
        large: Expect { count: 351, digest: 25414394660682, first: &[(124, 134), (169, 179), (416, 426)] } },
];
// END GENERATED CASES

fn span(lo: u32, hi: u32) -> impl Iterator<Item = char> {
    (lo..=hi).map(|c| char::from_u32(c).expect("合法的 code point"))
}

fn alphabet(key: &str) -> Vec<char> {
    match key {
        "ab" => vec!['a', 'b'],
        // 拉丁、西里爾、希臘、CJK、阿拉伯、泰、天城文、各式數字、空白與標點
        "multi" => {
            let mut v: Vec<char> = Vec::new();
            for (lo, hi) in [(0x61, 0x7A), (0x41, 0x5A), (0x430, 0x44F), (0x3B1, 0x3C9)] {
                v.extend(span(lo, hi));
            }
            v.extend("\u{4F60}\u{597D}\u{4E16}\u{754C}\u{9023}\u{7DDA}\u{903E}\u{6642}\u{932F}\u{8AA4}\u{6E2C}\u{8A66}\u{65E5}\u{672C}\u{8A9E}".chars());
            for (lo, hi) in [(0x627, 0x64A), (0xE01, 0xE2E), (0x905, 0x939)] {
                v.extend(span(lo, hi));
            }
            v.extend("0123456789".chars());
            v.extend(span(0x660, 0x669));
            v.extend("_\u{E9} \u{FC} \u{F1} \u{DF}".chars());
            v.extend(std::iter::repeat_n(' ', 18));
            v.extend(std::iter::repeat_n('.', 8));
            v.extend(std::iter::repeat_n('\n', 4));
            v
        }
        "fold" => "\u{3C3}\u{3A3}\u{3C2}\u{3B1}\u{391}\u{3B2}\u{392}\u{3B3}\u{393}\u{436}\u{416}\u{44F}\u{42F}\u{434}\u{414}nNkK ,"
            .chars()
            .collect(),
        other => panic!("未知的輸入 {other}"),
    }
}

fn seed(key: &str) -> u64 {
    match key {
        "ab" => 11,
        "multi" => 22,
        "fold" => 33,
        other => panic!("未知的輸入 {other}"),
    }
}

fn length(key: &str, large: bool) -> usize {
    match (key, large) {
        ("ab", false) => 40_000,
        ("ab", true) => 250_000,
        ("multi", false) => 6_000,
        ("multi", true) => 150_000,
        ("fold", false) => 8_000,
        ("fold", true) => 80_000,
        (other, _) => panic!("未知的輸入 {other}"),
    }
}

/// 與產生器（Python）逐位元相同的 SplitMix64。
fn text(key: &str, large: bool) -> String {
    let alphabet = alphabet(key);
    let mut state = seed(key);
    (0..length(key, large))
        .map(|_| {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            alphabet[((z ^ (z >> 31)) % alphabet.len() as u64) as usize]
        })
        .collect()
}

/// `re.finditer` 的等價走法：命中後從結尾繼續（案例的命中都不是空字串）。
fn finditer(rx: &PyRegex, hay: &str) -> (usize, u64, Vec<(usize, usize)>) {
    let total = hay.chars().count();
    let (mut pos, mut count, mut digest, mut first) = (0usize, 0usize, 0u64, Vec::new());
    while pos <= total {
        let Some(m) = rx.search_from(hay, pos) else { break };
        assert!(m.end > m.start, "案例不應產生空命中");
        count += 1;
        digest = digest.wrapping_add((m.start as u64) * 1_000_003 + m.end as u64);
        if first.len() < 3 {
            first.push((m.start, m.end));
        }
        pos = m.end;
    }
    (count, digest, first)
}

#[test]
fn every_case_matches_cpython_finditer() {
    let large = large_scale();
    let mut failures = Vec::new();
    for case in CASES {
        let hay = text(case.text, large);
        let rx = pyre::compile(case.pattern, PyFlags(case.flags)).unwrap_or_else(|e| panic!("{}：編譯失敗 {e:?}", case.name));
        let want = if large { &case.large } else { &case.small };
        let (count, digest, first) = finditer(&rx, &hay);
        if count != want.count || digest != want.digest || first != want.first {
            failures.push(format!(
                "{}：命中 {count}（期望 {}）、雜湊 {digest}（期望 {}）、前三筆 {first:?}（期望 {:?}）",
                case.name, want.count, want.digest, want.first
            ));
        }
    }
    assert!(failures.is_empty(), "與 CPython 不符：\n{}", failures.join("\n"));
}

/// 同一個編譯好的 regex 連續使用：快取在上一次搜尋後的狀態（已清過、已放棄）不得影響下一次，
/// 重複搜尋的結果必須逐次相同。
#[test]
fn reusing_one_compiled_regex_gives_identical_results() {
    let large = large_scale();
    for case in CASES {
        let hay = text(case.text, large);
        let rx = pyre::compile(case.pattern, PyFlags(case.flags)).unwrap_or_else(|e| panic!("{}：編譯失敗 {e:?}", case.name));
        let first = finditer(&rx, &hay);
        let second = finditer(&rx, &hay);
        assert_eq!(first, second, "{}：同一個 regex 第二次掃描的結果不同", case.name);
        let again = pyre::compile(case.pattern, PyFlags(case.flags)).expect("再編譯一次");
        assert_eq!(first, finditer(&again, &hay), "{}：重新編譯後結果不同", case.name);
    }
}

/// `search`（不指定起點）與 `search_from(0)` 對所有案例給出同一個第一筆命中。
#[test]
fn search_and_search_from_agree_on_the_first_match() {
    let large = large_scale();
    for case in CASES {
        let hay = text(case.text, large);
        let rx = pyre::compile(case.pattern, PyFlags(case.flags)).expect("編譯");
        let a = rx.search(&hay).map(|m| (m.start, m.end));
        let b = rx.search_from(&hay, 0).map(|m| (m.start, m.end));
        assert_eq!(a, b, "{}", case.name);
    }
}
