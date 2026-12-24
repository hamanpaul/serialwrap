//! 0.5.2 的整檔讀取實作，原樣保留作為等價測試的參考版本（issue 272，rulings v053「WAL 讀取」）。
//!
//! 只在 `cfg(test)` 編譯。這裡的函式不得隨產品碼修改：等價測試以它為準，逐位元組比較新讀法的輸出。
//! 來源：0.5.2 `crates/sw-core/src/wal.rs` 的 `tail_raw_with_meta`、`available_from_seq`、
//! `for_each_wal_row`、`py_int_as_i128`、`py_int_exceeds_u64`、`scan_seq_bounds`（`fs.read_all` 改由呼叫端傳入整檔內容）。

use std::collections::VecDeque;

use sw_proto::pycompat::{decode_utf8_replace, py_strip};
use sw_proto::pyjson::{loads, PyDict, PyInt, PyValue};

/// 0.5.2 `WalWriter::tail_raw_with_meta`：`bytes` 為 `None` 表示路徑不存在。
pub(crate) fn tail_raw_with_meta(
    bytes: Option<&[u8]>,
    from_seq: Option<i128>,
    com: Option<&str>,
    limit: i128,
) -> (Vec<PyDict>, bool) {
    let Some(bytes) = bytes else {
        return (Vec::new(), false);
    };
    let limit = usize::try_from(limit.max(0)).unwrap_or(usize::MAX);
    let latest = from_seq.is_none();
    let mut selected = VecDeque::new();
    let mut truncated = false;
    for_each_wal_row(bytes, com, |row, seq| {
        if from_seq.is_some_and(|from| seq <= from) {
            return true;
        }
        if latest {
            if limit == 0 {
                truncated = true;
                return false;
            }
            if selected.len() == limit {
                selected.pop_front();
                truncated = true;
            }
            selected.push_back(row);
            true
        } else if selected.len() == limit {
            truncated = true;
            false
        } else {
            selected.push_back(row);
            true
        }
    });
    (selected.into_iter().collect(), truncated)
}

/// 0.5.2 `WalWriter::available_from_seq`：讀取錯誤與路徑不存在都回 `None`。
pub(crate) fn available_from_seq(bytes: Option<&[u8]>) -> Option<i128> {
    let bytes = bytes?;
    let mut first = None;
    for_each_wal_row(bytes, None, |_, seq| {
        first = Some(seq);
        false
    });
    first
}

pub(crate) fn for_each_wal_row(
    bytes: &[u8],
    com: Option<&str>,
    mut visit: impl FnMut(PyDict, i128) -> bool,
) {
    for raw_line in bytes.split(|byte| *byte == b'\n') {
        let decoded = decode_utf8_replace(raw_line);
        let line = py_strip(&decoded);
        if line.is_empty() {
            continue;
        }
        let Ok(PyValue::Dict(row)) = loads(line) else {
            continue;
        };
        let Some(seq) = row.get("seq").and_then(py_int_as_i128) else {
            continue;
        };
        if com.is_some_and(|wanted| {
            !wanted.is_empty() && row.get("com").and_then(PyValue::as_str) != Some(wanted)
        }) {
            continue;
        }
        if !visit(row, seq) {
            break;
        }
    }
}

fn py_int_as_i128(value: &PyValue) -> Option<i128> {
    match value {
        PyValue::Int(PyInt::Small(value)) => Some(*value),
        PyValue::Int(PyInt::Big(value)) => value.parse().ok(),
        _ => None,
    }
}

fn py_int_exceeds_u64(value: &PyValue) -> bool {
    match value {
        PyValue::Int(PyInt::Small(value)) => *value > i128::from(u64::MAX),
        PyValue::Int(PyInt::Big(value)) => !value.starts_with('-') && value.parse::<u64>().is_err(),
        _ => false,
    }
}

/// 0.5.2 啟動時的 seq 範圍：`(最大 seq, 第一個非空列的 seq, 是否有非空列, seq 是否超過 u64)`。
pub(crate) fn scan_seq_bounds(bytes: &[u8]) -> (u64, Option<u64>, bool, bool) {
    let mut maximum = 0_u64;
    let mut first = None;
    let mut first_nonempty_seen = false;
    let mut sequence_overflow = false;
    for raw_line in bytes.split(|byte| *byte == b'\n') {
        let decoded = decode_utf8_replace(raw_line);
        let line = py_strip(&decoded);
        if line.is_empty() {
            continue;
        }
        let first_nonempty = !first_nonempty_seen;
        first_nonempty_seen = true;
        let Ok(PyValue::Dict(row)) = loads(line) else {
            continue;
        };
        let Some(value) = row.get("seq") else {
            continue;
        };
        if py_int_exceeds_u64(value) {
            sequence_overflow = true;
            maximum = u64::MAX;
            continue;
        }
        let Some(seq) = py_int_as_i128(value) else {
            continue;
        };
        if seq < 0 {
            continue;
        }
        let Ok(seq) = u64::try_from(seq) else {
            sequence_overflow = true;
            maximum = u64::MAX;
            continue;
        };
        maximum = maximum.max(seq);
        if first_nonempty {
            first = Some(seq);
        }
    }
    (maximum, first, first_nonempty_seen, sequence_overflow)
}

/// 0.5.2 啟動時判斷 dirty tail（下一筆寫入前是否要補換行）。
pub(crate) fn dirty_tail(bytes: Option<&[u8]>) -> bool {
    bytes.is_some_and(|data| !data.is_empty() && !data.ends_with(b"\n"))
}
