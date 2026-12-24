//! v053：`\N{名稱}` 與 CPython 3.12.3 的逐筆對照（探測清單在 `fixtures/pyre_name_probes.tsv`）。
//!
//! 每列 `<探測名稱>\t<python>\t<rust>`，值為十六進位碼位或 `-`（拒絕）。python 欄是 CPython 3.12.3
//! `re.compile(r"\N{…}")` 的實際結果（由 `tests/test_rust_pyre_name_parity.py` 實測守門）；rust 欄是本實作應有的
//! 結果。清單涵蓋大小寫、空白與底線變體、控制字元等各類別名（同一碼位多個名稱）、命名序列、CPython 不提供的
//! 推導名稱，以及與表內名稱 44 位元雜湊鍵碰撞、但不存在的名稱。
//!
//! 兩欄不同的列只允許是兩類既有差異（0.5.2 起即如此，本項不改）：CJK 統一漢字／韓文音節名稱含小寫字母
//! （CPython 只接受全大寫，現行實作先做 ASCII 大寫化），以及 5 位數、帶前導零的 CJK 碼位（CPython 接受 4 或 5 位，
//! 現行實作只接受不補零的寫法）。其他任何差異都必須失敗。
//!
//! 以 `#[path]` 引入產品的 `unicode_tables.rs`，測的是與 `sw-proto` 相同的原始碼與內嵌資料。

#[path = "../src/pyre/unicode_names.rs"]
#[allow(dead_code)]
mod unicode_names;
#[path = "../src/pyre/unicode_tables.rs"]
#[allow(dead_code)]
mod unicode_tables;

const PROBES: &str = include_str!("fixtures/pyre_name_probes.tsv");

fn verdict(field: &str) -> Option<char> {
    (field != "-").then(|| {
        let codepoint = u32::from_str_radix(field, 16).expect("十六進位碼位");
        char::from_u32(codepoint).expect("合法碼位")
    })
}

/// 已知的既有差異：只依探測字串的形狀判定，不看預期值。
fn known_divergence(probe: &str) -> bool {
    let upper = probe.to_ascii_uppercase();
    let rule_name =
        upper.starts_with("CJK UNIFIED IDEOGRAPH-") || upper.starts_with("HANGUL SYLLABLE ");
    let leading_zero_cjk = upper
        .strip_prefix("CJK UNIFIED IDEOGRAPH-")
        .is_some_and(|hex| hex.len() == 5 && hex.starts_with('0'));
    (rule_name && probe != upper) || leading_zero_cjk
}

#[test]
fn probes_match_python_312_except_known_divergences() {
    let mut rows = 0usize;
    let mut divergences = Vec::new();
    for line in PROBES.lines().filter(|line| !line.starts_with('#')) {
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(fields.len(), 3, "欄位數：{line:?}");
        let (probe, python, rust) = (fields[0], verdict(fields[1]), verdict(fields[2]));
        assert_eq!(unicode_tables::unicode_name(probe), rust, "{probe:?}");
        if python != rust {
            assert!(
                known_divergence(probe),
                "{probe:?}：CPython {python:?} 與本實作 {rust:?} 不同，且不屬於已知的既有差異"
            );
            divergences.push(probe);
        }
        rows += 1;
    }
    assert!(rows > 70, "探測列數太少：{rows}");
    // 兩類既有差異都要在清單裡出現，否則規則檢查形同虛設。
    assert!(
        divergences.iter().any(|probe| probe.contains("ga")),
        "{divergences:?}"
    );
    assert!(
        divergences.iter().any(|probe| probe.ends_with("-04E00")),
        "{divergences:?}"
    );
}

#[test]
fn hash_key_collision_probe_is_listed_and_rejected() {
    // 與表內 `MATHEMATICAL MONOSPACE SMALL O` 的 44 位元雜湊鍵相同的不存在名稱，必須在清單內且兩欄都是拒絕。
    let row = PROBES
        .lines()
        .find(|line| line.starts_with("ZQAATAGFQB\t"))
        .expect("清單含碰撞名稱");
    assert_eq!(row, "ZQAATAGFQB\t-\t-");
    assert_eq!(unicode_tables::unicode_name("ZQAATAGFQB"), None);
    assert_eq!(
        unicode_tables::unicode_name("MATHEMATICAL MONOSPACE SMALL O"),
        Some('\u{1d698}')
    );
}
