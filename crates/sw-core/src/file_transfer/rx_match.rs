//! RX 判定 helper（逐字承接 `sw_core/file_transfer.py`）。
//!
//! 所有函式只看傳入的文字，不假設 RX 視窗大小（OD-80：pull 不依賴 131072 字元視窗）。輸出由
//! `contracts/golden/file_transfer.ndjson` 與 Python 對照；`runtime_sentinel_seen`、`failure_sentinel_seen` 與
//! `remote_md5_from_output` 只剩這個用途，引擎改以 [`super::result_mark`] 判定命令做完了沒有。命令自己的輸出從哪裡開始
//! （[`own_output`]）與 md5 的判讀（[`md5_in_output`]）是引擎用的版本，後者與 golden 共用 [`md5_from_line`]。

use std::sync::LazyLock;

use super::templates::MD5_SENTINEL;
use sw_proto::pycompat::{py_is_space, strip_ansi};
use sw_proto::pyre::{compile, PyFlags, PyRegex};

/// shell 語法／環境錯誤的固定樣式（計畫 C2：行程內編譯一次）。
static SHELL_ERROR: LazyLock<PyRegex> = LazyLock::new(|| {
    compile(
        r"(?i)(?:syntax error|bad substitution|unterminated|permission denied)",
        PyFlags(0),
    )
    .expect("固定 pattern 必可編譯")
});

/// 移除目前命令的本地 echo：`text` 以非空 `command` 開頭 → 去掉，再去一個 `\r\n` 或 `\n`。
pub fn strip_command_echo<'a>(text: &'a str, command: Option<&str>) -> &'a str {
    match command {
        Some(c) if !c.is_empty() && text.starts_with(c) => {
            let rest = &text[c.len()..];
            rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n')).unwrap_or(rest)
        }
        _ => text,
    }
}

/// sentinel 之後須為結尾、`\n` 或 `\r\n`。
fn suffix_ok(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with('\n') || rest.starts_with("\r\n")
}

/// 去 echo 後，sentinel 須獨立成行：`(?:^|\r?\n)ESC(?:\r?\n|$)`。
pub fn runtime_sentinel_seen(text: &str, sentinel: &str, command: Option<&str>) -> bool {
    let output = strip_command_echo(text, command);
    output.match_indices(sentinel).any(|(p, _)| {
        (p == 0 || output.as_bytes()[p - 1] == b'\n') && suffix_ok(&output[p + sentinel.len()..])
    })
}

/// 失敗 sentinel：只要求後綴條件（可黏在 partial 輸出之後）。
pub fn failure_sentinel_seen(text: &str, sentinel: &str, command: Option<&str>) -> bool {
    let output = strip_command_echo(text, command);
    output.match_indices(sentinel).any(|(p, _)| suffix_ok(&output[p + sentinel.len()..]))
}

/// shell 語法／環境錯誤（保留 Python `(?i)` 的 Unicode 大小寫摺疊，故走 `pyre`）。
pub fn probe_shell_error(text: &str, command: &str) -> bool {
    SHELL_ERROR.search(strip_command_echo(text, Some(command))).is_some()
}

/// 取去 echo 後最後一組 BEGIN/END 之間的內容，去 ANSI 並刪除所有 Python `\s` 字元。
pub fn extract_between_sentinels(text: &str, command: Option<&str>) -> Option<String> {
    use super::templates::{SENTINEL_BEGIN, SENTINEL_END};
    let output = strip_command_echo(text, command);
    let begin = output.rfind(SENTINEL_BEGIN)?;
    let end = output.rfind(SENTINEL_END)?;
    if end <= begin {
        return None;
    }
    let from = begin + SENTINEL_BEGIN.len();
    // Python 切片在 from > end（END 與 BEGIN 尾端重疊）時得空字串。
    let content = if from <= end { &output[from..end] } else { "" };
    Some(strip_ansi(content).chars().filter(|c| !py_is_space(*c)).collect())
}

/// `\s*(?:\\)?([0-9a-fA-F]{32})(?:\s|$)`（`re.match`）；回傳小寫 digest。
fn md5_from_line(line: &str) -> Option<String> {
    let rest = line.trim_start_matches(py_is_space);
    let rest = rest.strip_prefix('\\').unwrap_or(rest);
    let digest = rest.get(..32)?;
    if !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match rest[32..].chars().next() {
        None => {}
        Some(c) if py_is_space(c) => {}
        Some(_) => return None,
    }
    Some(digest.to_ascii_lowercase())
}

/// `text`（送出 `cmd` 之後、結果標記之前的 RX）裡 `md5sum path` 印出的 digest，小寫。
///
/// `<digest>  <path>` 這一行最明確，前面可以接著沒換行的 log。沒有這樣的行（只印 digest、檔名經過跳脫）時與 Python 相同：
/// 命令自己的輸出中，第一個以 digest 開頭的行。
pub fn md5_in_output(text: &str, cmd: &str, path: &str) -> Option<String> {
    let of_path = |line: &str| {
        let line = line.strip_suffix(path)?;
        let line = line.strip_suffix("  ").or_else(|| line.strip_suffix(" *"))?;
        md5_from_line(line.rsplit(py_is_space).next()?)
    };
    let lines = |text| sw_proto::pycompat::splitlines(text).into_iter();
    lines(text).find_map(of_path).or_else(|| lines(own_output(text, cmd)).find_map(md5_from_line))
}

/// 只看得到回顯的開頭時，用來辨認的字元數。
const ECHO_HEAD: usize = 16;

/// `text`（送出 `cmd` 之後的 RX）裡這筆命令自己的輸出，也就是回顯之後的部分。
///
/// 回顯走完命令才會執行，所以看得到回顯的結尾時從那裡算起。只看得到開頭（命令被截短，或結尾被 log 打斷）時從開頭算起；都看
/// 不到（板子不回顯）就是全部。shell 可能重印回顯，取最後一次。
pub fn own_output<'a>(text: &'a str, cmd: &str) -> &'a str {
    let tail = cmd.rfind("'SW_XFER_").map(|at| &cmd[at..]);
    let head = cmd.char_indices().nth(ECHO_HEAD).map(|(at, _)| &cmd[..at]);
    [tail, head].into_iter().flatten().find_map(|piece| after_echo(text, piece)).unwrap_or(text)
}

/// 回顯的片段 `piece` 最後一次出現之後的文字；終端折行夾進來的空白與控制碼不計。
fn after_echo<'a>(text: &'a str, piece: &str) -> Option<&'a str> {
    let mut visible = piece.chars().filter(|c| !c.is_whitespace());
    let first = visible.next()?;
    text.char_indices().rev().filter(|(_, c)| *c == first).find_map(|(at, _)| {
        visible.clone().try_fold(&text[at + first.len_utf8()..], |rest, want| skip_fold(rest).strip_prefix(want))
    })
}

/// 去掉開頭的空白、控制字元與 CSI 控制碼（`ESC [ … 結束字元`）。
fn skip_fold(mut text: &str) -> &str {
    while let Some(c) = text.chars().next() {
        let skip = match text.strip_prefix("\x1b[") {
            Some(csi) => csi.find(|c: char| ('@'..='~').contains(&c)).map_or(text.len(), |end| 2 + end + 1),
            None if c.is_whitespace() || c.is_control() => c.len_utf8(),
            None => break,
        };
        text = &text[skip..];
    }
    text
}

/// `_remote_md5` 的解析段：須見 `MD5_SENTINEL`，在其之前的文字逐行取第一個 md5sum 欄位。
pub fn remote_md5_from_output(raw: &str, command: &str) -> Option<String> {
    let output = strip_command_echo(raw, Some(command));
    if !runtime_sentinel_seen(raw, MD5_SENTINEL, Some(command)) {
        return None;
    }
    let before = &output[..output.find(MD5_SENTINEL)?];
    sw_proto::pycompat::splitlines(before).into_iter().find_map(md5_from_line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_transfer::templates as t;

    #[test]
    fn own_output_starts_after_the_last_visible_echo() {
        let cmd = &t::with_status(&t::decoder_probe_command());
        let own = |text: &str| own_output(text, cmd).to_string();
        assert_eq!(own(&format!("old\r\n# {cmd}\r\nnew")), "\r\nnew");
        assert_eq!(own(&format!("{cmd}\r\nold\r\n# {cmd}\r\nnew")), "\r\nnew");
        // 結尾被折行，或只剩結尾。
        let (head, tail) = cmd.split_at(cmd.len() - 9);
        for fold in ["\r\n", " \r", "\x1b[K\r\n\x1b[12;40H", "\x08"] {
            assert_eq!(own(&format!("old {head}{fold}{tail}\r\nnew")), "\r\nnew", "{fold:?}");
        }
        assert_eq!(own(&format!("old <{}\r\nnew", &cmd[200..])), "\r\nnew");
        // 只有開頭。
        assert_eq!(own(&format!("old {}\r\nnew", &cmd[..40])), format!("{}\r\nnew", &cmd[ECHO_HEAD..40]));
        // 不回顯，或還認不出來。
        for text in ["old\r\nnew", "old if test", "\x1b[", ""] {
            assert_eq!(own(text), text);
        }
    }

    #[test]
    fn md5_prefers_the_line_that_names_the_file() {
        let (a, b) = ("0123456789abcdef0123456789ABCDEF", "ffffffffffffffffffffffffffffffff");
        let read = |path: &str, output: &str| {
            let cmd = t::with_status(&t::md5_command(path));
            let echoed = md5_in_output(&format!("{cmd}\r\n{output}"), &cmd, path);
            assert_eq!(md5_in_output(output, &cmd, path), echoed, "不回顯時相同：{output:?}");
            echoed
        };
        let lower = Some(a.to_ascii_lowercase());
        assert_eq!(read("/etc/x", &format!("{a}  /etc/x\n")), lower);
        assert_eq!(read("/etc/x", &format!("{a} */etc/x\r\n")), lower);
        assert_eq!(read("/etc/x\\y", &format!("\\{a}  /etc/x\\\\y\r\n")), lower);
        // 檔名裡的 digest。
        let named = format!("/tmp/{b}");
        assert_eq!(read(&named, &format!("{a}  {named}\r\n")), lower);
        // 接在沒換行的 log 後面，或之前、之後有整行 log。
        assert_eq!(read("/etc/x", &format!("[ 1.2] usb: {a}  /etc/x\r\n")), lower);
        assert_eq!(read("/etc/x", &format!("{b} old\r\n{a}  /etc/x\r\n[ 1.2] usb\r\n")), lower);
        assert_eq!(read("/etc/x", &format!("{a}\r\n{b} new\r\n")), lower);
        // 不是剛好 32 個十六進位字元、沒有獨立成一欄，或沒有 digest。
        for output in [&format!("{}  /etc/x\n", &a[1..]), &format!("{b}{a}  /etc/x\n"), &format!("log:{a}  /etc/x\n")] {
            assert_eq!(read("/etc/x", output), None, "{output:?}");
        }
        assert_eq!(read("/etc/x", "md5sum: /etc/x: No such file\n"), None);
    }
}
