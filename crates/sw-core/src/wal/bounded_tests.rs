//! issue 272（rulings v053「WAL 讀取」W1～W10）：新讀法與 0.5.2 整檔實作（[`super::reference`]）的等價測試，
//! 以及索引、快照與讀取量上限的行為測試。
//!
//! - 等價測試以決定性產生器做出大量 WAL 內容（多 COM、META、秘密遮罩列、長列跨塊、空列、壞 JSON、seq 重複或倒退、
//!   seq 超過 u64、結尾半列、CRLF、只有一列、空檔），對 latest／range × 各種 limit、from_seq、COM 篩選逐一比較，
//!   輸出必須完全相同。塊大小設成很小，讓列與塊的邊界一定被踩到。
//! - 種子數預設為 [`DEFAULT_SEEDS`]；審查時可用環境變數 `SW_WAL_EQ_SEEDS`（數量）與 `SW_WAL_EQ_SEED_BASE`
//!   （起始種子）放大，例如 `SW_WAL_EQ_SEEDS=2000`。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::wal_fs::FakeWalFs;
use sw_pal::{FileIdentity, PalError, PalResult, WalFile, WalFs, WalReadFile, WalWriteError};
use sw_proto::pycompat::b2a_base64;
use sw_proto::pyjson::{dumps_dict, loads, PyDict, PyInt, PyValue, RPC_WIRE};
use sw_proto::wal_types::{crc32_hex, WalRecord};

use super::reference;
use super::{WalAppendReq, WalConfig, WalReadTuning, WalWriter};

const WAL_DIR: &str = "/wal";
const DEFAULT_SEEDS: u64 = 160;
const DEFAULT_EVENT_SEEDS: u64 = 48;
const COMS: [&str; 5] = ["COM0", "COM1", "COM2", "COM3", "WAL"];

fn wal_path() -> PathBuf {
    Path::new(WAL_DIR).join("raw.wal.ndjson")
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// xorshift64*：決定性、無外部相依。
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03 | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }

    /// 千分之 `per_mille` 的機率。
    fn chance(&mut self, per_mille: u64) -> bool {
        self.below(1000) < per_mille
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

fn tuning(block: usize, index_stride: u64, index_max_entries: usize) -> WalReadTuning {
    WalReadTuning {
        block,
        index_stride,
        index_max_entries,
    }
}

fn random_tuning(rng: &mut Rng, small_content: bool) -> WalReadTuning {
    let block = if small_content {
        *rng.pick(&[1usize, 2, 3, 5, 7, 16, 64, 4096])
    } else {
        *rng.pick(&[7usize, 13, 64, 256, 4096])
    };
    let stride = *rng.pick(&[1u64, 7, 64, 512, 4096]);
    let entries = *rng.pick(&[2usize, 3, 5, 8, 4096]);
    tuning(block, stride, entries)
}

fn open_writer(fs: &Arc<FakeWalFs>, tuning: WalReadTuning, rotate_bytes: u64) -> WalWriter {
    let clock = FakeClock::at(1_000_000_000, 1_766_534_400_000_000);
    open_writer_with_clock(fs, tuning, rotate_bytes, clock)
}

fn open_writer_with_clock(
    fs: &Arc<FakeWalFs>,
    tuning: WalReadTuning,
    rotate_bytes: u64,
    clock: Arc<FakeClock>,
) -> WalWriter {
    let writer = WalWriter::open_tuned(
        WalConfig {
            dir: PathBuf::from(WAL_DIR),
            rotate_bytes,
        },
        fs.clone(),
        clock,
        tuning,
    );
    writer.set_warn_sink(Arc::new(|_| {}));
    writer
}

fn meta_variant(rng: &mut Rng) -> PyDict {
    match rng.below(6) {
        0 | 1 => PyDict::new(),
        2 => PyDict::from_pairs(vec![
            ("event".into(), PyValue::from("command_done")),
            ("seq".into(), PyValue::Int(PyInt::Small(999_999))),
            (
                "nested".into(),
                PyValue::Dict(PyDict::from_pairs(vec![
                    ("seq".into(), PyValue::Int(PyInt::Small(1))),
                    (
                        "arr".into(),
                        PyValue::List(vec![
                            PyValue::Int(PyInt::Small(1)),
                            PyValue::Float(2.5),
                            PyValue::Null,
                            PyValue::Bool(true),
                            PyValue::from("s"),
                        ]),
                    ),
                ])),
            ),
        ]),
        3 => PyDict::from_pairs(vec![
            ("text".into(), PyValue::from("中文字串與 emoji 😀")),
            ("esc".into(), PyValue::from("a\"b\\c\n\t\u{1}\u{7f}")),
            ("com".into(), PyValue::from("COM9")),
        ]),
        4 => PyDict::from_pairs(vec![
            ("masked".into(), PyValue::from("******")),
            ("secret_mask".into(), PyValue::Bool(true)),
            (
                "mask_ranges".into(),
                PyValue::List(vec![PyValue::Int(PyInt::Small(0))]),
            ),
        ]),
        _ => PyDict::from_pairs(vec![(
            "big".into(),
            PyValue::Int(PyInt::Big(
                "123456789012345678901234567890123456789012".into(),
            )),
        )]),
    }
}

/// 寫入端格式的一列（不含換行）。
fn canonical_line(seq: u64, com: &str, dir: &str, payload: &[u8], meta: PyDict) -> Vec<u8> {
    WalRecord {
        seq,
        mono_ts_ns: seq.wrapping_mul(4_000_000),
        wall_ts: "2026-12-24T00:00:00.000000+00:00".into(),
        com: Some(com.to_string()),
        dir: dir.to_string(),
        source: "device".into(),
        cmd_id: None,
        len: payload.len() as u64,
        crc32_hex: crc32_hex(payload),
        payload_b64: b2a_base64(payload),
        loss_flag: false,
        meta,
        rotation_failed: None,
    }
    .to_line()
    .into_bytes()
}

fn random_canonical(rng: &mut Rng, seq: u64) -> Vec<u8> {
    let com = *rng.pick(&COMS);
    let dir = if com == "WAL" {
        "META"
    } else {
        *rng.pick(&["RX", "TX", "META"])
    };
    let len = if rng.chance(40) {
        2000 + rng.below(5000) as usize
    } else if rng.chance(100) {
        0
    } else {
        rng.below(120) as usize
    };
    let payload = if rng.chance(80) {
        b"********".to_vec()
    } else {
        rng.bytes(len)
    };
    let meta = meta_variant(rng);
    canonical_line(seq, com, dir, &payload, meta)
}

/// 0.5.2 讀法必須逐列重現的非常規列。
fn odd_line(rng: &mut Rng, seq: u64) -> Vec<u8> {
    let s = seq;
    let line: Vec<u8> = match rng.below(40) {
        0 => format!(r#"{{"seq":{s},"com":"COM0","seq":{}}}"#, s + 5).into_bytes(),
        1 => format!(r#"{{"s\u0065q":{s},"com":"COM1"}}"#).into_bytes(),
        2 => format!(r#"{{"seq":{s}.0,"com":"COM0"}}"#).into_bytes(),
        3 => format!(r#"{{"seq":"{s}","com":"COM0"}}"#).into_bytes(),
        4 => br#"{"seq":-7,"com":"COM2"}"#.to_vec(),
        5 => br#"{"seq":18446744073709551616,"com":"COM0"}"#.to_vec(),
        6 => br#"{"seq":340282366920938463463374607431768211456,"com":"COM0"}"#.to_vec(),
        7 => br#"{"seq":-340282366920938463463374607431768211457,"com":"COM0"}"#.to_vec(),
        8 => br#"{"seq":-0,"com":"COM3"}"#.to_vec(),
        9 => br#"{"com":"COM0","dir":"RX"}"#.to_vec(),
        10 => format!(r#"{{"seq":{s},"com":5}}"#).into_bytes(),
        11 => format!(r#"{{"seq":{s},"com":"C\u004fM0"}}"#).into_bytes(),
        12 => format!(r#"{{"seq":{s},"com":"COM中"}}"#).into_bytes(),
        13 => format!(r#"{{"seq":{s},"com":""}}"#).into_bytes(),
        14 => rng
            .pick(&[&b"[1,2,3]"[..], b"\"str\"", b"123", b"null", b"{}", b"[]"])
            .to_vec(),
        15 => {
            let full = random_canonical(rng, s);
            let cut = rng.below(full.len() as u64) as usize;
            full[..cut].to_vec()
        }
        16 => {
            let n = rng.below(60) as usize + 1;
            rng.bytes(n).into_iter().filter(|b| *b != b'\n').collect()
        }
        17 => {
            let mut v = format!(r#"{{"seq":{s},"com":"COM0","p":""#).into_bytes();
            v.extend_from_slice(b"\xff\xfe\xc3");
            v.extend_from_slice(b"\"}");
            v
        }
        18 => {
            let mut v = b"\xff".to_vec();
            v.extend_from_slice(format!(r#"{{"seq":{s},"com":"COM0"}}"#).as_bytes());
            v
        }
        19 => {
            let mut v = "\u{feff}".as_bytes().to_vec();
            v.extend_from_slice(&random_canonical(rng, s));
            v
        }
        20 | 21 => {
            let edges = [
                " ", "\t", "\r", "\x0b", "\x0c", "\x1c", "\x1f", "\u{85}", "\u{a0}", "\u{2028}",
                "\u{3000}",
            ];
            let mut v = rng.pick(&edges).as_bytes().to_vec();
            v.extend_from_slice(&random_canonical(rng, s));
            v.extend_from_slice(rng.pick(&edges).as_bytes());
            v
        }
        22 => Vec::new(),
        23 => b"   \t".to_vec(),
        24 => b"\r".to_vec(),
        25 => {
            format!(r#"{{"seq":{s},"com":"COM1","v":NaN,"w":-Infinity,"x":Infinity}}"#).into_bytes()
        }
        26 => {
            let depth = *rng.pick(&[5usize, 40, 3000]);
            let mut v = format!(r#"{{"seq":{s},"com":"COM0","d":"#).into_bytes();
            v.extend(std::iter::repeat_n(b'[', depth));
            v.extend(std::iter::repeat_n(b']', depth));
            v.push(b'}');
            v
        }
        27 => format!(r#"{{"seq":{s},"com":"COM0","s":"\ud800x\udc00\ud83d\ude00"}}"#).into_bytes(),
        28 => format!(r#"{{"seq":{s},"com":"COM0","s":"\u00e9\u4e2d"}}"#).into_bytes(),
        29 => format!("{{\"seq\":{s},\"com\":\"COM0\",\"s\":\"a\x01b\"}}").into_bytes(),
        30 => format!(r#"{{"seq":{s},"com":"COM0",}}"#).into_bytes(),
        31 => br#"{"seq":01,"com":"COM0"}"#.to_vec(),
        32 => format!(r#"{{"seq":{s},"com":"COM0"}} x"#).into_bytes(),
        33 => br#"{"seq":1e3,"com":"COM0"}"#.to_vec(),
        34 => br#"{"meta":{"seq":5},"com":"COM0"}"#.to_vec(),
        35 => format!(r#"{{"seq":{s},"com":"COM0","x":"\/\b\f\n\r\t\"\\"}}"#).into_bytes(),
        36 => br#"{"seq":true,"com":"COM0"}"#.to_vec(),
        37 => format!(r#"{{ "seq" : {s} , "com" : "COM2" }}"#).into_bytes(),
        38 => format!("{{\"seq\":\t{s},\t\"com\":\"COM0\"}}").into_bytes(),
        _ => format!(r#"{{"seq":{s},"com":"COM1","dir":"RX","s":"\u12"}}"#).into_bytes(),
    };
    line
}

/// 一份 WAL 內容；`small` 表示列數少（塊大小可以小到 1 byte）。
fn gen_content(rng: &mut Rng) -> (Vec<u8>, bool) {
    match rng.below(24) {
        0 => return (Vec::new(), true),
        1 => return (b"\n".to_vec(), true),
        2 => return (random_canonical(rng, 1), true),
        3 => {
            let mut v = random_canonical(rng, 7);
            v.extend_from_slice(b"\r\n");
            return (v, true);
        }
        _ => {}
    }
    let small = rng.chance(300);
    let n = if small {
        rng.below(8) as usize + 1
    } else {
        rng.below(70) as usize + 1
    };
    let mut seq: u64 = rng.below(4);
    let mut out = Vec::new();
    for index in 0..n {
        if rng.chance(60) {
            // seq 重複
        } else if rng.chance(60) {
            seq = seq.saturating_sub(rng.below(5) + 1);
        } else if rng.chance(30) {
            seq += 1000;
        } else {
            seq += 1 + rng.below(2);
        }
        let line = if rng.chance(250) {
            odd_line(rng, seq.max(1))
        } else {
            random_canonical(rng, seq.max(1))
        };
        out.extend_from_slice(&line);
        let last = index + 1 == n;
        if !last {
            out.extend_from_slice(if rng.chance(50) { b"\r\n" } else { b"\n" });
        }
    }
    match rng.below(10) {
        0..=5 => out.push(b'\n'),
        6 => {
            out.push(b'\n');
            let half = random_canonical(rng, seq + 1);
            let cut = rng.below(half.len() as u64) as usize + 1;
            out.extend_from_slice(&half[..cut]);
        }
        7 => out.extend_from_slice(b"\r\n"),
        _ => {}
    }
    (out, small)
}

fn rows_json(rows: &[PyDict]) -> Vec<String> {
    rows.iter().map(|row| dumps_dict(row, &RPC_WIRE)).collect()
}

/// 比較兩組查詢結果；不同時只印筆數、truncated 與第一個不同的列（截短），避免輸出整份內容。
fn assert_same_result(actual: &(Vec<PyDict>, bool), expected: &(Vec<PyDict>, bool), context: &str) {
    let actual_rows = rows_json(&actual.0);
    let expected_rows = rows_json(&expected.0);
    if actual_rows == expected_rows && actual.1 == expected.1 {
        return;
    }
    let first_diff = actual_rows
        .iter()
        .zip(expected_rows.iter())
        .position(|(a, e)| a != e);
    let clip = |text: Option<&String>| -> String {
        text.map_or_else(|| "<none>".to_string(), |t| t.chars().take(160).collect())
    };
    let index = first_diff.unwrap_or(actual_rows.len().min(expected_rows.len()));
    panic!(
        "{context}: 結果不同；筆數 actual={} expected={}，truncated actual={} expected={}，第 {index} 筆 actual={} expected={}",
        actual_rows.len(),
        expected_rows.len(),
        actual.1,
        expected.1,
        clip(actual_rows.get(index)),
        clip(expected_rows.get(index)),
    );
}

/// 以 0.5.2 讀法列出可見列的 seq（挑選 from_seq 用）。
fn visible_seqs(content: Option<&[u8]>) -> Vec<i128> {
    let mut seqs = Vec::new();
    if let Some(bytes) = content {
        reference::for_each_wal_row(bytes, None, |_, seq| {
            seqs.push(seq);
            true
        });
    }
    seqs
}

fn pick_from_seq(rng: &mut Rng, seqs: &[i128]) -> Option<i128> {
    match rng.below(10) {
        0 | 1 => None,
        2 => Some(*rng.pick(&[-5i128, -1, 0, 1, i128::from(u64::MAX), i128::MAX - 3])),
        _ if seqs.is_empty() => Some(rng.below(10) as i128),
        _ => {
            let base = *rng.pick(seqs);
            Some(base + *rng.pick(&[-1i128, 0, 0, 1]))
        }
    }
}

fn pick_com<'a>(rng: &mut Rng) -> Option<&'a str> {
    *rng.pick(&[
        None,
        Some(""),
        Some("COM0"),
        Some("COM1"),
        Some("WAL"),
        Some("COMX"),
        Some("COM中"),
    ])
}

fn pick_limit(rng: &mut Rng) -> i128 {
    *rng.pick(&[0i128, 1, 2, 3, 5, 17, 50, 1000, -1])
}

fn assert_query(
    writer: &WalWriter,
    fs: &FakeWalFs,
    from_seq: Option<i128>,
    com: Option<&str>,
    limit: i128,
    context: &str,
) {
    let content = fs.contents(&wal_path());
    let expected = reference::tail_raw_with_meta(content.as_deref(), from_seq, com, limit);
    let actual = writer
        .tail_raw_with_meta(from_seq, com, limit)
        .unwrap_or_else(|error| panic!("{context}: 讀取失敗 {error:?}"));
    assert_same_result(
        &actual,
        &expected,
        &format!("{context}: from_seq={from_seq:?} com={com:?} limit={limit}"),
    );
}

fn assert_available(writer: &WalWriter, fs: &FakeWalFs, context: &str) {
    let content = fs.contents(&wal_path());
    assert_eq!(
        writer.available_from_seq(),
        reference::available_from_seq(content.as_deref()),
        "{context}: available_from_seq"
    );
}

fn random_queries(writer: &WalWriter, fs: &FakeWalFs, rng: &mut Rng, count: usize, context: &str) {
    let seqs = visible_seqs(fs.contents(&wal_path()).as_deref());
    for _ in 0..count {
        let from_seq = pick_from_seq(rng, &seqs);
        let com = pick_com(rng);
        let limit = pick_limit(rng);
        assert_query(writer, fs, from_seq, com, limit, context);
    }
    assert_available(writer, fs, context);
}

fn append(writer: &WalWriter, com: &str, payload: &[u8]) -> super::WalAppend {
    writer.append(WalAppendReq {
        com,
        dir: "RX",
        source: "device",
        payload,
        cmd_id: None,
        loss_flag: false,
        meta: None,
    })
}

fn lost_range_of_first_line(content: &[u8]) -> Option<(u64, u64)> {
    let first = content.split(|byte| *byte == b'\n').next()?;
    let Ok(PyValue::Dict(row)) = loads(std::str::from_utf8(first).ok()?) else {
        return None;
    };
    let meta = match row.get("meta") {
        Some(PyValue::Dict(meta)) => meta.clone(),
        _ => return None,
    };
    match meta.get("potentially_lost_seq_range") {
        Some(PyValue::List(items)) if items.len() == 2 => {
            let get = |value: &PyValue| match value {
                PyValue::Int(PyInt::Small(n)) => u64::try_from(*n).ok(),
                _ => None,
            };
            Some((get(&items[0])?, get(&items[1])?))
        }
        _ => None,
    }
}

/// 一份內容：啟動掃描（W4）、讀取（W1／W2／W3）、寫入後再讀、外部刪檔重建後再讀，逐項與 0.5.2 比較。
fn check_content(seed: u64, content: &[u8], tuning: WalReadTuning, rng: &mut Rng, queries: usize) {
    let context = format!("seed={seed} tuning={tuning:?} len={}", content.len());
    let fs = FakeWalFs::new();
    if !content.is_empty() || rng.chance(500) {
        fs.seed(&wal_path(), content);
    }
    let original = fs.contents(&wal_path());
    let writer = open_writer(&fs, tuning, u64::MAX);

    // W4：啟動時的 seq 範圍、溢位與 dirty tail 與 0.5.2 相同。
    let (maximum, first, first_nonempty_seen, overflow) =
        reference::scan_seq_bounds(original.as_deref().unwrap_or_default());
    assert_eq!(writer.current_seq(), maximum, "{context}: 啟動最大 seq");
    let health = writer.health();
    assert_eq!(
        health.unhealthy_reason == Some("write_failed"),
        overflow,
        "{context}: seq 溢位判斷"
    );

    // W1／W2／W3：啟動掃描建立的索引與快照。
    random_queries(&writer, &fs, rng, queries, &format!("{context} 啟動後"));

    let appended = append(&writer, "COM1", b"after-open\r\n");
    if overflow || maximum == u64::MAX {
        assert!(!appended.ok, "{context}: seq 溢位時不得寫入");
        return;
    }
    assert!(appended.ok, "{context}: 寫入失敗");
    let calls = fs.write_calls(&wal_path());
    let last_write = calls.last().expect("至少寫入一次");
    assert_eq!(
        last_write.first() == Some(&b'\n'),
        reference::dirty_tail(original.as_deref()),
        "{context}: dirty tail"
    );
    random_queries(
        &writer,
        &fs,
        rng,
        queries / 2 + 1,
        &format!("{context} 寫入後"),
    );

    // 外部刪檔後重建：WAL_RECREATED 的範圍來自啟動掃描的第一筆與最大 seq。
    fs.external_unlink(&wal_path());
    let recreated = append(&writer, "COM2", b"after-unlink");
    assert!(recreated.ok, "{context}: 重建寫入失敗");
    let file_first = if first_nonempty_seen {
        first
    } else {
        Some(maximum + 1)
    };
    let expected_range = file_first
        .filter(|f| *f >= 1 && maximum + 1 >= *f)
        .map(|f| (f, maximum + 1));
    let new_content = fs.contents(&wal_path()).expect("重建後應有檔案");
    assert_eq!(
        lost_range_of_first_line(&new_content),
        expected_range,
        "{context}: WAL_RECREATED 範圍"
    );
    random_queries(
        &writer,
        &fs,
        rng,
        queries / 2 + 1,
        &format!("{context} 重建後"),
    );
}

/// 本執行緒範圍查詢走過的路徑：`[索引定位, 索引驗證失敗, 無可用索引]`。
fn range_paths() -> [u64; 3] {
    super::read::RANGE_PATHS.with(|paths| paths.get())
}

#[test]
fn i272_equivalence_generated_contents_match_052() {
    let seeds = env_u64("SW_WAL_EQ_SEEDS", DEFAULT_SEEDS);
    let base = env_u64("SW_WAL_EQ_SEED_BASE", 1);
    for seed in base..base + seeds {
        let mut rng = Rng::new(seed);
        let (content, small) = gen_content(&mut rng);
        let tuning = random_tuning(&mut rng, small || content.len() < 2048);
        check_content(seed, &content, tuning, &mut rng, 24);
    }
    // 等價比對必須同時涵蓋索引定位與由檔頭掃描兩條路徑。
    let [indexed, rejected, unindexed] = range_paths();
    assert!(
        indexed > 0 && unindexed > 0,
        "範圍查詢路徑涵蓋不足：{:?}",
        [indexed, rejected, unindexed]
    );
}

/// 固定的邊界內容：空檔、只有換行、只有一列（有無換行）、CRLF、長列跨塊、結尾半列、全是壞列。
#[test]
fn i272_equivalence_corner_contents_all_block_sizes() {
    let long = canonical_line(3, "COM0", "RX", &vec![b'x'; 70_000], PyDict::new());
    let mut contents: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"\n".to_vec(),
        b"\n\n\r\n".to_vec(),
        canonical_line(1, "COM0", "RX", b"a", PyDict::new()),
        [
            canonical_line(1, "COM0", "RX", b"a", PyDict::new()),
            b"\n".to_vec(),
        ]
        .concat(),
        [
            canonical_line(1, "COM0", "RX", b"a", PyDict::new()),
            b"\r\n".to_vec(),
        ]
        .concat(),
        b"garbage\n{bad json\n[1,2]\n".to_vec(),
    ];
    let mut mixed = Vec::new();
    for seq in 1..=6u64 {
        mixed.extend_from_slice(&canonical_line(
            seq,
            COMS[seq as usize % 4],
            "RX",
            b"payload",
            PyDict::new(),
        ));
        mixed.push(b'\n');
    }
    mixed.extend_from_slice(&long);
    mixed.extend_from_slice(b"\r\n");
    for seq in 7..=9u64 {
        mixed.extend_from_slice(&canonical_line(
            seq,
            COMS[seq as usize % 4],
            "RX",
            b"payload",
            PyDict::new(),
        ));
        mixed.push(b'\n');
    }
    let half = canonical_line(10, "COM1", "RX", b"half", PyDict::new());
    mixed.extend_from_slice(&half[..half.len() / 2]);
    contents.push(mixed.clone());
    let mut complete_without_newline = mixed[..mixed.len() - half.len() / 2].to_vec();
    complete_without_newline.extend_from_slice(&half);
    contents.push(complete_without_newline);

    let froms = [
        None,
        Some(-1i128),
        Some(0),
        Some(2),
        Some(3),
        Some(8),
        Some(9),
        Some(10),
        Some(11),
    ];
    let coms = [None, Some(""), Some("COM0"), Some("COM1"), Some("COMX")];
    let limits = [0i128, 1, 2, 3, 100, -1];
    for (index, content) in contents.iter().enumerate() {
        for block in [1usize, 2, 3, 7, 64, 4096, 65_536] {
            if block < 7 && content.len() > 4096 {
                continue;
            }
            let fs = FakeWalFs::new();
            fs.seed(&wal_path(), content);
            let writer = open_writer(&fs, tuning(block, 16, 3), u64::MAX);
            let context = format!("corner#{index} block={block}");
            let (maximum, _, _, _) = reference::scan_seq_bounds(content);
            assert_eq!(writer.current_seq(), maximum, "{context}");
            for from_seq in froms {
                for com in coms {
                    for limit in limits {
                        assert_query(&writer, &fs, from_seq, com, limit, &context);
                    }
                }
            }
            assert_available(&writer, &fs, &context);
        }
    }
}

/// 檔案不存在：與 0.5.2 相同回空結果、`available_from_seq` 為 `None`。
#[test]
fn i272_missing_file_matches_052() {
    let fs = FakeWalFs::new();
    let writer = open_writer(&fs, tuning(7, 16, 4), u64::MAX);
    for from_seq in [None, Some(0i128), Some(5)] {
        assert_query(&writer, &fs, from_seq, None, 10, "檔案不存在");
    }
    assert_eq!(writer.available_from_seq(), None);
}

/// 外部追加的一列（低 seq、結尾含換行）；`wall_ts` 與寫入端、預置內容都不同，尾端 64 bytes 不會剛好相同。
fn external_row(rng: &mut Rng) -> Vec<u8> {
    let seq = rng.below(5) + 1;
    let mut row = random_canonical(rng, seq);
    row.push(b'\n');
    change_row_time(&mut row, 0);
    row
}

/// 寫入端事件後（輪替、reset、外部截斷／長回／替換／追加、改寫第一列、外部刪檔重建、半列寫入失敗）逐步比較
/// （W2、W3、W5、W8）。外部改動避開 W10 不保證察覺的情形：不就地改寫中間的列，截斷或追加後的長度也不恰好等於
/// 索引記錄的長度（下一筆 append 之後，原本的尾端就不再是依據）。
#[test]
fn i272_equivalence_after_writer_events() {
    let seeds = env_u64("SW_WAL_EQ_SEEDS", DEFAULT_EVENT_SEEDS)
        .min(env_u64("SW_WAL_EQ_EVENT_SEEDS", u64::MAX));
    let base = env_u64("SW_WAL_EQ_SEED_BASE", 1);
    for seed in base..base + seeds.max(1) {
        let mut rng = Rng::new(seed ^ 0xA5A5);
        let tuning = random_tuning(&mut rng, false);
        let rotate = *rng.pick(&[1_500u64, 4_000, 20_000, u64::MAX]);
        let fs = FakeWalFs::new();
        if rng.chance(300) {
            let (content, _) = gen_content(&mut rng);
            fs.seed(&wal_path(), &content);
        }
        let clock = FakeClock::at(1_000_000_000, 1_766_534_400_000_000);
        let writer = open_writer_with_clock(&fs, tuning, rotate, clock.clone());
        for step in 0..40 {
            let context = format!("seed={seed} step={step} tuning={tuning:?} rotate={rotate}");
            match rng.below(20) {
                0 => {
                    let _ = writer.reset();
                }
                1 => {
                    let len = fs.contents(&wal_path()).map_or(0, |c| c.len());
                    let mut cut = rng.below(len as u64 + 1);
                    if writer.index_end() == Some(cut) {
                        cut = cut.saturating_sub(1);
                    }
                    fs.external_truncate(&wal_path(), cut as usize);
                }
                2 => {
                    let (content, _) = gen_content(&mut rng);
                    fs.external_replace(&wal_path(), &content);
                    clock.advance(Duration::from_millis(60));
                }
                3 => {
                    let mut extra = external_row(&mut rng);
                    let len = fs.contents(&wal_path()).map_or(0, |c| c.len());
                    if writer.index_end() == Some((len + extra.len()) as u64) {
                        extra.insert(0, b'\n');
                    }
                    fs.external_append(&wal_path(), &extra);
                }
                4 => {
                    fs.external_unlink(&wal_path());
                }
                5 => {
                    // 半列：部分寫入後重試成功，或重試也失敗（留下半列或缺換行的完整 JSON）。
                    fs.fail_next_write_partial(
                        &wal_path(),
                        rng.below(400) as usize,
                        PalError::io(28, "[Errno 28] No space left on device"),
                    );
                    if rng.chance(500) {
                        fs.fail_next_writes(
                            &wal_path(),
                            1,
                            PalError::io(28, "[Errno 28] No space left on device"),
                        );
                    }
                    let _ = append(&writer, "COM0", b"partial");
                }
                6 => {
                    fs.fail_next_writes(
                        &wal_path(),
                        1,
                        PalError::io(28, "[Errno 28] No space left on device"),
                    );
                    let _ = append(&writer, "COM3", b"lost");
                }
                7 => clock.advance(Duration::from_millis(60)),
                8 => {
                    // 截斷後長回，比索引記錄的長度更長。
                    if let Some(content) = fs.contents(&wal_path()) {
                        let cut = rng.below(content.len() as u64 + 1);
                        let mut regrown = external_row(&mut rng);
                        while cut + regrown.len() as u64 <= writer.index_end().unwrap_or(0) {
                            regrown.extend_from_slice(&external_row(&mut rng));
                        }
                        fs.external_truncate(&wal_path(), cut as usize);
                        fs.external_append(&wal_path(), &regrown);
                    }
                }
                9 => {
                    // 同 inode 就地改寫第一列：seq 改成等寬的 9…9。
                    if let Some(content) = fs.contents(&wal_path()) {
                        let first = row_spans(&content).first().copied();
                        if first.is_some_and(|(_, end)| seq_digits(&content[..end]).is_some()) {
                            rewrite_same_inode(&fs, &nine_row_seq(&content, 0).0);
                        }
                    }
                }
                _ => {
                    for _ in 0..rng.below(12) + 1 {
                        let com = *rng.pick(&COMS[..4]);
                        let len = if rng.chance(50) {
                            3000
                        } else {
                            rng.below(90) as usize
                        };
                        let payload = rng.bytes(len);
                        let _ = append(&writer, com, &payload);
                    }
                }
            }
            random_queries(&writer, &fs, &mut rng, 6, &context);
        }
    }
}

/// 新檔第一筆寫入只寫出缺換行的完整 JSON（重試也失敗）：該列對讀取端可見，`available_from_seq` 必須是它的 seq。
#[test]
fn i272_partial_first_row_after_reset_matches_052() {
    for accept in [usize::MAX, 10, 0] {
        let fs = FakeWalFs::new();
        let writer = open_writer(&fs, tuning(16, 64, 4), u64::MAX);
        for _ in 0..5 {
            assert!(append(&writer, "COM0", b"before").ok);
        }
        writer.reset().unwrap();
        fs.fail_next_write_partial(
            &wal_path(),
            accept,
            PalError::io(28, "[Errno 28] No space left on device"),
        );
        fs.fail_next_writes(
            &wal_path(),
            1,
            PalError::io(28, "[Errno 28] No space left on device"),
        );
        let failed = append(&writer, "COM1", b"half");
        assert!(!failed.ok, "accept={accept}：重試失敗應回報失敗");
        for _ in 0..3 {
            assert!(append(&writer, "COM2", b"after").ok);
        }
        let context = format!("accept={accept}");
        assert_available(&writer, &fs, &context);
        for from_seq in [None, Some(0i128), Some(1), Some(2)] {
            for com in [None, Some("COM1"), Some("COM2")] {
                assert_query(&writer, &fs, from_seq, com, 10, &context);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 讀取量上限（W1、W2、W3、W4）：以計數的假檔案系統斷言讀取量不隨檔案大小成長。
// ---------------------------------------------------------------------------

/// 只含寫入端格式列的 WAL（4 個 COM 輪流、payload 46 bytes），長度至少 `bytes`。回傳內容與最後一筆 seq。
fn canonical_wal(bytes: usize) -> (Vec<u8>, u64) {
    let mut out = Vec::with_capacity(bytes + 512);
    let mut seq = 0u64;
    let payload = b"[12345.678901] wlan0: STA aa:bb:cc:dd:ee:ff IEEE";
    while out.len() < bytes {
        seq += 1;
        out.extend_from_slice(&canonical_line(
            seq,
            COMS[(seq % 4) as usize],
            "RX",
            payload,
            PyDict::new(),
        ));
        out.push(b'\n');
    }
    (out, seq)
}

/// 預設讀取參數的 writer，開在預置內容上；回傳後歸零讀取統計。
fn production_writer(content: &[u8]) -> (Arc<FakeWalFs>, WalWriter) {
    let fs = FakeWalFs::new();
    fs.seed(&wal_path(), content);
    let writer = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(WAL_DIR),
            rotate_bytes: 67_108_864,
        },
        fs.clone(),
        FakeClock::at(1_000_000_000, 1_766_534_400_000_000),
    );
    writer.set_warn_sink(Arc::new(|_| {}));
    fs.reset_read_stats();
    (fs, writer)
}

/// 讀取上限：4 個 64 KiB 塊（列寬約 300 bytes，50 筆加上 COM 篩選與索引間距都遠小於此）。
const READ_BOUND: u64 = 4 * 65_536;

fn measure<T>(fs: &FakeWalFs, op: impl FnOnce() -> T) -> (T, sw_pal::fakes::wal_fs::WalReadStats) {
    fs.reset_read_stats();
    let value = op();
    (value, fs.read_stats(&wal_path()))
}

#[test]
fn i272_latest_50_reads_bounded_bytes_independent_of_file_size() {
    let mut observed = Vec::new();
    for size in [1usize << 20, 6 << 20] {
        let (content, _) = canonical_wal(size);
        let (fs, writer) = production_writer(&content);
        for com in [None, Some("COM0")] {
            let ((rows, truncated), stats) =
                measure(&fs, || writer.tail_raw_with_meta(None, com, 50).unwrap());
            assert_eq!(rows.len(), 50);
            assert!(truncated);
            assert_eq!(stats.read_all_calls, 0, "latest 查詢不得整檔讀取");
            assert!(
                stats.bytes <= READ_BOUND,
                "size={size} com={com:?}：最新 50 筆讀了 {} bytes，超過上限 {READ_BOUND}",
                stats.bytes
            );
            observed.push((com, stats.bytes));
        }
    }
    // 6 倍大的檔案最多多讀一個塊（塊對齊的差異），不得成比例成長。
    assert!(
        observed[2].1 <= observed[0].1 + 65_536,
        "讀取量不得隨檔案大小成長：{observed:?}"
    );
    assert!(
        observed[3].1 <= observed[1].1 + 65_536,
        "讀取量不得隨檔案大小成長：{observed:?}"
    );
}

#[test]
fn i272_range_queries_read_bounded_bytes_independent_of_file_size() {
    let mut observed = Vec::new();
    for size in [1usize << 20, 6 << 20] {
        let (content, last) = canonical_wal(size);
        let (fs, writer) = production_writer(&content);
        let tail_from = i128::from(last) - 20;
        let mid_from = i128::from(last / 2);
        for (from_seq, limit, expected) in [(tail_from, 200i128, 20usize), (mid_from, 10, 10)] {
            let ((rows, _), stats) = measure(&fs, || {
                writer
                    .tail_raw_with_meta(Some(from_seq), None, limit)
                    .unwrap()
            });
            assert_eq!(rows.len(), expected);
            assert_eq!(stats.read_all_calls, 0, "range 查詢不得整檔讀取");
            assert!(
                stats.bytes <= READ_BOUND,
                "size={size} from_seq={from_seq}：讀了 {} bytes，超過上限 {READ_BOUND}",
                stats.bytes
            );
            observed.push(stats.bytes);
        }
    }
    assert!(observed.iter().all(|bytes| *bytes <= READ_BOUND));
}

/// W3 補充：`available_from_seq` 只讀第一列（含換行），與檔案大小無關。
fn assert_only_first_row(
    stats: sw_pal::fakes::wal_fs::WalReadStats,
    content: &[u8],
    context: &str,
) {
    let first_row = row_spans(content)[0].1 as u64;
    assert_eq!(stats.read_all_calls, 0, "{context}");
    assert!(
        stats.bytes <= first_row,
        "{context}：讀了 {} bytes，超過第一列的 {first_row} bytes",
        stats.bytes
    );
}

#[test]
fn i272_available_from_seq_is_o1_when_tracked() {
    let (content, _) = canonical_wal(1 << 20);
    let (fs, writer) = production_writer(&content);
    let (available, stats) = measure(&fs, || writer.available_from_seq());
    assert_eq!(available, Some(1));
    assert_eq!(stats.read_all_calls, 0);
    assert_only_first_row(stats, &content, "W3：寫入端記住現行檔第一列");

    // 輪替後：新檔第一列由寫入端更新，仍只讀第一列。
    let fs = FakeWalFs::new();
    let writer = open_writer(&fs, tuning(65_536, 4096, 4096), 2_000);
    let mut last_ok = 0;
    for _ in 0..40 {
        last_ok = append(&writer, "COM0", &[b'r'; 90]).seq;
    }
    assert!(fs.list_dir(Path::new(WAL_DIR)).len() > 2, "應已輪替");
    let content = fs.contents(&wal_path()).unwrap();
    let expected = reference::available_from_seq(Some(&content));
    assert!(expected.is_some_and(|first| first > 1 && first <= i128::from(last_ok)));
    let (available, stats) = measure(&fs, || writer.available_from_seq());
    assert_eq!(available, expected);
    assert_only_first_row(stats, &content, "輪替後");

    // reset 後：第一筆是 reset 後的第一筆。
    writer.reset().unwrap();
    let first_after_reset = append(&writer, "COM1", b"x").seq;
    let content = fs.contents(&wal_path()).unwrap();
    let (available, stats) = measure(&fs, || writer.available_from_seq());
    assert_eq!(available, Some(i128::from(first_after_reset)));
    assert_only_first_row(stats, &content, "reset 後");

    // 外部刪檔重建：第一筆是重建 META。
    fs.external_unlink(&wal_path());
    let _ = append(&writer, "COM1", b"y");
    let content = fs.contents(&wal_path()).unwrap();
    let (available, stats) = measure(&fs, || writer.available_from_seq());
    assert_eq!(available, reference::available_from_seq(Some(&content)));
    assert_only_first_row(stats, &content, "重建後");
}

#[test]
fn i272_startup_scan_reads_in_fixed_blocks() {
    let (mut content, last) = canonical_wal(300_000);
    // 中間插一列 20 KB 的長列，長列跨塊時仍只以固定大小的塊讀取。
    content.extend_from_slice(&canonical_line(
        last + 1,
        "COM2",
        "RX",
        &[b'z'; 15_000],
        PyDict::new(),
    ));
    content.push(b'\n');
    let fs = FakeWalFs::new();
    fs.seed(&wal_path(), &content);
    fs.reset_read_stats();
    let writer = open_writer(&fs, tuning(4096, 4096, 4096), u64::MAX);
    let stats = fs.read_stats(&wal_path());
    assert_eq!(writer.current_seq(), last + 1);
    assert_eq!(stats.read_all_calls, 0, "W4：啟動不得整檔讀入");
    assert!(
        stats.max_request <= 4096,
        "W4：單次讀取 {} bytes 超過塊大小",
        stats.max_request
    );
    assert_eq!(
        stats.bytes,
        content.len() as u64,
        "W4：啟動串流掃描整檔一次"
    );
}

/// 啟動掃描途中檔案被外部截斷：沒有掃到開始時的長度，不得留下索引；之後的查詢與寫入仍與 0.5.2 相同。
#[test]
fn i272_startup_scan_truncated_midway_keeps_no_index() {
    let (content, _) = canonical_wal(40_000);
    let fs = FakeWalFs::new();
    fs.seed(&wal_path(), &content);
    // 第一次讀取放行，第二次讀取前暫停。
    fs.pause_next_read(&wal_path()).release();
    let pause = fs.pause_next_read(&wal_path());
    let opener = {
        let fs = fs.clone();
        thread::spawn(move || open_writer(&fs, tuning(1024, 512, 64), u64::MAX))
    };
    assert!(
        pause.wait_paused(Duration::from_secs(10)),
        "啟動掃描應在第二次讀取前暫停"
    );
    fs.external_truncate(&wal_path(), 10_000);
    pause.release();
    let writer = opener.join().unwrap();
    assert_eq!(writer.index_end(), None, "掃描期間被截斷，不得留下索引");
    for append_after in [false, true] {
        if append_after {
            assert!(append(&writer, "COM1", b"after-truncate").ok);
        }
        for from_seq in [None, Some(0i128), Some(5), Some(1_000)] {
            assert_query(&writer, &fs, from_seq, None, 50, "啟動掃描途中被截斷");
        }
        assert_available(&writer, &fs, "啟動掃描途中被截斷");
    }
}

// ---------------------------------------------------------------------------
// W7：查詢期間仍在寫入。
// ---------------------------------------------------------------------------

fn seeded_writer_for_w7() -> (Arc<FakeWalFs>, Arc<WalWriter>) {
    let (content, _) = canonical_wal(40_000);
    let fs = FakeWalFs::new();
    fs.seed(&wal_path(), &content);
    let writer = Arc::new(open_writer(&fs, tuning(1024, 512, 64), u64::MAX));
    (fs, writer)
}

/// 查詢在第一次讀檔前暫停；暫停期間寫入 30 筆。查詢只讀到查詢開始時的檔案長度：結果等於 0.5.2 讀法套用在暫停當下內容。
#[test]
fn i272_w7_query_reads_only_length_at_query_start() {
    for (from_seq, com, limit) in [
        (None, None, 50i128),
        (None, Some("COM0"), 10),
        (Some(3i128), None, 100_000),
        (Some(5), Some("COM1"), 100_000),
    ] {
        let (fs, writer) = seeded_writer_for_w7();
        let snapshot = fs.contents(&wal_path()).unwrap();
        let pause = fs.pause_next_read(&wal_path());
        let reader = {
            let writer = writer.clone();
            let com = com.map(str::to_string);
            thread::spawn(move || {
                writer
                    .tail_raw_with_meta(from_seq, com.as_deref(), limit)
                    .unwrap()
            })
        };
        assert!(
            pause.wait_paused(Duration::from_secs(10)),
            "查詢應在讀檔前暫停"
        );
        for index in 0..30 {
            assert!(append(&writer, COMS[index % 4], b"written-during-query").ok);
        }
        pause.release();
        let actual = reader.join().unwrap();
        let expected = reference::tail_raw_with_meta(Some(&snapshot), from_seq, com, limit);
        assert_same_result(
            &actual,
            &expected,
            &format!("from_seq={from_seq:?} com={com:?} limit={limit}：只能讀到查詢開始時的長度"),
        );
    }
}

/// 查詢暫停在讀檔中時，寫入仍可完成：檔案 I/O 期間不持有 WAL 寫入鎖（也不持有索引鎖）。
#[test]
fn i272_w7_append_not_blocked_while_query_reads() {
    for (from_seq, com) in [(None, None), (Some(10i128), Some("COM2"))] {
        let (fs, writer) = seeded_writer_for_w7();
        let pause = fs.pause_next_read(&wal_path());
        let reader = {
            let writer = writer.clone();
            thread::spawn(move || writer.tail_raw_with_meta(from_seq, com, 20).unwrap())
        };
        assert!(
            pause.wait_paused(Duration::from_secs(10)),
            "查詢應在讀檔前暫停"
        );
        let (done_tx, done_rx) = mpsc::channel();
        let appender = {
            let writer = writer.clone();
            thread::spawn(move || {
                for _ in 0..5 {
                    assert!(append(&writer, "COM0", b"concurrent").ok);
                }
                done_tx.send(()).unwrap();
            })
        };
        let finished = done_rx.recv_timeout(Duration::from_secs(10));
        pause.release();
        assert!(
            finished.is_ok(),
            "from_seq={from_seq:?}：查詢讀檔期間寫入被阻塞"
        );
        appender.join().unwrap();
        reader.join().unwrap();
        // available_from_seq 的退回掃描同樣不持鎖。
        fs.external_replace(&wal_path(), &canonical_wal(20_000).0);
        let pause = fs.pause_next_read(&wal_path());
        let reader = {
            let writer = writer.clone();
            thread::spawn(move || writer.available_from_seq())
        };
        if pause.wait_paused(Duration::from_secs(2)) {
            let (done_tx, done_rx) = mpsc::channel();
            let writer2 = writer.clone();
            let appender = thread::spawn(move || {
                let _ = append(&writer2, "COM0", b"concurrent-2");
                done_tx.send(()).unwrap();
            });
            let finished = done_rx.recv_timeout(Duration::from_secs(10));
            pause.release();
            assert!(finished.is_ok(), "available_from_seq 讀檔期間寫入被阻塞");
            appender.join().unwrap();
        }
        assert_eq!(reader.join().unwrap(), Some(1));
    }
}

// ---------------------------------------------------------------------------
// 快速分類器與索引記憶體上限（issue 272 實作細節）。
// ---------------------------------------------------------------------------

/// 0.5.2 對單一列的判定：`for_each_wal_row` 會走訪時回傳 seq。
fn reference_row_seq(line: &[u8], com: Option<&str>) -> Option<i128> {
    let (rows, _) = reference::tail_raw_with_meta(Some(line), None, com, 1);
    rows.first().and_then(|row| match row.get("seq") {
        Some(PyValue::Int(PyInt::Small(seq))) => Some(*seq),
        _ => None,
    })
}

/// 隨機變異一列：插入、刪除、替換 JSON 結構字元與高位元 byte。
fn mutate(rng: &mut Rng, line: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8] =
        b"{}[],:\"\\ \t\r-+.0123456789eEntfuNIa\x01\x0b\x1f\x7f\x80\xc3\xa9\xff/";
    let mut out = line.to_vec();
    for _ in 0..=rng.below(3) {
        let byte = *rng.pick(ALPHABET);
        let at = if out.is_empty() {
            0
        } else {
            rng.below(out.len() as u64 + 1) as usize
        };
        match rng.below(3) {
            0 => out.insert(at, byte),
            1 if at < out.len() => {
                out.remove(at);
            }
            _ if at < out.len() => out[at] = byte,
            _ => out.push(byte),
        }
    }
    out.retain(|byte| *byte != b'\n');
    out
}

/// 快速分類器對大量常規列、非常規列與隨機變異列的判定都與 0.5.2 完整解析相同（測試建置下 `classify`
/// 也會逐次交叉驗證）；寫入端格式的列一定走快速路徑。
#[test]
fn i272_classifier_matches_full_parse_on_mutations() {
    let seeds = env_u64("SW_WAL_EQ_SEEDS", DEFAULT_SEEDS) * 25;
    let base = env_u64("SW_WAL_EQ_SEED_BASE", 1);
    let coms = [
        None,
        Some(""),
        Some("COM0"),
        Some("COM1"),
        Some("COM中"),
        Some("C\u{fffd}M0"),
        Some("WAL"),
    ];
    let mut fast = 0u64;
    for seed in base..base + seeds {
        let mut rng = Rng::new(seed ^ 0x5eed_c1a5);
        let seq = rng.below(1_000_000) + 1;
        let canonical = random_canonical(&mut rng, seq);
        assert!(
            matches!(
                super::read::classify(&canonical),
                super::read::Class::Dict { .. }
            ),
            "seed={seed}：寫入端格式的列必須走快速路徑"
        );
        let mut lines = vec![canonical.clone(), odd_line(&mut rng, seq)];
        for _ in 0..4 {
            let source = if rng.chance(500) {
                &lines[0]
            } else {
                &lines[1]
            };
            let mutated = mutate(&mut rng, source);
            lines.push(mutated);
        }
        for line in &lines {
            if matches!(super::read::classify(line), super::read::Class::Dict { .. }) {
                fast += 1;
            }
            for com in coms {
                assert_eq!(
                    super::read::row_seq(line, com),
                    reference_row_seq(line, com),
                    "seed={seed} com={com:?} line={:?}",
                    String::from_utf8_lossy(line)
                );
            }
        }
    }
    assert!(fast >= seeds, "快速路徑命中次數過少：{fast}");
}

/// 8 byte 一組的 SWAR 掃描（找換行、字串內的 `"`／`\`／控制字元）在每個位置、各種鄰近 byte 下
/// 都與逐 byte 判定相同；字串部分以快速分類（cfg(test) 下與完整解析交叉驗證）與完整解析的結果比對。
#[test]
fn i272_swar_scanners_match_bytewise_reference() {
    // 邊界值：控制字元上緣、空白、引號／反斜線的鄰值、DEL、高位元 byte。
    let fillers: [u8; 12] = [
        b'a',
        0x1e,
        0x1f,
        0x20,
        0x21,
        0x22 ^ 0x80,
        0x5b,
        0x5d,
        0x7f,
        0x80,
        0xa2,
        0xff,
    ];
    let specials: [u8; 6] = [b'\n', b'"', b'\\', 0x00, 0x1f, 0x0a ^ 0x80];
    for &filler in &fillers {
        for &special in &specials {
            for len in 0..24usize {
                for at in 0..=len {
                    let mut bytes = vec![filler; len];
                    if at < len {
                        bytes[at] = special;
                    }
                    for start in 0..=len {
                        let expected = bytes[start..]
                            .iter()
                            .position(|&c| c == b'\n')
                            .map(|p| start + p);
                        assert_eq!(
                            super::read::find_newline(&bytes, start),
                            expected,
                            "find_newline：{bytes:?} start={start}"
                        );
                    }
                    if special == b'\n' || filler == b'\n' {
                        continue;
                    }
                    // 字串內容：分類必須與完整解析相同（不同即 panic），且合法時取得同一個 com 值。
                    let mut line = b"{\"seq\":1,\"com\":\"".to_vec();
                    line.extend_from_slice(&bytes);
                    line.extend_from_slice(b"\",\"x\":1}");
                    let class = super::read::classify(&line);
                    let slow = super::read::slow_line(&line);
                    match (class, slow) {
                        (super::read::Class::Fallback, _) => {}
                        (super::read::Class::Dict { .. }, super::read::SlowLine::Dict(_)) => {}
                        (super::read::Class::Empty, super::read::SlowLine::Empty) => {}
                        (_, super::read::SlowLine::NotDict) => {
                            panic!("快速分類接受了完整解析拒絕的列：{line:?}")
                        }
                        (_, _) => panic!("分類結果與完整解析不同：{line:?}"),
                    }
                }
            }
        }
    }
}

/// 索引筆數與配置容量不超過 4096 筆（每筆 16 bytes，合計 64 KiB）；隔筆丟棄後範圍查詢仍與 0.5.2 相同。
#[test]
fn i272_index_memory_bounded_to_64k() {
    let (content, last) = canonical_wal(6 << 20);
    let fs = FakeWalFs::new();
    fs.seed(&wal_path(), &content);
    let writer = open_writer(&fs, tuning(65_536, 1, 4096), u64::MAX);
    let (entries, capacity) = writer.index_stats();
    assert!(entries > 1_000, "應已建立索引：{entries}");
    assert!(
        entries <= 4096 && capacity <= 4096,
        "索引超過 64 KiB：entries={entries} capacity={capacity}"
    );
    for _ in 0..3_000 {
        assert!(append(&writer, "COM1", b"after-startup").ok);
    }
    let (entries, capacity) = writer.index_stats();
    assert!(
        entries <= 4096 && capacity <= 4096,
        "寫入後索引超過 64 KiB：entries={entries} capacity={capacity}"
    );
    let mut rng = Rng::new(272);
    for _ in 0..40 {
        let from_seq = i128::from(rng.below(last + 3_000 + 2));
        let limit = *rng.pick(&[1i128, 10, 50]);
        let com = pick_com(&mut rng);
        assert_query(&writer, &fs, Some(from_seq), com, limit, "隔筆丟棄後");
    }
    assert_available(&writer, &fs, "隔筆丟棄後");
    // 預設參數：同一份 6 MiB 內容的索引也不超過上限。
    let (_, production) = production_writer(&content);
    let (entries, capacity) = production.index_stats();
    assert!(entries <= 4096 && capacity <= 4096);
}

// ---------------------------------------------------------------------------
// W5：同一檔案被外部截斷後又長回（身分不變、長度回到索引記錄的長度以上），期間沒有寫入端 append。
// ---------------------------------------------------------------------------

/// 寫入端寫出 `n` 筆（COM 輪流），回傳 writer 與每列的起點位移。
fn writer_with_rows(n: u64, tuning: WalReadTuning) -> (Arc<FakeWalFs>, WalWriter, Vec<usize>) {
    let fs = FakeWalFs::new();
    let writer = open_writer(&fs, tuning, u64::MAX);
    for index in 0..n {
        assert!(
            append(
                &writer,
                COMS[(index % 4) as usize],
                format!("row-{index}").as_bytes()
            )
            .ok
        );
    }
    let content = fs.contents(&wal_path()).unwrap();
    let mut starts = vec![0usize];
    starts.extend(
        content
            .iter()
            .enumerate()
            .filter(|(_, byte)| **byte == b'\n')
            .map(|(at, _)| at + 1)
            .filter(|at| *at < content.len()),
    );
    (fs, writer, starts)
}

fn regrow_variants(original_len: usize, cut: usize) -> Vec<(String, Vec<u8>)> {
    let mut low = canonical_line(2, "COM1", "RX", b"regrown-low", PyDict::new());
    low.push(b'\n');
    let mut variants = vec![
        ("無".to_string(), Vec::new()),
        ("低 seq 一列".to_string(), low.clone()),
    ];
    // 補到剛好原長度（索引記錄的長度）。
    let pad = original_len.saturating_sub(cut);
    variants.push(("補到原長度".to_string(), vec![b'x'; pad]));
    let mut padded_row = low;
    if padded_row.len() < pad {
        padded_row.extend(std::iter::repeat_n(b' ', pad - padded_row.len()));
    }
    variants.push(("一列加空白補到原長度以上".to_string(), padded_row));
    variants
}

/// 截在第一列中間、第一列結尾、後面某列中間，再以多種內容長回：`available_from_seq` 與查詢都必須等於 0.5.2。
#[test]
fn i272_available_after_external_truncate_and_regrow_matches_052() {
    for tuning in [tuning(65_536, 4096, 4096), tuning(7, 1, 3)] {
        let probe = writer_with_rows(12, tuning);
        let content = probe.0.contents(&wal_path()).unwrap();
        let starts = probe.2;
        let cuts = [
            starts[1] / 2,
            starts[1] - 1,
            starts[1],
            starts[5] + 9,
            content.len() - 3,
        ];
        for cut in cuts {
            for (name, regrow) in regrow_variants(content.len(), cut) {
                let (fs, writer, _) = writer_with_rows(12, tuning);
                // 先讓索引在原內容上被查詢使用過。
                assert_available(&writer, &fs, "截斷前");
                fs.external_truncate(&wal_path(), cut);
                fs.external_append(&wal_path(), &regrow);
                let context = format!("tuning={tuning:?} cut={cut} 長回={name}");
                assert_available(&writer, &fs, &context);
                for from_seq in [
                    None,
                    Some(0i128),
                    Some(1),
                    Some(3),
                    Some(6),
                    Some(11),
                    Some(12),
                ] {
                    for com in [None, Some("COM1")] {
                        assert_query(&writer, &fs, from_seq, com, 50, &context);
                    }
                }
            }
        }
    }
}

/// 截斷點在某個索引項之前，長回的內容在該索引項之前插入一列大 seq、並讓索引位置那一列的 seq 與原本相同：
/// 範圍查詢不得漏掉插入的列（W5「索引與檔案不符」）。
#[test]
fn i272_range_after_external_truncate_and_regrow_keeps_inserted_rows() {
    let (fs, writer, starts) = writer_with_rows(20, tuning(4096, 1, 4096));
    let content = fs.contents(&wal_path()).unwrap();
    // 第 10 筆（seq 10）的位移是索引項；截到第 5 筆起點。
    let target = starts[9];
    let cut = starts[4];
    let mut regrow = canonical_line(999, "COM1", "RX", b"inserted", PyDict::new());
    regrow.push(b'\n');
    let filler = target - cut - regrow.len() - 1;
    regrow.extend(std::iter::repeat_n(b'x', filler));
    regrow.push(b'\n');
    assert_eq!(cut + regrow.len(), target, "索引位置必須對齊");
    // 索引位置那一列原封不動，之後接不同的新列，長度超過原長度。
    regrow.extend_from_slice(&content[target..starts[10]]);
    while cut + regrow.len() < content.len() + 64 {
        regrow.extend_from_slice(&canonical_line(30, "COM2", "RX", b"after", PyDict::new()));
        regrow.push(b'\n');
    }
    fs.external_truncate(&wal_path(), cut);
    fs.external_append(&wal_path(), &regrow);
    for from_seq in [5i128, 8, 10, 15, 19] {
        for com in [None, Some("COM1")] {
            assert_query(
                &writer,
                &fs,
                Some(from_seq),
                com,
                100,
                "截斷後於索引項前插入大 seq",
            );
        }
    }
    assert_available(&writer, &fs, "截斷後於索引項前插入大 seq");
}

// ---------------------------------------------------------------------------
// W9：同一檔案就地等長改寫，索引指到的列也被改掉。（W10：第一列、尾端與索引指到的列都不變的改寫不保證察覺，不測。）
// ---------------------------------------------------------------------------

/// `{"seq":N}` 一列一筆，seq 由 `first` 起連續 `count` 筆。
fn bare_rows(first: u64, count: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for seq in first..first + count {
        out.extend_from_slice(format!("{{\"seq\":{seq}}}\n").as_bytes());
    }
    out
}

/// 每列的 `(起點, 結尾)`；結尾含換行。
fn row_spans(content: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    while start < content.len() {
        let end = content[start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(content.len(), |at| start + at + 1);
        spans.push((start, end));
        start = end;
    }
    spans
}

/// 寫入端格式（鍵已排序，`seq` 之後只剩 `source`、`wall_ts` 兩個字串）或 `{"seq":N}` 的列：最後一個 `"seq":`
/// 之後的十進位數字所在範圍；不是這種列回 `None`。
fn seq_digits(line: &[u8]) -> Option<std::ops::Range<usize>> {
    const KEY: &[u8] = b"\"seq\":";
    if !line.starts_with(b"{") {
        return None;
    }
    let at = line.windows(KEY.len()).rposition(|window| window == KEY)? + KEY.len();
    let digits = line[at..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    (digits > 0).then(|| at..at + digits)
}

/// 就地改寫第 `row` 列：seq 的每個數字都改成 `9`（等寬、總長不變）。回傳新內容與改寫後 seq 的十進位數字
/// （可能超過 u64，例如產生器的 seq 溢位列）。
fn nine_row_seq(content: &[u8], row: usize) -> (Vec<u8>, String) {
    let (start, end) = row_spans(content)[row];
    let digits = seq_digits(&content[start..end]).expect("該列必須帶十進位 seq");
    let mut out = content.to_vec();
    for byte in &mut out[start + digits.start..start + digits.end] {
        *byte = b'9';
    }
    let text = std::str::from_utf8(&out[start + digits.start..start + digits.end])
        .unwrap()
        .to_owned();
    (out, text)
}

/// 同 [`nine_row_seq`]，改寫後的 seq 須在 u64 內（定向測試用）。
fn bump_row_seq(content: &[u8], row: usize) -> (Vec<u8>, u64) {
    let (out, text) = nine_row_seq(content, row);
    (out, text.parse().expect("定向測試的 seq 須在 u64 內"))
}

/// 同 inode 截到 0 再寫回 `content`（外部工具以 `>` 或 `cp` 覆寫同一個檔案）。
fn rewrite_same_inode(fs: &FakeWalFs, content: &[u8]) {
    fs.external_truncate(&wal_path(), 0);
    fs.external_append(&wal_path(), content);
}

fn result_seqs(rows: &[PyDict]) -> Vec<i128> {
    rows.iter()
        .map(|row| match row.get("seq") {
            Some(PyValue::Int(PyInt::Small(seq))) => *seq,
            other => panic!("非整數 seq：{other:?}"),
        })
        .collect()
}

/// 索引指到的列與它之前的某一列一起被同 inode 等長改寫（第一列、尾端、長度不變），索引來自啟動掃描或寫入端追加、
/// 各種塊大小與間距：用到該索引項的範圍查詢必須等於 0.5.2；察覺後索引放棄，再追加與其他查詢也必須相同。
#[test]
fn i272_w9_rewritten_index_entry_across_tunings_matches_052() {
    for tuning in [
        tuning(65_536, 4096, 4096),
        tuning(64, 1024, 4096),
        tuning(7, 512, 8),
    ] {
        for written in [false, true] {
            let context = format!("tuning={tuning:?} 寫入端追加={written}");
            let fs = FakeWalFs::new();
            if !written {
                fs.seed(&wal_path(), &bare_rows(1, 900));
            }
            let writer = open_writer(&fs, tuning, u64::MAX);
            if written {
                for index in 0..900u64 {
                    assert!(append(&writer, COMS[(index % 4) as usize], b"writer-row").ok);
                }
            }
            let original = fs.contents(&wal_path()).unwrap();
            let spans = row_spans(&original);
            let entries = writer.index_entry_offsets();
            // 中間的索引項；seq 由 1 起連續，等於列號加一。
            let entry = entries[entries.len() / 2];
            let indexed_row = spans
                .iter()
                .position(|span| span.0 as u64 == entry)
                .expect("索引項必須是列首");
            let from_seq = indexed_row as i128 + 1;
            assert_query(&writer, &fs, Some(from_seq), None, 2, &context);

            let earlier = (100..indexed_row)
                .find(|row| !entries.contains(&(spans[*row].0 as u64)))
                .expect("索引項之前應有未列入索引的列");
            let (mut rewritten, bumped) = bump_row_seq(&original, earlier);
            assert_eq!(bumped, 999, "{context}");
            let (start, end) = spans[indexed_row];
            let digits = seq_digits(&original[start..end]).unwrap();
            rewritten[start + digits.start] = b'x';
            assert_eq!(rewritten.len(), original.len());
            assert_eq!(rewritten[..spans[0].1], original[..spans[0].1]);
            assert!(rewritten.ends_with(&original[original.len() - 64..]));
            rewrite_same_inode(&fs, &rewritten);

            let (rows, _) = writer.tail_raw_with_meta(Some(from_seq), None, 2).unwrap();
            assert_eq!(
                result_seqs(&rows)[0],
                999,
                "{context}：不得跳過索引位置之前被改寫的列"
            );
            for append_after in [false, true] {
                if append_after {
                    assert!(append(&writer, "COM1", b"after-rewrite").ok);
                }
                for from in [0i128, 100, from_seq, from_seq + 50, 899, 900, 998, 999] {
                    for com in [None, Some("COM1")] {
                        assert_query(&writer, &fs, Some(from), com, 50, &context);
                    }
                }
                assert_available(&writer, &fs, &context);
            }
        }
    }
}

/// 寫入與查詢交錯（同一執行緒）：寫入端每寫一筆後的查詢都由索引定位，不因寫入端自己的追加而退回檔頭。
/// 寫入端寫完、尚未記錄寫入結果時暫停：查詢結果仍等於 0.5.2；寫入端完成後查詢恢復由索引定位。
#[test]
fn i272_interleaved_appends_keep_index_usable() {
    let (content, last) = canonical_wal(200_000);
    let fs = FakeWalFs::new();
    fs.seed(&wal_path(), &content);
    let writer = Arc::new(open_writer(&fs, tuning(4096, 512, 4096), u64::MAX));
    let from_seq = i128::from(last) - 5;
    let before = range_paths();
    for round in 0..50 {
        assert!(append(&writer, COMS[round % 4], b"interleaved").ok);
        assert_query(
            &writer,
            &fs,
            Some(from_seq),
            None,
            3,
            &format!("round={round}"),
        );
    }
    let after = range_paths();
    assert_eq!(
        [
            after[0] - before[0],
            after[1] - before[1],
            after[2] - before[2]
        ],
        [50, 0, 0],
        "寫入端自己的追加不得讓索引失效"
    );

    let pause = fs.pause_after_next_write(&wal_path());
    let appender = {
        let writer = writer.clone();
        thread::spawn(move || append(&writer, "COM1", b"paused-write").ok)
    };
    assert!(
        pause.wait_paused(Duration::from_secs(10)),
        "寫入端應在寫完後暫停"
    );
    assert_query(
        &writer,
        &fs,
        Some(from_seq),
        None,
        100,
        "寫入端暫停在寫完之後",
    );
    assert_available(&writer, &fs, "寫入端暫停在寫完之後");
    pause.release();
    assert!(appender.join().unwrap());

    let before = range_paths();
    assert_query(&writer, &fs, Some(from_seq), None, 100, "寫入端完成之後");
    assert_eq!(
        range_paths()[0] - before[0],
        1,
        "寫入端完成後應恢復由索引定位"
    );
}

// ---------------------------------------------------------------------------
// W7 補充：查詢的長度上限只在查詢開始時取得一次；之後的重試、退回掃描、取得索引都不得擴大它。
// ---------------------------------------------------------------------------

/// 查詢途中的暫停點。
#[derive(Clone, Copy, Debug)]
enum Gate {
    /// 取得檔案長度之後。
    AfterLen,
    /// 第 n 次（由 1 起算）讀取檔案內容之前。
    BeforeRead(u64),
}

/// 在另一個執行緒查詢，於 `gate` 暫停時執行 `action` 再放行，回傳查詢結果。查詢必須真的走到該暫停點。
fn query_with_action<T: Send + 'static>(
    fs: &FakeWalFs,
    writer: &Arc<WalWriter>,
    gate: Gate,
    query: impl FnOnce(&WalWriter) -> T + Send + 'static,
    action: impl FnOnce(),
) -> T {
    let pause = match gate {
        Gate::AfterLen => fs.pause_after_next_len(&wal_path()),
        Gate::BeforeRead(nth) => {
            for _ in 1..nth {
                // 已放行的閘門：前面幾次讀取直接通過。
                fs.pause_next_read(&wal_path()).release();
            }
            fs.pause_next_read(&wal_path())
        }
    };
    let reader = {
        let writer = writer.clone();
        thread::spawn(move || query(&writer))
    };
    assert!(
        pause.wait_paused(Duration::from_secs(10)),
        "查詢應到達暫停點 {gate:?}"
    );
    action();
    pause.release();
    reader.join().unwrap()
}

/// 審查 V053-30dad30-1：取得長度之後、使用索引之前，寫入端完成一筆 append（含索引更新）。查詢只能看到開始時的內容。
#[test]
fn i272_w7_length_fixed_when_append_completes_after_length_is_taken() {
    let original = bare_rows(10_000, 1_000);
    for (from_seq, limit) in [
        (Some(10_999i128), 2i128),
        (Some(10_500), 100_000),
        (Some(9_999), 100_000),
        (None, 50),
    ] {
        let fs = FakeWalFs::new();
        fs.seed(&wal_path(), &original);
        let writer = Arc::new(open_writer(&fs, tuning(4096, 512, 64), u64::MAX));
        let actual = query_with_action(
            &fs,
            &writer,
            Gate::AfterLen,
            move |writer| writer.tail_raw_with_meta(from_seq, None, limit).unwrap(),
            || assert_eq!(append(&writer, "COM1", b"after-len").seq, 11_000),
        );
        if from_seq == Some(10_999) {
            assert_eq!(
                (result_seqs(&actual.0), actual.1),
                (Vec::new(), false),
                "查詢開始時沒有 seq 大於 10999 的列"
            );
        }
        let expected = reference::tail_raw_with_meta(Some(&original), from_seq, None, limit);
        assert_same_result(
            &actual,
            &expected,
            &format!("from_seq={from_seq:?} limit={limit}：不得納入查詢開始後追加的列"),
        );
    }

    // 開始時是空檔：列與 available_from_seq 都不得取自之後追加的內容。
    let fs = FakeWalFs::new();
    fs.seed(&wal_path(), b"");
    let writer = Arc::new(open_writer(&fs, tuning(4096, 512, 64), u64::MAX));
    let report = query_with_action(
        &fs,
        &writer,
        Gate::AfterLen,
        |writer| writer.tail_range_report(0, None, 10).unwrap(),
        || assert!(append(&writer, "COM1", b"first-row").ok),
    );
    assert_eq!(
        (
            report.rows.len(),
            report.truncated,
            report.available_from_seq
        ),
        (0, false, None),
        "開始時是空檔"
    );
}

/// 查詢途中輪替（任一暫停點）：查詢仍只讀開始時開啟的那個檔案，看不到輪替後的新檔，也看不到開始後追加的列。
#[test]
fn i272_w7_rotation_midway_keeps_content_at_query_start() {
    let (content, last) = canonical_wal(19_000);
    let open = || {
        let fs = FakeWalFs::new();
        fs.seed(&wal_path(), &content);
        let writer = Arc::new(open_writer(&fs, tuning(1024, 512, 64), 20_000));
        (fs, writer)
    };
    for (from_seq, limit) in [
        (None, 50i128),
        (Some(i128::from(last) - 5), 100),
        (Some(3), 100_000),
    ] {
        let reads = {
            let (fs, writer) = open();
            measure(&fs, || writer.tail_raw_with_meta(from_seq, None, limit))
                .1
                .read_at_calls
        };
        let gates = std::iter::once(Gate::AfterLen).chain((1..=reads).map(Gate::BeforeRead));
        for gate in gates {
            let (fs, writer) = open();
            let actual = query_with_action(
                &fs,
                &writer,
                gate,
                move |writer| writer.tail_raw_with_meta(from_seq, None, limit).unwrap(),
                || {
                    for _ in 0..12 {
                        assert!(append(&writer, "COM2", b"rotate-during-query").ok);
                    }
                    let new_file = fs.contents(&wal_path()).unwrap();
                    assert!(new_file.len() < content.len(), "暫停期間應已輪替");
                },
            );
            let expected = reference::tail_raw_with_meta(Some(&content), from_seq, None, limit);
            assert_same_result(
                &actual,
                &expected,
                &format!("from_seq={from_seq:?} limit={limit} gate={gate:?}：查詢途中輪替"),
            );
        }
    }
}

/// 索引已放棄、退回整檔掃描時，每讀一塊之前寫入端都追加一筆：只能看到開始時的內容。
#[test]
fn i272_w7_full_scan_ignores_rows_appended_midway() {
    let (fs, writer) = seeded_writer_for_w7();
    // 外部追加一列 → 寫入端下一筆 append 前發現長度不符而放棄索引。
    fs.external_append(&wal_path(), b"{\"seq\":1}\n");
    assert!(append(&writer, "COM0", b"drop-index").ok);
    assert!(writer.index_entry_offsets().is_empty(), "索引應已放棄");
    for (from_seq, com) in [(3i128, None), (5, Some("COM1"))] {
        let snapshot = fs.contents(&wal_path()).unwrap();
        let reads = measure(&fs, || {
            writer.tail_raw_with_meta(Some(from_seq), com, 100_000)
        })
        .1
        .read_at_calls;
        assert!(reads > 10, "整檔掃描應分多塊讀：{reads}");
        let pauses: Vec<_> = (0..reads)
            .map(|_| fs.pause_next_read(&wal_path()))
            .collect();
        let reader = {
            let writer = writer.clone();
            thread::spawn(move || {
                writer
                    .tail_raw_with_meta(Some(from_seq), com, 100_000)
                    .unwrap()
            })
        };
        for pause in &pauses {
            assert!(
                pause.wait_paused(Duration::from_secs(10)),
                "掃描應在每塊之前暫停"
            );
            assert!(append(&writer, "COM1", b"appended-during-scan").ok);
            pause.release();
        }
        let actual = reader.join().unwrap();
        let expected = reference::tail_raw_with_meta(Some(&snapshot), Some(from_seq), com, 100_000);
        assert_same_result(&actual, &expected, "整檔掃描途中持續 append");
    }
}

// ---------------------------------------------------------------------------
// W8、W9：外部動作 × 時點（索引剛建好、正在 append、正在查詢）。結果一律與 0.5.2 相同。
// ---------------------------------------------------------------------------

const ANCHOR_ROWS: u64 = 40;
/// W9 被改寫的索引項所在列（seq 10025）。
const INDEXED_ROW: usize = 25;

/// 40 列寫入端格式的內容（seq 10000 起）；每列都是索引項，整份內容一次讀完。
fn anchored_writer() -> (Arc<FakeWalFs>, Arc<WalWriter>) {
    anchored_writer_with_block(65_536)
}

fn anchored_writer_with_block(block: usize) -> (Arc<FakeWalFs>, Arc<WalWriter>) {
    let mut content = Vec::new();
    for index in 0..ANCHOR_ROWS {
        content.extend_from_slice(&canonical_line(
            10_000 + index,
            COMS[(index % 4) as usize],
            "RX",
            b"anchored-row",
            PyDict::new(),
        ));
        content.push(b'\n');
    }
    let fs = FakeWalFs::new();
    fs.seed(&wal_path(), &content);
    let writer = Arc::new(open_writer(&fs, tuning(block, 1, 4096), u64::MAX));
    assert_eq!(writer.index_stats().0 as u64, ANCHOR_ROWS);
    (fs, writer)
}

/// 等長改掉第 `row` 列 `wall_ts` 的年份（該列最後 64 bytes 之內，seq 不變）。
fn change_row_time(content: &mut [u8], row: usize) {
    const KEY: &[u8] = b"\"wall_ts\":\"20";
    let (start, end) = row_spans(content)[row];
    let at = content[start..end]
        .windows(KEY.len())
        .rposition(|window| window == KEY)
        .expect("寫入端格式的列必有 wall_ts");
    let year = start + at + KEY.len();
    content[year..year + 2].copy_from_slice(b"99");
}

fn assert_all_queries(writer: &WalWriter, fs: &FakeWalFs, context: &str) {
    for from_seq in [
        Some(10_000 + INDEXED_ROW as i128),
        Some(0),
        Some(10_000),
        Some(10_010),
        Some(10_030),
        Some(10_039),
        Some(10_042),
        Some(99_998),
        None,
    ] {
        for (com, limit) in [(None, 2i128), (None, 1_000), (Some("COM1"), 5)] {
            assert_query(writer, fs, from_seq, com, limit, context);
        }
    }
    assert_available(writer, fs, context);
}

/// 對一種外部動作逐一檢查三個時點，每個時點之後再 append 一筆並重查。
/// `same_file`：動作直接改動查詢已開啟的檔案；否則（刪除、改名、替換）進行中的查詢必須仍讀到原檔。
fn check_external_action(name: &str, same_file: bool, action: impl Fn(&FakeWalFs)) {
    let requery = |fs: &Arc<FakeWalFs>, writer: &Arc<WalWriter>, context: &str| {
        assert_all_queries(writer, fs, context);
        let _ = append(writer, "COM3", b"after-action");
        assert_all_queries(writer, fs, &format!("{context}，之後再 append"));
    };

    let (fs, writer) = anchored_writer();
    action(&fs);
    requery(&fs, &writer, &format!("{name}：索引剛建好"));

    let (fs, writer) = anchored_writer();
    assert!(append(&writer, "COM0", b"before-action").ok);
    let pause = fs.pause_after_next_write(&wal_path());
    let appender = {
        let writer = writer.clone();
        thread::spawn(move || append(&writer, "COM1", b"in-flight").ok)
    };
    assert!(
        pause.wait_paused(Duration::from_secs(10)),
        "寫入端應在寫完、更新索引之前暫停"
    );
    action(&fs);
    pause.release();
    assert!(appender.join().unwrap());
    requery(&fs, &writer, &format!("{name}：正在 append"));

    for (from_seq, limit) in [(10_000 + INDEXED_ROW as i128, 1_000i128), (10_030, 2)] {
        let reads = {
            let (fs, writer) = anchored_writer();
            measure(&fs, || {
                writer.tail_raw_with_meta(Some(from_seq), None, limit)
            })
            .1
            .read_at_calls
        };
        let gates = std::iter::once(Gate::AfterLen).chain((1..=reads).map(Gate::BeforeRead));
        for gate in gates {
            let context = format!("{name}：正在查詢 from_seq={from_seq} limit={limit} {gate:?}");
            let (fs, writer) = anchored_writer();
            let before = fs.contents(&wal_path()).unwrap();
            let actual = query_with_action(
                &fs,
                &writer,
                gate,
                move |writer| {
                    writer
                        .tail_raw_with_meta(Some(from_seq), None, limit)
                        .unwrap()
                },
                || action(&fs),
            );
            let expected =
                reference::tail_raw_with_meta(Some(&before), Some(from_seq), None, limit);
            let after = fs.contents(&wal_path()).unwrap_or_default();
            let after = &after[..after.len().min(before.len())];
            let changed = reference::tail_raw_with_meta(Some(after), Some(from_seq), None, limit);
            // 同一檔案被改動：結果必須完全是改動前或改動後（以開始時的長度為界）的內容，不得混用。
            let is_changed =
                same_file && rows_json(&actual.0) == rows_json(&changed.0) && actual.1 == changed.1;
            if !is_changed {
                assert_same_result(&actual, &expected, &context);
            }
            requery(&fs, &writer, &context);
        }
    }
}

#[test]
fn i272_w8_external_delete_matches_052() {
    check_external_action("刪除", false, |fs| fs.external_unlink(&wal_path()));
}

#[test]
fn i272_w8_external_rename_matches_052() {
    check_external_action("改名", false, |fs| {
        WalFs::rename_noreplace_or_suffix(fs, &wal_path(), &Path::new(WAL_DIR).join("moved"))
            .unwrap();
    });
}

/// 替換成等長的另一個檔案，第一列、索引指到的列與尾端都相同，只有第 2 列的 seq 不同：只有檔案身分能分辨。
#[test]
fn i272_w8_external_replace_matches_052() {
    check_external_action("整檔替換", false, |fs| {
        let (content, _) = bump_row_seq(&fs.contents(&wal_path()).unwrap(), 1);
        fs.external_replace(&wal_path(), &content);
    });
}

#[test]
fn i272_w8_external_truncate_matches_052() {
    for cut_row in [0usize, 1, 30] {
        for extra in [0usize, 9] {
            check_external_action(
                &format!("截斷到第 {cut_row} 列 +{extra}"),
                true,
                move |fs| {
                    let content = fs.contents(&wal_path()).unwrap();
                    fs.external_truncate(&wal_path(), row_spans(&content)[cut_row].0 + extra);
                },
            );
        }
    }
}

/// 最新模式由檔尾往前讀，途中被外部截斷：結果必須是截斷前或截斷後的連續內容，不得把已讀的後段接上截斷點之前的列。
#[test]
fn i272_w8_external_truncate_during_latest_query_matches_052() {
    const BLOCK: usize = 512;
    for limit in [30i128, 1_000] {
        let (fs, writer) = anchored_writer_with_block(BLOCK);
        let reads = measure(&fs, || writer.tail_raw_with_meta(None, None, limit))
            .1
            .read_at_calls;
        assert!(reads > 4, "塊大小必須讓查詢分多次讀取：{reads}");
        for cut_row in [0usize, 1, 7, 30] {
            for extra in [0usize, 9, 150] {
                for gate in std::iter::once(Gate::AfterLen).chain((1..=reads).map(Gate::BeforeRead))
                {
                    let context = format!("limit={limit} 截斷到第 {cut_row} 列 +{extra} {gate:?}");
                    let (fs, writer) = anchored_writer_with_block(BLOCK);
                    let before = fs.contents(&wal_path()).unwrap();
                    let cut = row_spans(&before)[cut_row].0 + extra;
                    let actual = query_with_action(
                        &fs,
                        &writer,
                        gate,
                        move |writer| writer.tail_raw_with_meta(None, None, limit).unwrap(),
                        || fs.external_truncate(&wal_path(), cut),
                    );
                    let old = reference::tail_raw_with_meta(Some(&before), None, None, limit);
                    let new =
                        reference::tail_raw_with_meta(Some(&before[..cut]), None, None, limit);
                    let is_new = rows_json(&actual.0) == rows_json(&new.0) && actual.1 == new.1;
                    if !is_new {
                        assert_same_result(&actual, &old, &context);
                    }
                }
            }
        }
    }
}

/// 截斷後又長回。長回的內容在索引位置之前多出一列 seq 99999，跳過它就會漏列：
/// - 比原本更長，只有第一列不同（尾端錨點位置的內容、索引指到的列都相同）；
/// - 比原本更長，第一列與索引指到的列相同，記錄長度之前的尾端不同；
/// - 恰好等長，尾端不同。查詢察覺後寫入端再追加一筆，不得重新採用原索引。
#[test]
fn i272_w8_external_truncate_and_regrow_matches_052() {
    let mut longer = canonical_line(20_000, "COM1", "RX", b"regrown", PyDict::new());
    longer.push(b'\n');
    for (name, bumped_row, tail_changed, extra) in [
        ("更長且第一列不同", 0usize, false, &longer[..]),
        ("更長且尾端不同", 1, true, &longer[..]),
        ("等長且尾端不同", 1, true, &b""[..]),
    ] {
        check_external_action(&format!("截斷後長回（{name}）"), true, |fs| {
            let (mut content, _) = bump_row_seq(&fs.contents(&wal_path()).unwrap(), bumped_row);
            // 索引位置之後也改一列：混用改動前後的內容時，結果不會剛好等於其中一份。
            let rows = row_spans(&content).len();
            change_row_time(&mut content, rows - 2);
            if tail_changed {
                change_row_time(&mut content, rows - 1);
            }
            content.extend_from_slice(extra);
            rewrite_same_inode(fs, &content);
        });
    }
}

/// W9：索引指到的列被等長改掉（seq 不同、無法解析、不再是列首），而且它之前有一列的 seq 被改成 99999。
/// 檔案身分、長度、第一列與尾端都不變，只有索引指到的列能察覺；察覺後放棄索引，其他查詢也必須與 0.5.2 相同。
#[test]
fn i272_w9_rewritten_indexed_row_matches_052() {
    for case in ["seq 不同", "無法解析", "不是列首"] {
        check_external_action(&format!("索引指到的列{case}"), true, |fs| {
            let (mut content, _) = bump_row_seq(&fs.contents(&wal_path()).unwrap(), 5);
            let (start, end) = row_spans(&content)[INDEXED_ROW];
            match case {
                "seq 不同" => {
                    let digits = seq_digits(&content[start..end]).unwrap();
                    content[start + digits.end - 1] = b'9';
                }
                "無法解析" => content[start] = b'x',
                _ => content[start - 1] = b' ',
            }
            let rows = row_spans(&content).len();
            change_row_time(&mut content, rows - 2);
            rewrite_same_inode(fs, &content);
        });
    }
}

// ---------------------------------------------------------------------------
// 非 RX 寫入路徑：每筆 append 的檔案系統操作次數與 0.5.2 相同（X9／W10）。
// ---------------------------------------------------------------------------

type OpCounts = Arc<Mutex<BTreeMap<&'static str, u64>>>;

fn count_op(ops: &OpCounts, name: &'static str) {
    *ops.lock().unwrap().entry(name).or_default() += 1;
}

/// 逐一計數 [`WalFs`] 與常駐寫入 handle 操作的檔案系統。
struct CountingFs {
    inner: Arc<FakeWalFs>,
    ops: OpCounts,
}

struct CountingFile {
    inner: Box<dyn WalFile>,
    ops: OpCounts,
}

impl WalFile for CountingFile {
    fn write_all_flush(&mut self, bytes: &[u8]) -> Result<(), WalWriteError> {
        count_op(&self.ops, "handle.write_all_flush");
        self.inner.write_all_flush(bytes)
    }
    fn sync(&mut self) -> PalResult<()> {
        count_op(&self.ops, "handle.sync");
        self.inner.sync()
    }
    fn identity(&self) -> PalResult<FileIdentity> {
        count_op(&self.ops, "handle.identity");
        self.inner.identity()
    }
    fn unlinked(&self) -> PalResult<bool> {
        count_op(&self.ops, "handle.unlinked");
        self.inner.unlinked()
    }
    fn close(self: Box<Self>) -> PalResult<()> {
        count_op(&self.ops, "handle.close");
        self.inner.close()
    }
}

impl WalFs for CountingFs {
    fn open_append(&self, path: &Path) -> PalResult<Box<dyn WalFile>> {
        count_op(&self.ops, "open_append");
        Ok(Box::new(CountingFile {
            inner: self.inner.open_append(path)?,
            ops: self.ops.clone(),
        }))
    }
    fn path_identity(&self, path: &Path) -> PalResult<Option<FileIdentity>> {
        count_op(&self.ops, "path_identity");
        self.inner.path_identity(path)
    }
    fn size(&self, path: &Path) -> PalResult<Option<u64>> {
        count_op(&self.ops, "size");
        self.inner.size(path)
    }
    fn tail_needs_termination(&self, path: &Path) -> PalResult<bool> {
        count_op(&self.ops, "tail_needs_termination");
        WalFs::tail_needs_termination(&*self.inner, path)
    }
    fn read_all(&self, path: &Path) -> PalResult<Option<Vec<u8>>> {
        count_op(&self.ops, "read_all");
        self.inner.read_all(path)
    }
    fn open_read(&self, path: &Path) -> PalResult<Option<Box<dyn WalReadFile>>> {
        count_op(&self.ops, "open_read");
        self.inner.open_read(path)
    }
    fn rename_noreplace_or_suffix(&self, from: &Path, to: &Path) -> PalResult<PathBuf> {
        count_op(&self.ops, "rename");
        self.inner.rename_noreplace_or_suffix(from, to)
    }
    fn sync_dir(&self, dir: &Path) -> PalResult<()> {
        count_op(&self.ops, "sync_dir");
        self.inner.sync_dir(dir)
    }
    fn ensure_dir(&self, dir: &Path) -> PalResult<()> {
        count_op(&self.ops, "ensure_dir");
        self.inner.ensure_dir(dir)
    }
    fn dir_writable(&self, dir: &Path) -> bool {
        count_op(&self.ops, "dir_writable");
        self.inner.dir_writable(dir)
    }
}

/// 期望值由同一套計數在 v0.5.2 的 `WalWriter` 上實測取得；X8 的 RX 次數另由 C6 測試驗證。
#[test]
fn i272_append_file_ops_match_052() {
    let ops = OpCounts::default();
    let clock = FakeClock::at(1_000_000_000, 1_766_534_400_000_000);
    let writer = WalWriter::open(
        WalConfig {
            dir: PathBuf::from(WAL_DIR),
            rotate_bytes: u64::MAX,
        },
        Arc::new(CountingFs {
            inner: FakeWalFs::new(),
            ops: ops.clone(),
        }),
        clock.clone(),
    );
    for (name, appends, step_ms, expected) in [
        (
            "第一筆（開檔）",
            1u64,
            0u64,
            &[
                ("dir_writable", 3u64),
                ("handle.identity", 2),
                ("handle.write_all_flush", 2),
                ("open_append", 2),
                ("path_identity", 2),
                ("size", 5),
            ][..],
        ),
        (
            "穩態",
            10,
            0,
            &[
                ("dir_writable", 30),
                ("handle.write_all_flush", 20),
                ("path_identity", 20),
                ("size", 30),
            ][..],
        ),
        (
            "每筆都到檔案身分檢查時間",
            10,
            60,
            &[
                ("dir_writable", 30),
                ("handle.identity", 20),
                ("handle.unlinked", 20),
                ("handle.write_all_flush", 20),
                ("path_identity", 40),
                ("size", 30),
            ][..],
        ),
    ] {
        ops.lock().unwrap().clear();
        for _ in 0..appends {
            clock.advance(Duration::from_millis(step_ms));
            assert!(writer.append(WalAppendReq { com: "COM0", dir: "TX", source: "agent",
                payload: b"x", cmd_id: None, loss_flag: false, meta: None }).ok);
        }
        let actual: Vec<_> = ops.lock().unwrap().iter().map(|(k, v)| (*k, *v)).collect();
        assert_eq!(actual, expected, "{name}：{appends} 筆 append 的操作次數");
    }
}

/// 覆蓋 `wal/read.rs` 的慢速解析退回分支、科學記號指數正負號、啟動掃描讀取錯誤與索引失聯／失效邊界。
#[test]
fn i272_read_fallback_and_error_edges() {
    use super::read::{startup_scan, WalIndex};

    // 1. 科學記號帶正負號、fallback 路徑上的超大整數／負大整數／非整數／缺 seq／非 ASCII 空白行
    let deep = format!(
        "{{\"seq\":18446744073709551616,\"n\":1e+3,\"m\":1e-2,\"d\":{}}}\n",
        "[".repeat(70) + &"]".repeat(70)
    );
    let deep_big_i128 = format!(
        "{{\"seq\":170141183460469231731687303715884105727,\"d\":{}}}\n",
        "[".repeat(70) + &"]".repeat(70)
    );
    let deep_neg_big = format!(
        "{{\"seq\":-999999999999999999999999999999999999999999,\"d\":{}}}\n",
        "[".repeat(70) + &"]".repeat(70)
    );
    let deep_missing_seq = format!("{{\"d\":{}}}\n", "[".repeat(70) + &"]".repeat(70));
    let nbsp_only = "\u{00a0}\n";
    let fast_exp = "{\"seq\":5,\"com\":\"COM0\",\"a\":1e+2,\"b\":2E-3}\n";
    let mut raw = Vec::new();
    raw.extend_from_slice(nbsp_only.as_bytes());
    raw.extend_from_slice(deep_missing_seq.as_bytes());
    raw.extend_from_slice(deep_neg_big.as_bytes());
    raw.extend_from_slice(fast_exp.as_bytes());
    raw.extend_from_slice(deep_big_i128.as_bytes());
    raw.extend_from_slice(deep.as_bytes());

    let fs = FakeWalFs::new();
    fs.seed(&wal_path(), &raw);
    let mut idx = WalIndex::new(64, 8);
    let scan = startup_scan(&*fs, &wal_path(), 32, &mut idx)
        .expect("啟動掃描成功")
        .expect("檔案存在");
    assert!(scan.overflow, "超出 u64 的大整數 seq 須標記 overflow");
    assert_eq!(scan.max_seq, u64::MAX);
    assert!(scan.first_nonempty_seen);

    // 2. 先建立有效索引（tracked_end 與 hint(1) 皆為 Some），再分別驗證 sync_open(None) 失聯與 note_written_row 失效。
    let prime_valid = |idx: &mut WalIndex| {
        let row1 = b"{\"seq\":1}\n";
        idx.reset_fresh(FileIdentity(7, 9));
        idx.add_written(row1);
        idx.note_written_row(1, row1);
        assert_eq!(idx.tracked_end(), Some(row1.len() as u64), "前置：索引須處於有效狀態");
        assert!(idx.hint(1).is_some(), "前置：索引須對 from=1 產出提示");
    };

    prime_valid(&mut idx);
    idx.sync_open(None, Some(0));
    assert_eq!(idx.tracked_end(), None, "sync_open(None) 須 detach 索引");
    assert!(idx.hint(1).is_none(), "detach 後原 hint(1) 須消失");
    idx.observe_row(0, 2, b"{\"seq\":2}", true);
    assert_eq!(idx.tracked_end(), None, "detach 後 observe_row 不得恢復索引");
    assert!(idx.hint(2).is_none(), "detach 後 observe_row 不得產出新提示");

    prime_valid(&mut idx);
    idx.note_written_row(2, b"{\"seq\":2,\"pad\":\"1234567890\"}\n");
    assert_eq!(idx.tracked_end(), None, "end 小於列長時 note_written_row 須使索引失效");
    assert!(idx.hint(1).is_none(), "索引失效後原 hint(1) 須消失");

    // 3. startup_scan 先讀到第一列（使索引建立有效狀態與 hint(1)），第二塊發生 I/O 錯誤 → 回傳 Err 並 detach 索引
    struct FailReadHandle;
    impl WalReadFile for FailReadHandle {
        fn len(&self) -> PalResult<u64> {
            Ok(64)
        }
        fn identity(&self) -> PalResult<FileIdentity> {
            Ok(FileIdentity(1, 1))
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> PalResult<usize> {
            let row1 = b"{\"seq\":1}\n";
            if offset == 0 {
                let n = row1.len().min(buf.len());
                buf[..n].copy_from_slice(&row1[..n]);
                return Ok(n);
            }
            Err(PalError::io(5, "[Errno 5] read_at failed"))
        }
    }
    struct FailReadFs {
        inner: Arc<FakeWalFs>,
    }
    impl WalFs for FailReadFs {
        fn open_append(&self, path: &Path) -> PalResult<Box<dyn WalFile>> {
            self.inner.open_append(path)
        }
        fn path_identity(&self, path: &Path) -> PalResult<Option<FileIdentity>> {
            self.inner.path_identity(path)
        }
        fn size(&self, path: &Path) -> PalResult<Option<u64>> {
            self.inner.size(path)
        }
        fn tail_needs_termination(&self, path: &Path) -> PalResult<bool> {
            Ok(self.inner.tail_needs_termination(path))
        }
        fn read_all(&self, path: &Path) -> PalResult<Option<Vec<u8>>> {
            self.inner.read_all(path)
        }
        fn open_read(&self, _path: &Path) -> PalResult<Option<Box<dyn WalReadFile>>> {
            Ok(Some(Box::new(FailReadHandle)))
        }
        fn rename_noreplace_or_suffix(&self, from: &Path, base_to: &Path) -> PalResult<PathBuf> {
            self.inner.rename_noreplace_or_suffix(from, base_to)
        }
        fn sync_dir(&self, dir: &Path) -> PalResult<()> {
            self.inner.sync_dir(dir)
        }
        fn ensure_dir(&self, dir: &Path) -> PalResult<()> {
            self.inner.ensure_dir(dir)
        }
        fn dir_writable(&self, dir: &Path) -> bool {
            self.inner.dir_writable(dir)
        }
    }
    let fail_fs = FailReadFs {
        inner: FakeWalFs::new(),
    };
    let err = match startup_scan(&fail_fs, &wal_path(), 32, &mut idx) {
        Err(err) => err,
        Ok(_) => panic!("read_at 失敗須中止啟動掃描"),
    };
    assert!(err.py_message.contains("read_at failed"), "{}", err.py_message);
    assert_eq!(idx.tracked_end(), None, "掃描中途失敗後索引須處於 detach 狀態");
    assert!(idx.hint(1).is_none(), "掃描中途失敗後已觀察到的 hint(1) 須清除");
}

/// F7(a)(b)（FR-io-07）：取第一個 seq 遇到 I/O 錯誤時不得偽裝成 `available_from_seq = None`；空檔仍回 `None`。
#[test]
fn f7_tail_range_report_does_not_mask_first_seq_io_error_as_none() {
    use sw_pal::PalErrorKind;

    let fs = FakeWalFs::new();
    let writer = open_writer(&fs, tuning(4096, 64, 16), u64::MAX);
    let mut content = Vec::new();
    for seq in 100..=105 {
        content.extend_from_slice(&canonical_line(seq, "COM0", "RX", b"a", PyDict::new()));
        content.push(b'\n');
    }
    fs.external_replace(&wal_path(), &content);

    // 放行第 1 次 read_at（掃描資料），在第 2 次 read_at（若另讀首列）注入 I/O 錯誤。
    fs.fail_read_at_after(
        &wal_path(),
        1,
        PalError::plain(PalErrorKind::Io, "injected first-seq read io error"),
    );
    match writer.tail_range_report(0, Some("COM0"), 1) {
        Ok(report) => {
            assert_eq!(
                report.available_from_seq,
                Some(100),
                "有記錄時不可因取首列 I/O 錯誤而偽裝成 None：{:?}",
                report.available_from_seq
            );
        }
        Err(err) => {
            assert_eq!(err.kind, PalErrorKind::Io);
        }
    }

    // 索引路徑：放行第 1 次 read_at（索引位移讀資料），第 2 次 read_at（讀首列驗證）注入 I/O 錯誤 → 必須傳回 Err。
    let fs2 = FakeWalFs::new();
    let writer2 = open_writer(&fs2, tuning(4096, 1, 64), u64::MAX);
    for _ in 0..8 {
        assert!(append(&writer2, "COM0", b"payload").ok);
    }
    fs2.fail_read_at_after(
        &wal_path(),
        1,
        PalError::plain(PalErrorKind::Io, "injected indexed first-row io error"),
    );
    let err = match writer2.tail_range_report(6, Some("COM0"), 1) {
        Ok(report) => panic!(
            "索引驗證首列遇到 I/O 錯誤必須回傳 Err，卻拿到 available_from_seq={:?}",
            report.available_from_seq
        ),
        Err(err) => err,
    };
    assert_eq!(err.kind, PalErrorKind::Io);

    // F7(b)：空檔仍合法回 Ok(available_from_seq = None)。
    fs.external_replace(&wal_path(), b"");
    let empty = writer.tail_range_report(0, None, 10).unwrap();
    assert!(empty.rows.is_empty());
    assert!(!empty.truncated);
    assert_eq!(empty.available_from_seq, None);

    // 直接驗證 read::available_with：遇到 I/O 錯誤（有／無首列錨點）皆傳回 Err，空檔回 Ok(None)。
    let line = canonical_line(100, "COM0", "RX", b"a", PyDict::new());
    let mut with_nl = line.clone();
    with_nl.push(b'\n');
    let fs3 = FakeWalFs::new();
    fs3.external_replace(&wal_path(), &with_nl);
    let file = fs3.open_read(&wal_path()).unwrap().unwrap();
    let len = file.len().unwrap();
    let anchor = super::read::FirstAnchor {
        seq: 100,
        len,
        hash: 0,
    };
    fs3.fail_read_at_after(
        &wal_path(),
        0,
        PalError::plain(PalErrorKind::Io, "available_with anchor io error"),
    );
    let err = super::read::available_with(&*file, len, Some(anchor), 4096)
        .expect_err("帶錨點時 I/O 錯誤必須傳回 Err");
    assert_eq!(err.kind, PalErrorKind::Io);
    fs3.fail_read_at_after(
        &wal_path(),
        0,
        PalError::plain(PalErrorKind::Io, "available_with scan io error"),
    );
    let err = super::read::available_with(&*file, len, None, 4096)
        .expect_err("無錨點掃描時 I/O 錯誤必須傳回 Err");
    assert_eq!(err.kind, PalErrorKind::Io);
    fs3.external_replace(&wal_path(), b"");
    let empty_file = fs3.open_read(&wal_path()).unwrap().unwrap();
    assert_eq!(
        super::read::available_with(&*empty_file, 0, None, 4096).unwrap(),
        None
    );
}

/// F6（FR-io-06）：第一列超過 64 KiB 時，錨點仍只存長度、seq 與摘要並分塊驗證，檔尾 `limit=1` 查詢必須用到稀疏索引。
#[test]
fn f6_long_first_row_uses_sparse_index_for_tail_query() {
    let block = 65_536usize;
    let fs = FakeWalFs::new();
    let writer = open_writer(&fs, tuning(block, 4096, 4096), u64::MAX);

    // 首列 payload 60 KiB → base64 約 80 KiB，整列必大於 64 KiB。
    let big_payload = vec![b'A'; 60 * 1024];
    let first_res = append(&writer, "COM0", &big_payload);
    assert!(first_res.ok);
    assert_eq!(first_res.seq, 1);
    let first_row_len = fs.contents(&wal_path()).unwrap().len() as u64;
    assert!(
        first_row_len > 64 * 1024,
        "首列須超過 64 KiB，實際 {first_row_len}"
    );

    // 後面接大量正常短列，使檔案超過 1.5 MiB。
    let mut last_seq = first_res.seq;
    while fs.contents(&wal_path()).unwrap().len() < 1_500_000 {
        let res = append(&writer, "COM0", b"short-tail-payload-0123456789");
        assert!(res.ok);
        last_seq = res.seq;
    }
    let content = fs.contents(&wal_path()).unwrap();
    let file_len = content.len() as u64;
    // 索引命中時只讀：檔尾一小段＋首列驗證＋索引項驗證＋尾端 64B，遠小於整檔。
    let read_bound = first_row_len + 2 * (block as u64);
    assert!(read_bound * 4 < file_len, "檔案須遠大於首列驗證＋兩塊");

    // 1. 寫入端即時建立的索引：檔尾 limit=1 必須走索引。
    super::read::RANGE_PATHS.with(|p| p.set([0; 3]));
    let (report, stats) = measure(&fs, || {
        writer
            .tail_range_report(i128::from(last_seq - 1), None, 1)
            .unwrap()
    });
    let paths = super::read::RANGE_PATHS.with(|p| p.get());
    eprintln!(
        "F6_METRIC first_row_len={first_row_len} file_len={file_len} read_bytes={} max_request={} paths={paths:?}",
        stats.bytes, stats.max_request
    );
    assert_eq!(report.rows.len(), 1);
    assert_eq!(report.rows[0].get("seq"), Some(&PyValue::Int(PyInt::Small(i128::from(last_seq)))));
    assert!(!report.truncated);
    assert_eq!(report.available_from_seq, Some(1));
    assert_eq!(stats.read_all_calls, 0);
    assert!(
        stats.bytes <= read_bound,
        "首列 {first_row_len} B、整檔 {file_len} B：檔尾 limit=1 讀了 {} B（上限 {read_bound} B），未採用索引（paths={paths:?}）",
        stats.bytes
    );
    assert!(
        stats.max_request <= block as u64,
        "驗證超長首列應分塊讀取（max_request={} > block={block}）",
        stats.max_request
    );
    assert_eq!(paths, [1, 0, 0], "應走索引定位成功路徑：{paths:?}");

    // 2. 重啟後（startup_scan 重建索引）同樣必須走索引。
    let fs2 = FakeWalFs::new();
    fs2.seed(&wal_path(), &content);
    let writer2 = open_writer(&fs2, tuning(block, 4096, 4096), u64::MAX);
    super::read::RANGE_PATHS.with(|p| p.set([0; 3]));
    let (report2, stats2) = measure(&fs2, || {
        writer2
            .tail_range_report(i128::from(last_seq - 1), None, 1)
            .unwrap()
    });
    let paths2 = super::read::RANGE_PATHS.with(|p| p.get());
    assert_eq!(report2.rows.len(), 1);
    assert_eq!(report2.available_from_seq, Some(1));
    assert!(
        stats2.bytes <= read_bound,
        "重啟後檔尾 limit=1 讀了 {} B（上限 {read_bound} B），paths={paths2:?}",
        stats2.bytes
    );
    assert!(stats2.max_request <= block as u64);
    assert_eq!(paths2, [1, 0, 0], "重啟後也應走索引定位：{paths2:?}");

    // 3. 同一 inode 外部改寫超長首列超過 64 KiB 之後的位元組：分塊雜湊驗證必須察覺並退回整檔掃描，結果與 0.5.2 相同。
    let mut mutated = content.clone();
    mutated[70_000] = if mutated[70_000] == b'Q' { b'R' } else { b'Q' };
    fs2.external_truncate(&wal_path(), 0);
    fs2.external_append(&wal_path(), &mutated);
    super::read::RANGE_PATHS.with(|p| p.set([0; 3]));
    let (report3, _) = measure(&fs2, || {
        writer2
            .tail_range_report(i128::from(last_seq - 1), None, 1)
            .unwrap()
    });
    let paths3 = super::read::RANGE_PATHS.with(|p| p.get());
    assert_eq!(paths3, [0, 1, 0], "同一 inode 首列第 70,000 位元組被改寫須由首列雜湊察覺並退回：{paths3:?}");
    let (ref_rows, ref_trunc) =
        reference::tail_raw_with_meta(Some(&mutated), Some(i128::from(last_seq - 1)), None, 1);
    assert_eq!(report3.rows, ref_rows);
    assert_eq!(report3.truncated, ref_trunc);
    assert_eq!(
        report3.available_from_seq,
        reference::available_from_seq(Some(&mutated))
    );
}

/// F5 補充：串流分類器在 1-byte／3-byte 切塊下，對跳脫鍵、代理對、非法 UTF-8、Unicode 空白、NaN／Infinity 與深層巢狀
/// 與 0.5.2 `slow_line` 完全一致。
#[test]
fn f5_stream_classifier_matches_slow_line_on_tricky_inputs() {
    use super::read::{py_int_as_i128, slow_line, SeqTok, SlowLine, StreamClass, StreamLineClassifier};

    let deep_ok = format!(
        "{{\"seq\":7,\"a\":{}{}}}",
        "[".repeat(2899),
        "]".repeat(2899)
    );
    let deep_over = format!(
        "{{\"seq\":7,\"a\":{}{}}}",
        "[".repeat(2900),
        "]".repeat(2900)
    );
    let big_pos = format!("{{\"seq\":{}}}", "9".repeat(60));
    let big_neg = format!("{{\"seq\":-{}}}", "9".repeat(60));
    let big_float = format!("{{\"seq\":{}.0}}", "9".repeat(60));
    let cases: Vec<Vec<u8>> = vec![
        b"  \t\r  ".to_vec(),
        "\u{00a0}\u{3000}".as_bytes().to_vec(),
        "\u{00a0}{\"\\u0073eq\":42,\"\\u0063om\":\"\\u0043OM0\"}\u{3000}".as_bytes().to_vec(),
        b"{\"seq\":1,\"seq\":\"not-int\",\"com\":\"COM0\"}".to_vec(),
        b"{\"seq\":1,\"com\":\"COM0\",\"com\":\"COM1\"}".to_vec(),
        b"{\"seq\":-0,\"com\":\"COM0\"}".to_vec(),
        b"{\"seq\":NaN,\"x\":-Infinity,\"y\":Infinity}".to_vec(),
        b"{\"seq\":1,\"com\":\"a\\uD83D\\uDE00b\"}".to_vec(),
        b"{\"seq\":1,\"com\":\"a\\uD800b\"}".to_vec(),
        b"{\"seq\":1,\"com\":\"a\xffb\"}".to_vec(),
        b"{\"seq\":1,\"bad\":1.}".to_vec(),
        b"{\"seq\":1,\"bad\":1e}".to_vec(),
        b"{\"seq\":1,\"bad\":01}".to_vec(),
        b"{\"seq\":1} trailing".to_vec(),
        b"[1,2,3]".to_vec(),
        b"\xff{\"seq\":1}".to_vec(),
        deep_ok.into_bytes(),
        deep_over.into_bytes(),
        big_pos.into_bytes(),
        big_neg.into_bytes(),
        big_float.into_bytes(),
    ];
    for raw in &cases {
        for com in [None, Some("COM0"), Some("a😀b"), Some("a\u{fffd}b")] {
            for chunk_len in [1usize, 3, raw.len().max(1)] {
                let mut cls = StreamLineClassifier::new(com);
                for ch in raw.chunks(chunk_len) {
                    cls.feed(ch);
                }
                let got = cls.finish();
                let want = match slow_line(raw) {
                    SlowLine::Empty => StreamClass::Empty,
                    SlowLine::NotDict => StreamClass::NotDict,
                    SlowLine::Dict(row) => {
                        let seq = match row.get("seq") {
                            None => SeqTok::Missing,
                            Some(PyValue::Int(PyInt::Small(v))) => SeqTok::Small(*v),
                            Some(PyValue::Int(PyInt::Big(s))) if s.starts_with('-') => SeqTok::BigNeg,
                            Some(PyValue::Int(PyInt::Big(_))) => SeqTok::BigPos,
                            Some(other) => {
                                assert!(py_int_as_i128(other).is_none());
                                SeqTok::NotInt
                            }
                        };
                        let com_matches = match com {
                            None => true,
                            Some(w) => row.get("com").and_then(PyValue::as_str) == Some(w),
                        };
                        StreamClass::Dict { seq, com_matches }
                    }
                };
                assert_eq!(
                    got, want,
                    "raw={:?} com={com:?} chunk={chunk_len}",
                    String::from_utf8_lossy(raw)
                );
            }
        }
    }
}
