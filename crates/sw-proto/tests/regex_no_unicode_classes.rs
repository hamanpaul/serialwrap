//! v053 體積 S2：regex 相依不帶 Unicode 屬性表，repo 內直接交給 regex crate 的樣式不得依賴 Unicode 類別。
//!
//! 使用者輸入（profile 的 prompt／login regex、event 規則、`--completion-regex` 等）一律經 `pyre` 轉成
//! 明確的碼位範圍再交給 fancy-regex；本檔掃描所有直接建立 regex 的呼叫點，非字面樣式只允許逐點核准的來源。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use sw_proto::pyre::{compile, PyFlags, PyMatch};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo 根目錄")
}

/// 會把字串交給 regex crate 編譯的呼叫。
const CONSTRUCTORS: &[&str] = &[
    "Regex::new(",
    "RegexBuilder::new(",
    "RegexSet::new(",
    "RegexSetBuilder::new(",
    "NFA::new(",
    "NFA::new_many(",
    "Builder::new().build(",
    "regex_syntax::parse(",
    ".build(",
    ".build_many(",
];

/// 非字面樣式的核准來源：（檔案相對路徑、呼叫、理由）。每一筆都必須實際被用到。
const DYNAMIC_SOURCES: &[(&str, &str, &str)] = &[
    (
        "crates/sw-proto/src/pyre/mod.rs",
        "RegexBuilder::new(",
        "pyre translate 的輸出：字元類別已展開成 \\x{..} 範圍，只用 m／s 旗標",
    ),
    (
        "crates/sw-proto/src/pyre/line.rs",
        ".build(",
        "pyre translate_single_line 的輸出（同上），編成 Thompson NFA",
    ),
    (
        "crates/sw-daemon/tests/issue311_secret_echo.rs",
        "Regex::new(",
        "contracts/wal_meta_events.schema.json 的 pattern；由 schema_patterns_avoid_unicode_classes 另行檢查",
    ),
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("讀取目錄項目").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if name != "target" && !name.starts_with('.') {
                rust_files(&path, out);
            }
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
}

/// 解析 `text` 開頭的 Rust 字串字面值（`"…"`、`r"…"`、`r#"…"#`），回傳樣式原文。
fn string_literal(text: &str) -> Option<String> {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix('r') {
        let hashes = rest.len() - rest.trim_start_matches('#').len();
        let body = rest[hashes..].strip_prefix('"')?;
        let terminator = format!("\"{}", "#".repeat(hashes));
        return Some(body[..body.find(&terminator)?].to_string());
    }
    let body = text.strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(value),
            '\\' => match chars.next()? {
                'n' => value.push('\n'),
                't' => value.push('\t'),
                'r' => value.push('\r'),
                '0' => value.push('\0'),
                '\n' => {
                    while chars.as_str().starts_with(char::is_whitespace) {
                        chars.next();
                    }
                }
                other => value.push(other),
            },
            other => value.push(other),
        }
    }
    None
}

/// 樣式中依賴 Unicode 表的語法：`\d \D \w \W \s \S \b \B \p \P`，以及不分大小寫旗標（含非 ASCII 字元時一定需要大小寫表）。
fn unicode_dependencies(pattern: &str) -> Vec<String> {
    let mut found = Vec::new();
    let chars: Vec<char> = pattern.chars().collect();
    let has_non_ascii = !pattern.is_ascii();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '\\' if index + 1 < chars.len() => {
                let next = chars[index + 1];
                if "dDwWsSbBpP".contains(next) {
                    found.push(format!("\\{next}"));
                }
                index += 2;
                continue;
            }
            '(' if chars.get(index + 1) == Some(&'?') => {
                let flags: String = chars[index + 2..]
                    .iter()
                    .take_while(|ch| ch.is_ascii_alphabetic() || **ch == '-')
                    .collect();
                let enabled = flags.split('-').next().unwrap_or_default();
                if enabled.contains('i')
                    && (has_non_ascii || !flags.contains('u') || enabled.contains('u'))
                {
                    found.push(format!("(?{flags}"));
                }
            }
            _ => {}
        }
        index += 1;
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn regex_crates_are_built_without_unicode_tables() {
    // 關掉 `unicode` 特徵後，regex-syntax 沒有 Perl 類別、屬性與大小寫表，這些樣式必須編譯失敗。
    for pattern in [r"\d", r"\w", r"\s", r"\p{L}", r"(?i)é"] {
        assert!(
            fancy_regex::Regex::new(pattern).is_err(),
            "fancy-regex 仍可編譯 {pattern:?}：Unicode 表未關閉"
        );
        assert!(
            regex_automata::nfa::thompson::NFA::new(pattern).is_err(),
            "regex-automata 仍可編譯 {pattern:?}：Unicode 表未關閉"
        );
    }
    // 明確碼位範圍與 `.` 不需要表。
    let explicit = fancy_regex::Regex::new(r"[\x{30}-\x{39}\x{660}-\x{669}]+.").expect("明確範圍");
    assert!(explicit.is_match("٣٤x").expect("比對"));
}

#[test]
fn direct_regex_patterns_avoid_unicode_classes() {
    let root = repo_root();
    let mut files = Vec::new();
    rust_files(&root.join("crates"), &mut files);
    files.sort();
    let mut violations = Vec::new();
    let mut literal_sites = 0usize;
    let mut used_dynamic: BTreeSet<(String, String)> = BTreeSet::new();
    for file in &files {
        let relative = file
            .strip_prefix(&root)
            .expect("相對路徑")
            .to_string_lossy()
            .replace('\\', "/");
        if relative == "crates/sw-proto/tests/regex_no_unicode_classes.rs" {
            continue;
        }
        let source = std::fs::read_to_string(file).expect("讀取原始碼");
        let mentions_regex_crate = ["fancy_regex", "regex_automata", "regex_syntax", "regex::"]
            .iter()
            .any(|name| source.contains(name));
        if !mentions_regex_crate {
            continue;
        }
        for constructor in CONSTRUCTORS {
            for (offset, _) in source.match_indices(constructor) {
                // `.build(`／`.build_many(` 只計 regex-automata 的 Thompson 編譯器。
                if constructor.starts_with('.') && !source[..offset].contains("Compiler::new()") {
                    continue;
                }
                let line = source[..offset].matches('\n').count() + 1;
                let argument = &source[offset + constructor.len()..];
                match string_literal(argument) {
                    Some(pattern) => {
                        literal_sites += 1;
                        for dependency in unicode_dependencies(&pattern) {
                            violations
                                .push(format!("{relative}:{line}: {dependency} 於 {pattern:?}"));
                        }
                    }
                    None => {
                        if DYNAMIC_SOURCES
                            .iter()
                            .any(|(path, call, _)| *path == relative && call == constructor)
                        {
                            used_dynamic.insert((relative.clone(), (*constructor).to_string()));
                        } else {
                            violations.push(format!(
                                "{relative}:{line}: 非字面 regex 樣式未經核准（{constructor}）"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "直接交給 regex crate 的樣式依賴 Unicode 類別：\n{}",
        violations.join("\n")
    );
    assert!(
        literal_sites >= 5,
        "掃描器未找到 yaml11 resolver 的字面樣式（只找到 {literal_sites} 處）"
    );
    let stale: Vec<&str> = DYNAMIC_SOURCES
        .iter()
        .filter(|(path, call, _)| {
            !used_dynamic.contains(&((*path).to_string(), (*call).to_string()))
        })
        .map(|(path, _, _)| *path)
        .collect();
    assert!(stale.is_empty(), "核准清單中有已不存在的呼叫點：{stale:?}");
}

fn collect_schema_patterns(value: &str, out: &mut Vec<String>) {
    // 只需 `"pattern": "<字串>"` 這個形狀；以 JSON 字串字面值規則解碼。
    for (offset, _) in value.match_indices("\"pattern\"") {
        let rest = value[offset + "\"pattern\"".len()..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        if let Some(pattern) = string_literal(rest) {
            out.push(pattern);
        }
    }
}

#[test]
fn schema_patterns_avoid_unicode_classes() {
    // issue311 測試把 WAL META schema 的 pattern 直接交給 fancy-regex。
    let path = repo_root().join("contracts/wal_meta_events.schema.json");
    let text = std::fs::read_to_string(&path).expect("讀取 schema");
    let mut patterns = Vec::new();
    collect_schema_patterns(&text, &mut patterns);
    assert!(!patterns.is_empty(), "schema 應有 pattern");
    let violations: Vec<String> = patterns
        .iter()
        .flat_map(|pattern| {
            unicode_dependencies(pattern)
                .into_iter()
                .map(move |dep| format!("{dep} 於 {pattern:?}"))
        })
        .collect();
    assert!(violations.is_empty(), "{}：{violations:?}", path.display());
    for pattern in &patterns {
        fancy_regex::Regex::new(pattern)
            .unwrap_or_else(|error| panic!("{pattern:?} 無法編譯：{error}"));
    }
}

#[test]
fn unicode_dependency_detector_flags_known_forms() {
    for pattern in [
        r"\d",
        r"[\w-]",
        r"a\sb",
        r"\bx",
        r"\p{Greek}",
        r"\PL",
        "(?i)é",
        "(?i)abc",
        "(?im)x",
    ] {
        assert!(
            !unicode_dependencies(pattern).is_empty(),
            "{pattern:?} 應被判定為依賴 Unicode 表"
        );
    }
    for pattern in [
        r"[0-9]+", r"\\d", r"\x{660}", r"(?m)^a$", r"(?s:.)", r"(?-i:a)", r"\n\t",
    ] {
        assert!(
            unicode_dependencies(pattern).is_empty(),
            "{pattern:?} 不應被判定為依賴 Unicode 表"
        );
    }
}

fn py_search(pattern: &str, hay: &str) -> Option<(usize, usize)> {
    let regex = compile(pattern, PyFlags::default())
        .unwrap_or_else(|error| panic!("{pattern:?}：{error:?}"));
    regex.search(hay).map(|PyMatch { start, end }| (start, end))
}

#[test]
fn pyre_still_expands_python_unicode_classes() {
    // 期望值為 CPython 3.12.3 `re.search` 的實測結果（碼位索引）；pyre 自行把類別展開成明確範圍，不靠 regex 的表。
    let cases: &[(&str, &str, Option<(usize, usize)>)] = &[
        (r"\w+", "héllo wörld", Some((0, 5))),
        (r"\d", "x٣", Some((1, 2))),
        (r"\s", "a\u{3000}b", Some((1, 2))),
        (r"\bwörld\b", "héllo wörld", Some((6, 11))),
        (r"\B", "ab", Some((1, 1))),
        (r"\W", "é_", None),
        (r"\D", "٣a", Some((1, 2))),
        (r"\S", "\u{3000}x", Some((1, 2))),
        (r"[^\w]", "éß!", Some((2, 3))),
        ("(?i)σ", "ς", Some((0, 1))),
        ("(?i)σ", "Σ", Some((0, 1))),
        ("(?i)é", "É", Some((0, 1))),
        ("(?i)k", "\u{212a}", Some((0, 1))),
        ("(?i)[à-ä]", "Â", Some((0, 1))),
        (r"(?a)\w", "é", None),
        (r"(?a)\w", "e", Some((0, 1))),
        (r"\N{LATIN SMALL LETTER E WITH ACUTE}", "É é", Some((2, 3))),
        (
            r"(?i)\N{LATIN SMALL LETTER E WITH ACUTE}",
            "É",
            Some((0, 1)),
        ),
        (r"\N{HANGUL SYLLABLE GAG}", "각", Some((0, 1))),
    ];
    for (pattern, hay, expected) in cases {
        assert_eq!(py_search(pattern, hay), *expected, "{pattern:?} 於 {hay:?}");
    }
}

#[test]
fn explicit_timestamp_rejects_non_ascii_digits_like_pyyaml() {
    // PyYAML SafeConstructor 的 timestamp regex 只認 `[0-9]`；非 ASCII 數字讓 match 為 None，
    // `None.groupdict()` 拋 AttributeError（daemon 依 "invalid timestamp format" 對應）。CPython 3.12.3＋PyYAML 實測。
    for text in [
        "!!timestamp ٢٠٢٤-01-01",
        "!!timestamp 2024-01-0١",
        "!!timestamp 2024-01-01 1٢:00:00",
    ] {
        let err = sw_proto::yaml11::safe_load(text).expect_err(text);
        assert!(
            err.message.contains("invalid timestamp format"),
            "{text:?} → {:?}",
            err.message
        );
    }
    // 隱式解析本來就只認 ASCII 數字：維持字串。
    let plain = sw_proto::yaml11::safe_load("٢٠٢٤-01-01").unwrap();
    assert_eq!(sw_proto::yaml11::py_str_of(&plain), "٢٠٢٤-01-01");
}
