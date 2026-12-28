//! RX 判定 helper（逐字承接 `sw_core/file_transfer.py`）。
//!
//! 所有函式只看傳入的文字，不假設 RX 視窗大小（OD-80：pull 不依賴 131072 字元視窗）。輸出由
//! `contracts/golden/file_transfer.ndjson` 與 Python 對照；`runtime_sentinel_seen`、`failure_sentinel_seen` 與
//! `remote_md5_from_output` 只剩這個用途，引擎改以 [`super::result_mark`] 判定命令做完了沒有。[`checksum_in`] 與
//! [`own_output`] 是引擎用的版本。

use std::sync::LazyLock;

use super::result_mark::checksum_output;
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

/// shell 自己印的診斷，在行首或 prompt 之後以它的名稱開頭：`sh: `、`-sh: `、`bash: `、`/bin/sh: `。
static SHELL_DIAGNOSTIC: LazyLock<PyRegex> = LazyLock::new(|| {
    compile(r"(?:^|[#$>%])[ \t]*-?(?:/[^\s:]*/)?(?:ba|da|a|hu|k|mk|z)?sh: ", PyFlags(0)).expect("固定 pattern 必可編譯")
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

/// `text` 裡 [`super::templates::checksum_command`] 印出的 digest，小寫。
///
/// 只看這次傳輸的標記之後、結果標記之前（[`checksum_output`]，與「命令做完了沒有」用的是同一個標記），逐行套用 Python 的規則
/// （`md5_from_line`）。與 Python 只有一處不同：這一段有兩個以上不同的 digest 時（log 剛好插進來），不知道是哪一個，回 `None`。
pub fn checksum_in(text: &str, id: &str) -> Option<String> {
    let (from, end) = checksum_output(text, id);
    let own = &text[from?..end?.start];
    let mut digests = sw_proto::pycompat::splitlines(own).into_iter().filter_map(md5_from_line);
    let digest = digests.next()?;
    digests.all(|other| other == digest).then_some(digest)
}

/// 只看得到回顯的開頭時，用來辨認的字元數。
const ECHO_HEAD: usize = 16;

/// `text`（送出 `cmd` 之後的 RX）裡這筆命令自己的輸出，也就是最後一次回顯之後的部分；看不到回顯（板子不回顯）就是全部。
///
/// 回顯走完命令才會執行，所以看得到回顯的結尾時從那裡算起，只看得到開頭（命令被截短，或結尾被 log 打斷）時從開頭算起。診斷訊息
/// 也會引用命令，不是回顯：
///
/// - 以 shell 的名稱開頭的行（[`SHELL_DIAGNOSTIC`]）整行都是診斷，不論裡面有什麼。
/// - 回顯的開頭在行首或 `prompt` 之後，結尾在行尾，同一行的前面也不會有 shell 錯誤。prompt 裡的目錄名稱可能剛好像 shell
///   錯誤，所以開頭之前以 prompt 字元結尾時仍是 prompt。
pub fn own_output<'a>(text: &'a str, cmd: &str, prompt: &PyRegex) -> &'a str {
    let line_before = |at: usize| strip_ansi(text[..at].rsplit(['\r', '\n']).next().unwrap_or_default());
    let has_error = |line: &str| SHELL_ERROR.search(line).is_some();
    let is_diagnostic = |line: &str| SHELL_DIAGNOSTIC.search(line).is_some();
    let is_prompt = |line: &str| {
        let ends_as_prompt = || line.trim_end().ends_with(['#', '$', '>', '%']);
        prompt.search(line).is_some() && !is_diagnostic(line) && (!has_error(line) || ends_as_prompt())
    };
    let head = cmd.char_indices().nth(ECHO_HEAD).and_then(|(end, _)| {
        after_echo(text, &cmd[..end], |at, _| {
            let line = line_before(at);
            line.trim().is_empty() || is_prompt(&line)
        })
    });
    let tail = cmd.rfind("'SW_XFER_").and_then(|start| {
        after_echo(text, &cmd[start..], |at, rest| {
            let next = skip_fold(rest);
            let ends = next.is_empty() || rest[..rest.len() - next.len()].contains(['\r', '\n']);
            let line = line_before(at);
            ends && !is_diagnostic(&line) && !has_error(&line)
        })
    });
    head.into_iter().chain(tail).min_by_key(|rest| rest.len()).unwrap_or(text)
}

/// 回顯的片段 `piece` 最後一次出現、而且 `is_echo(位置, 之後的文字)` 成立時，它之後的文字；終端折行夾進來的空白與控制碼不計。
fn after_echo<'a>(text: &'a str, piece: &str, is_echo: impl Fn(usize, &str) -> bool) -> Option<&'a str> {
    let mut visible = piece.chars().filter(|c| !c.is_whitespace());
    let first = visible.next()?;
    text.char_indices().rev().filter(|(_, c)| *c == first).find_map(|(at, _)| {
        let rest = visible
            .clone()
            .try_fold(&text[at + first.len_utf8()..], |rest, want| skip_fold(rest).strip_prefix(want))?;
        is_echo(at, rest).then_some(rest)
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
        // 出貨 profile 的兩種寫法：比對到行尾，以及只比對 prompt 的開頭。
        for prompt in [r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$", r"(?m)^(?:root@t:.*)?# "] {
            let prompt = compile(prompt, PyFlags(0)).unwrap();
            let own = |text: &str| own_output(text, cmd, &prompt).to_string();
            assert_eq!(own(&format!("old\r\n# {cmd}\r\nnew")), "\r\nnew");
            assert_eq!(own(&format!("{cmd}\r\nold\r\n# {cmd}\r\nnew")), "\r\nnew");
            // 結尾被折行，或只剩結尾。
            let (head, tail) = cmd.split_at(cmd.len() - 9);
            for fold in ["\r\n", " \r", "\x1b[K\r\n\x1b[12;40H", "\x08"] {
                assert_eq!(own(&format!("old {head}{fold}{tail}\r\nnew")), "\r\nnew", "{fold:?}");
            }
            assert_eq!(own(&format!("old <{}\r\nnew", &cmd[200..])), "\r\nnew");
            // 只有開頭：在行首或 prompt 之後才算。
            let (piece, rest) = (&cmd[..40], &cmd[ECHO_HEAD..40]);
            let named = "old\r\nroot@t:/tmp/permission denied# ";
            for before in ["", "old\r\n", "old\r", "old\r\n# ", "old\r\n# \x1b[J", "old\r\nroot@t:/# ", named] {
                assert_eq!(own(&format!("{before}{piece}\r\nnew")), format!("{rest}\r\nnew"), "{before:?}");
            }
            // 前一次的回顯完整，這一次只有開頭。
            assert_eq!(own(&format!("{cmd}\r\nold\r\n# {piece}\r\nnew")), format!("{rest}\r\nnew"));
            // 診斷訊息的引用、不回顯，或還認不出來。
            for text in [
                &format!("old {piece}\r\nnew"),
                &format!("sh: syntax error near '{piece}'\r\n"),
                &format!("# sh: syntax error near '{piece}'\r\n"),
                &format!("root@t:/tmp/permission denied# sh: syntax error near '{piece}'\r\n"),
                &format!("sh: syntax error: {cmd}\r\n"),
                &format!("sh: syntax error\r\nsh: '{cmd}'\r\n"),
                &format!("sh: syntax error\r\nsh: {cmd}\r\n"),
                &format!("sh: syntax error in command> {piece}\r\n"),
                &format!("# sh: syntax error in command> {piece}\r\n"),
                &format!("root@t:/tmp/permission denied# sh: syntax error in command> {piece}\r\n"),
                &format!("-sh: 1: > {piece}\r\n"),
                &format!("  /bin/sh: line 1: # {piece}\r\n"),
                &format!("\x1b[31m-bash: # {cmd}\r\n"),
                &format!("ash: > {cmd}\r\n"),
                "old\r\nnew",
                "old if test",
                "\x1b[",
                "",
            ] {
                assert_eq!(own(text), text);
            }
        }
    }

    #[test]
    fn checksum_is_only_read_between_the_marks() {
        let (id, digest) = ("ft-0123abcd", "0123456789abcdef0123456789ABCDEF");
        let other = "00000000000000000000000000000000";
        let (mark, end) = (&t::checksum_marks(id)[0], "\r\nSW_0123abcd_42\r\n");
        let found = Some(digest.to_ascii_lowercase());
        // 標記之間：一行合法的 digest，前後可以有不是 digest 的行。
        for own in [
            format!("{digest}  -"),
            format!("{digest}\t-"),
            format!("{digest} *-"),
            digest.to_string(),
            format!("\\{digest}  a"),
            format!("  {digest}  -"),
            format!("\r\n{digest}  -"),
            format!("[ 1.2] usb\r\n{digest}  -"),
            format!("build {other}\r\n{digest}  -"),
            // 固定的文字，或不完整的結果標記。
            format!("tool: SW_XFER_MD5_MODE=stdin\r\n{digest}  -"),
            format!("SW_XFER_MD5_42\r\n{digest}  -\r\ntool: SW_XFER_MD5_64BIT=1"),
            format!("SW_0123abcd_\r\nSW_0123abcd_4\r\nSW_0123abcd_16\r\n{digest}  -"),
            format!("{digest}  -\r\n[ 1.2] {other}"),
            format!("{digest}  -\r\n{digest}  -"),
            format!("{digest}  -\r\n{}  -", digest.to_ascii_lowercase()),
        ] {
            // 標記之外：什麼都不影響。
            for before in ["", "[ 1.2] usb:", "ffff", "\\", "00000000000000000000000000000000  -\r\n", "SW_0123abcd_42\r\n"] {
                for after in ["", "00000000000000000000000000000000  -\r\n"] {
                    let text = format!("{before}{mark}{own}{end}{after}");
                    assert_eq!(checksum_in(&text, id), found, "{text:?}");
                }
            }
        }
        assert_eq!(checksum_in(&format!("{mark}{digest}SW_0123abcd_42"), id), found, "沒有換行");
        let short = &digest[1..];
        let wrong_mark = &t::checksum_marks("ft-0123abce")[0];
        for text in [
            // 沒有合法的行。
            format!("{mark}SW_0123abcd_43\r\n"),
            format!("{mark}{end}"),
            format!("{mark}{short}  -{end}"),
            format!("{mark}0{digest}  -{end}"),
            format!("{mark}{short}é  -{end}"),
            format!("{mark}{digest}[ 1.2] usb\r\n  -{end}"),
            format!("{mark}{}[ 1.2] usb\r\n{}  -{end}", &digest[..16], &digest[16..]),
            format!("{mark}tool build {digest}{end}"),
            format!("{mark}\\\\{digest}  -{end}"),
            // 兩個不同的 digest。
            format!("{mark}{other}\r\n{digest}  -{end}"),
            format!("{mark}{digest}  -\r\n{other}  -{end}"),
            format!("{mark}{digest}  -\r\n{digest}  -\r\n{other}  -{end}"),
            format!("{mark}{digest}  -\r\ntool: SW_XFER_MD5_MODE=stdin\r\n{other}  -{end}"),
            // 少了標記。
            format!("{mark}{digest}  -\r\n"),
            format!("{mark}{digest}  -\r\nSW_0123abcd_"),
            format!("SW_0123abcd_42\r\n{mark}{digest}  -\r\nSW_0123abcd_4"),
            format!("{mark}{digest}  -\r\nSW_XFER_MD5_42\r\n"),
            format!("{wrong_mark}{digest}  -{end}"),
            format!("{digest}  -{end}"),
            format!("{digest}  -{end}{mark}"),
        ] {
            assert_eq!(checksum_in(&text, id), None, "{text:?}");
        }
    }

    /// 回顯在任何兩個位置被 log 打斷，都湊不出任何一個標記：命令文字裡沒有連在一起的隨機值，log 也不會知道它。
    #[test]
    fn echo_never_contains_the_checksum_marks() {
        let id = "ft-0123abcd";
        let cmd = t::checksum_command("/tmp/a", id);
        assert!(!cmd.contains("0123abcd"), "{cmd}");
        let digests = ["0123456789abcdef0123456789abcdef  -\r\n", "=0123456789abcdef0123456789abcdef  -\r\n"];
        let logs = ["", "S", "SW", "SW_", "SW_ft-", "42 usb\r\n", "_42", digests[0], digests[1]];
        for (at, then) in (0..=cmd.len()).flat_map(|at| (at..=cmd.len()).map(move |then| (at, then))) {
            for (first, second) in logs.iter().flat_map(|first| logs.map(|second| (first, second))) {
                let text = format!("{}{first}{}{second}{}", &cmd[..at], &cmd[at..then], &cmd[then..]);
                assert_eq!(checksum_output(&text, id), (None, None), "{text}");
            }
        }
    }
}
