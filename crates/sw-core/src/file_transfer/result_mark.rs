//! 一筆命令何時算做完：看到它自己印出的結果標記（`docs/design-file-transfer.md`「每筆命令何時算做完」）。
//!
//! 標記在命令文字裡是拆開寫的，所以回顯裡看不到完整的標記，只有命令執行之後才會出現；成功與失敗都會印。工具探測、chunk、
//! md5、mv、清理與 pull 本體都用本模組判定，prompt 與回顯不參與。

use std::sync::LazyLock;

use super::templates::{ENCODER_FAILURE_SENTINEL, SENTINEL_BEGIN, SENTINEL_END};
use sw_proto::pyre::{compile, PyFlags, PyRegex};

/// 命令執行之後才會完整出現的標記。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// 固定文字與它代表的結果（pull 本體：成功與失敗各有一個標記）。
    Fixed(&'static str, bool),
    /// 前綴後面接「42 + 結束碼」（[`super::templates::with_status`]）：42 是成功，43～297 是失敗。
    Status(&'static str),
}

/// pull 本體的標記：結束標記，或 encoder 失敗。
pub const PULL_MARKS: [Mark; 2] = [Mark::Fixed(SENTINEL_END, true), Mark::Fixed(ENCODER_FAILURE_SENTINEL, false)];

/// 強制搬走沒有換行的超長片段時，結尾要留下的長度：pull 的任何標記都不會被切成兩半。
pub const PULL_MARK_MAX: usize = {
    let failed = ENCODER_FAILURE_SENTINEL.len();
    let begin = SENTINEL_BEGIN.len();
    if failed > begin { failed } else { begin }
};

/// 等第一個 [`Mark::Status`] 出現用的固定樣式（行程內編譯一次）；是不是這筆命令的結果由 [`ResultMarks::find`] 判定。
pub static ANY_STATUS: LazyLock<PyRegex> = LazyLock::new(|| {
    compile(r"SW_XFER_[A-Z0-9_]+_(?:4[2-9]|[5-9][0-9]|[12][0-9][0-9])", PyFlags(0)).expect("固定 pattern 必可編譯")
});

impl Mark {
    fn needle(self) -> &'static str {
        match self {
            Mark::Fixed(text, _) | Mark::Status(text) => text,
        }
    }

    /// `text` 以完整的標記開頭時，回 `(長度, 是否成功)`。
    fn parse(self, text: &str) -> Option<(usize, bool)> {
        let rest = text.strip_prefix(self.needle())?;
        let digit = |at: usize| rest.as_bytes().get(at).filter(|c| c.is_ascii_digit()).map(|c| c - b'0');
        let (len, ok) = match self {
            Mark::Fixed(_, ok) => (0, ok),
            // 結束碼至多 255：4～9 開頭的必定是兩位數，1、2 開頭的必定是三位數，不必等後面的字元就能斷定。
            Mark::Status(_) => match (digit(0)?, digit(1)?) {
                (4, 2) => (2, true),
                (4, 3..) | (5..=9, _) => (2, false),
                (1 | 2, _) => (3, digit(2).map(|_| false)?),
                _ => return None,
            },
        };
        Some((self.needle().len() + len, ok))
    }
}

/// 找到的結果標記。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    /// 第幾個標記（[`ResultMarks::new`] 的順序）。
    pub mark: usize,
    pub ok: bool,
    /// 標記在文字中的 byte 範圍。
    pub start: usize,
    pub end: usize,
}

/// 一筆命令的結果標記。
pub struct ResultMarks {
    /// `(標記, 命令文字本身是否含有完整的標記)`。後者（例如檔名就叫 `SW_XFER_MV_42`）會出現在回顯與錯誤訊息裡，標記要
    /// 獨立成行才算。
    marks: Vec<(Mark, bool)>,
}

impl ResultMarks {
    pub fn new(cmd: &str, marks: &[Mark]) -> Self {
        let in_cmd = |mark: Mark| cmd.match_indices(mark.needle()).any(|(at, _)| mark.parse(&cmd[at..]).is_some());
        ResultMarks { marks: marks.iter().map(|mark| (*mark, in_cmd(*mark))).collect() }
    }

    /// `text`（這筆命令送出之後的 RX）中最先出現的結果標記；可以接在沒有換行的 log 後面，後面也可以直接接 log。
    pub fn find(&self, text: &str) -> Option<Found> {
        let first = |(index, (mark, own_line)): (usize, &(Mark, bool))| {
            text.match_indices(mark.needle()).find_map(|(start, _)| {
                let (len, ok) = mark.parse(&text[start..])?;
                let end = start + len;
                let alone = (start == 0 || text[..start].ends_with('\n'))
                    && (text[end..].starts_with('\n') || text[end..].starts_with("\r\n"));
                (alone || !own_line).then_some(Found { mark: index, ok, start, end })
            })
        };
        self.marks.iter().enumerate().filter_map(first).min_by_key(|found| found.start)
    }
}

/// 最後一個換行之後的文字：還沒走完的一行。
pub fn last_line(text: &str) -> &str {
    text.rsplit('\n').next().unwrap_or(text)
}

/// `md5sum` 的輸出（結果標記之前的 RX）裡的 digest，小寫。取最後一個含有 digest 的行，之前可能是回顯或 log；同一行取第一個，
/// 之後是檔名（檔名本身也可能是一串 digest）。
pub fn digest_before(text: &str) -> Option<String> {
    let digest = |line: &str| {
        line.split_inclusive(|c: char| !c.is_ascii_hexdigit()).find_map(|run| {
            let hex = run.trim_end_matches(|c: char| !c.is_ascii_hexdigit());
            let ends_field = run[hex.len()..].starts_with([' ', '\t']);
            (hex.len() >= 32 && ends_field).then(|| hex[hex.len() - 32..].to_ascii_lowercase())
        })
    };
    text.lines().rev().find_map(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find<'a>(text: &'a str, cmd: &str) -> Option<(bool, &'a str)> {
        let marks = ResultMarks::new(cmd, &[Mark::Status("SW_XFER_MV_"), Mark::Fixed(SENTINEL_END, true)]);
        marks.find(text).map(|found| (found.ok, &text[found.start..found.end]))
    }

    #[test]
    fn status_is_decided_without_waiting_for_the_next_character() {
        for (text, expect) in [
            ("SW_XFER_MV_", None),
            ("SW_XFER_MV_4", None),
            ("SW_XFER_MV_42", Some((true, "SW_XFER_MV_42"))),
            ("log SW_XFER_MV_42[  1.2] x", Some((true, "SW_XFER_MV_42"))),
            ("SW_XFER_MV_43", Some((false, "SW_XFER_MV_43"))),
            ("SW_XFER_MV_99\n", Some((false, "SW_XFER_MV_99"))),
            ("SW_XFER_MV_16", None),
            ("SW_XFER_MV_169", Some((false, "SW_XFER_MV_169"))),
            ("SW_XFER_MV_297\n", Some((false, "SW_XFER_MV_297"))),
            // 不可能的數字與別筆命令的標記。
            ("SW_XFER_MV_41", None),
            ("SW_XFER_MV_07", None),
            ("SW_XFER_MV_'$((42+$?))", None),
            ("SW_XFER_MD5_42\n", None),
            ("===SW_XFER_END===", Some((true, "===SW_XFER_END==="))),
        ] {
            assert_eq!(find(text, "mv a b"), expect, "{text:?}");
            let status = expect.is_some_and(|(_, mark)| mark.starts_with("SW_"));
            assert!(!status || ANY_STATUS.search(text).is_some(), "{text:?}：等待用的樣式也要命中");
        }
    }

    #[test]
    fn mark_in_the_command_text_must_stand_alone() {
        let cmd = "mv /tmp/x SW_XFER_MV_42; printf";
        assert_eq!(find("mv /tmp/x SW_XFER_MV_42", cmd), None);
        assert_eq!(find("mv /tmp/x\r\nSW_XFER_MV_42", cmd), None);
        assert_eq!(find("mv /tmp/x\r\nSW_XFER_MV_42; printf\r\n", cmd), None);
        assert_eq!(find(&format!("{cmd}\r\nSW_XFER_MV_42\r\n"), cmd), Some((true, "SW_XFER_MV_42")));
        assert_eq!(find(&format!("{cmd}\r\nSW_XFER_MV_43\n# "), cmd), Some((false, "SW_XFER_MV_43")));
        // 只有同一種標記受限。
        assert_eq!(find("log===SW_XFER_END===", cmd), Some((true, "===SW_XFER_END===")));
    }

    #[test]
    fn digest_is_the_first_field_of_the_last_md5_line() {
        let (a, b) = ("0123456789abcdef0123456789ABCDEF", "ffffffffffffffffffffffffffffffff");
        let lower = Some(a.to_ascii_lowercase());
        assert_eq!(digest_before(&format!("{a}  /etc/x\n")), lower);
        assert_eq!(digest_before(&format!("\\{a}  /etc/x\\ny\r\n")), lower);
        // 回顯與檔名裡的 digest。
        assert_eq!(digest_before(&format!("md5sum /tmp/{b}; printf\r\n{a}  /tmp/{b}\r\n")), lower);
        // 接在沒換行的 log 後面，或之前、之後有整行 log。
        assert_eq!(digest_before(&format!("[ 1.2] usb: {a}  /etc/x\r\n")), lower);
        assert_eq!(digest_before(&format!("{b} old\r\n{a}  /etc/x\r\n[ 1.2] usb\r\n")), lower);
        assert_eq!(digest_before("md5sum: /etc/x: No such file\n"), None);
        assert_eq!(digest_before(&format!("{}  /etc/x\n", &a[1..])), None);
    }
}
