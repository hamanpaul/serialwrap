//! RX 判定 helper（逐字承接 `sw_core/file_transfer.py`）。
//!
//! 所有函式只看傳入的文字，不假設 RX 視窗大小（OD-80：pull 不依賴 131072 字元視窗）。

use std::sync::LazyLock;
use std::time::Duration;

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
    runtime_sentinel_end(text, sentinel, command).is_some()
}

/// 同 [`runtime_sentinel_seen`]，回 sentinel 結尾在 `text` 中的 byte 位置。
pub fn runtime_sentinel_end(text: &str, sentinel: &str, command: Option<&str>) -> Option<usize> {
    let output = strip_command_echo(text, command);
    output
        .match_indices(sentinel)
        .map(|(p, _)| (p, p + sentinel.len()))
        .find(|(p, end)| (*p == 0 || output.as_bytes()[p - 1] == b'\n') && suffix_ok(&output[*end..]))
        .map(|(_, end)| text.len() - output.len() + end)
}

/// 失敗 sentinel：只要求後綴條件（可黏在 partial 輸出之後）。
pub fn failure_sentinel_seen(text: &str, sentinel: &str, command: Option<&str>) -> bool {
    failure_sentinel_end(text, sentinel, command).is_some()
}

fn failure_sentinel_end(text: &str, sentinel: &str, command: Option<&str>) -> Option<usize> {
    let output = strip_command_echo(text, command);
    output
        .match_indices(sentinel)
        .map(|(p, _)| p + sentinel.len())
        .find(|end| suffix_ok(&output[*end..]))
        .map(|end| text.len() - output.len() + end)
}

/// pull 本體的結果在 `text` 中的結尾：最後一組 BEGIN／END，或 encoder 的失敗 sentinel。
pub fn pull_result_end(text: &str, command: &str) -> Option<usize> {
    use super::templates::{ENCODER_FAILURE_SENTINEL, SENTINEL_BEGIN, SENTINEL_END};
    let output = strip_command_echo(text, Some(command));
    let end = output.rfind(SENTINEL_END).filter(|end| output.rfind(SENTINEL_BEGIN).is_some_and(|b| b < *end));
    end.map(|at| text.len() - output.len() + at + SENTINEL_END.len())
        .or_else(|| failure_sentinel_end(text, ENCODER_FAILURE_SENTINEL, Some(command)))
}

/// shell 語法／環境錯誤（保留 Python `(?i)` 的 Unicode 大小寫摺疊，故走 `pyre`）。
pub fn probe_shell_error(text: &str, command: &str) -> bool {
    SHELL_ERROR.search(strip_command_echo(text, Some(command))).is_some()
}

/// 最後一個 shell 錯誤在 `text` 中的結尾。命令回顯開始之前的不算，那是前一筆命令的輸出。
pub fn probe_shell_error_end(text: &str, command: &str) -> Option<usize> {
    if !probe_shell_error(text, command) {
        return None;
    }
    let end = last_match_end(text, &SHELL_ERROR)?;
    (place(text, end, &squash(command)) != Place::Echo).then_some(end)
}

/// 判定位置與命令回顯的關係時比對的字元數（去空白後）；足以在本模組的命令中唯一定位。
const ECHO_MATCH_CHARS: usize = 12;

/// 只有 prompt 而看不到回顯時，等回顯開始的時間。回顯在命令送達後立刻開始，這段時間只用來分辨「前一筆命令遲到的
/// prompt」與「不回顯的板子已經做完」。也是結果到了而 prompt 沒出現時，再等 prompt 的時間。
pub const SETTLE_WAIT: Duration = Duration::from_secs(1);

/// RX 的某個位置與命令回顯的關係。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// 在回顯開始之前，或還在回顯內。
    Echo,
    /// 在回顯之後（回顯可能被板子截短）。
    After,
    /// 目前的 RX 看不到回顯，或在這個位置之後可能剛開始（還不足以確認）。
    Unknown,
}

/// 命中 prompt 之後，這筆命令做完了沒有。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Done,
    /// 還沒做完：等新的 RX，再等下一次命中。
    Running,
    /// 還不能斷定：至多再等這麼久，期滿就當作做完。
    Unsure(Duration),
}

/// `raw` 中與「命令做完了沒有」有關的位置（byte）。
#[derive(Clone, Copy, Debug, Default)]
pub struct Found {
    /// 結果 sentinel 的結尾；只有命令執行之後才會出現。
    pub result: Option<usize>,
    /// shell 錯誤的結尾（只有工具探測會看）。
    pub error: Option<usize>,
}

/// 判定一筆命令做完了沒有；檔案傳輸的每個階段共用（`docs/design-file-transfer.md`「每筆命令何時算做完」）。
///
/// prompt 樣式可能命中命令自己的回顯，或前一筆命令遲到的 prompt，所以命中不等於做完。
pub struct Completion {
    /// 已 [`squash`] 的命令。
    command: String,
    unsure: Option<Unsure>,
}

/// 還不能斷定的原因與期限。
#[derive(Clone, Copy)]
struct Unsure {
    /// 結果已經到了、在等 prompt；否則是只有 prompt、在等回顯。
    has_result: bool,
    /// prompt 命中的結尾。
    hit: usize,
    /// 最晚等到何時；同一個原因期間的 RX 不重新起算。
    until: u64,
}

impl Completion {
    pub fn new(command: &str) -> Self {
        Completion { command: squash(command), unsure: None }
    }

    pub fn is_unsure(&self) -> bool {
        self.unsure.is_some()
    }

    /// `raw` 為自命令送出起的 RX；`now` 與 `left`（階段期限的剩餘時間）決定無法斷定時等多久。
    pub fn judge(&mut self, raw: &str, prompt: &PyRegex, found: Found, now: u64, left: Duration) -> Progress {
        // 後來的 log 可能蓋住 prompt，所以沒有命中時沿用先前的命中，或 shell 錯誤的位置。
        let hit = last_match_end(raw, prompt).or(self.unsure.map(|u| u.hit));
        let hit = match (found.result, hit) {
            (Some(_), None) => return Progress::Done,
            (Some(result), Some(hit)) if hit > result => return Progress::Done,
            (Some(_), Some(hit)) => hit,
            (None, _) => {
                let Some(hit) = hit.or(found.error) else { return Progress::Running };
                match place(raw, hit, &self.command) {
                    Place::After => return Progress::Done,
                    Place::Echo => {
                        self.unsure = None;
                        return Progress::Running;
                    }
                    Place::Unknown => hit,
                }
            }
        };
        let has_result = found.result.is_some();
        let until = match self.unsure {
            Some(unsure) if unsure.has_result == has_result => unsure.until,
            _ => now.saturating_add(left.min(SETTLE_WAIT).as_nanos() as u64),
        };
        self.unsure = Some(Unsure { has_result, hit, until });
        if now >= until {
            return Progress::Done;
        }
        Progress::Unsure(Duration::from_nanos(until - now))
    }
}

/// `text` 中最後一個命中的結尾（byte）。
fn last_match_end(text: &str, re: &PyRegex) -> Option<usize> {
    let total = text.chars().count();
    let (mut pos, mut end) = (0, None);
    while let Some(m) = (pos <= total).then(|| re.search_from(text, pos)).flatten() {
        end = Some(m.end);
        pos = if m.end > pos { m.end } else { pos + 1 };
    }
    end.map(|end| text.char_indices().nth(end).map_or(text.len(), |(at, _)| at))
}

/// `raw[..at]` 的結尾與 `command`（已 [`squash`]）回顯的關係。
fn place(raw: &str, at: usize, command: &str) -> Place {
    let (Some(before), Some(rest)) = (raw.get(..at), raw.get(at..)) else {
        return Place::Unknown;
    };
    let (before, rest) = (squash(before), squash(rest));
    let head = command.char_indices().nth(ECHO_MATCH_CHARS).map_or(command, |(end, _)| &command[..end]);
    // 回顯在這個位置之後才開始；只到一兩個字時也可能是剛好同字的 log。
    if rest.contains(head) {
        return Place::Echo;
    }
    if !rest.is_empty() && head.starts_with(&rest) {
        return Place::Unknown;
    }
    // 結尾仍在回顯內：最後 12 字在命令中；回顯才剛開始時不足 12 字，改看結尾是不是命令的開頭。
    let tail = before.char_indices().rev().nth(ECHO_MATCH_CHARS - 1);
    let starts_echo = |(from, _): (usize, char)| command.starts_with(&before[from..]);
    if tail.is_some_and(|(from, _)| command.contains(&before[from..]))
        || command.starts_with(&before)
        || before.char_indices().rev().take(ECHO_MATCH_CHARS).skip(1).any(starts_echo)
    {
        return Place::Echo;
    }
    if before.contains(head) { Place::After } else { Place::Unknown }
}

/// 去 ANSI、所有空白與被退格蓋掉的字元：回顯可能被終端機折行或重畫。
fn squash(text: &str) -> String {
    let (mut out, mut blanks) = (String::new(), 0usize);
    for c in strip_ansi(text).chars() {
        match c {
            '\u{8}' if blanks > 0 => blanks -= 1,
            '\u{8}' => {
                out.pop();
            }
            c if py_is_space(c) => blanks += 1,
            c => {
                out.push(c);
                blanks = 0;
            }
        }
    }
    out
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

/// `_remote_md5` 的解析段：須見 `MD5_SENTINEL`，在其之前的文字逐行取第一個 md5sum 欄位。
pub fn remote_md5_from_output(raw: &str, command: &str) -> Option<String> {
    let output = strip_command_echo(raw, Some(command));
    if !runtime_sentinel_seen(raw, MD5_SENTINEL, Some(command)) {
        return None;
    }
    let before = &output[..output.find(MD5_SENTINEL)?];
    sw_proto::pycompat::splitlines(before).into_iter().find_map(md5_from_line)
}
