//! 一筆命令何時算做完：看到它自己印出的結果標記（`docs/design-file-transfer.md`「每筆命令何時算做完」）。
//!
//! 標記在命令文字裡是拆開寫的，所以回顯裡看不到完整的標記，只有命令執行之後才會出現；成功與失敗都會印。工具探測、chunk、
//! md5、mv、清理與 pull 本體都用本模組判定，prompt 與回顯不參與。

use std::sync::LazyLock;

use super::templates::{checksum_mark, ENCODER_FAILURE_SENTINEL, SENTINEL_BEGIN, SENTINEL_END};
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
    /// 標記緊接在這段文字之後也算獨立成行。
    lead: Option<String>,
}

impl ResultMarks {
    pub fn new(cmd: &str, marks: &[Mark]) -> Self {
        let in_cmd = |mark: Mark| cmd.match_indices(mark.needle()).any(|(at, _)| mark.parse(&cmd[at..]).is_some());
        ResultMarks { marks: marks.iter().map(|mark| (*mark, in_cmd(*mark))).collect(), lead: None }
    }

    /// 讀 checksum 的命令（[`super::templates::checksum_command`]）的結果標記。`md5sum` 失敗而沒有輸出時，它緊接在這次傳輸
    /// 的標記後面，前面沒有換行。
    pub fn checksum(cmd: &str, id: &str) -> Self {
        ResultMarks { lead: Some(checksum_mark(id)), ..Self::new(cmd, &[Mark::Status("SW_XFER_MD5_")]) }
    }

    /// `text`（這筆命令送出之後的 RX）中最先出現的結果標記；可以接在沒有換行的 log 後面，後面也可以直接接 log。
    pub fn find(&self, text: &str) -> Option<Found> {
        let first = |(index, (mark, own_line)): (usize, &(Mark, bool))| {
            text.match_indices(mark.needle()).find_map(|(start, _)| {
                let (len, ok) = mark.parse(&text[start..])?;
                let end = start + len;
                let before = &text[..start];
                let after_lead = self.lead.as_ref().is_some_and(|lead| before.ends_with(lead.as_str()));
                let alone = (before.is_empty() || before.ends_with('\n') || after_lead)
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

    /// 讀 checksum 而檔名就含有完整的標記：緊接在這次傳輸的標記後面也算獨立，其他位置照舊。
    #[test]
    fn checksum_mark_may_be_glued_to_the_transfer_mark() {
        let id = "ft-0123abcd";
        let cmd = super::super::templates::checksum_command("/tmp/SW_XFER_MD5_42", id);
        let marks = ResultMarks::checksum(&cmd, id);
        for (text, expect) in [
            ("SW_ft-0123abcd=SW_XFER_MD5_43\r\n", Some(false)),
            ("log SW_ft-0123abcd=SW_XFER_MD5_169\n", Some(false)),
            ("SW_ft-0123abcd=0123  -\r\nSW_XFER_MD5_42\r\n", Some(true)),
            ("SW_ft-0123abcd=SW_XFER_MD5_43", None),
            ("SW_ft-0123abce=SW_XFER_MD5_42\r\n", None),
            ("sh: can't open /tmp/SW_XFER_MD5_42\r\n", None),
            (cmd.as_str(), None),
        ] {
            assert_eq!(marks.find(text).map(|found| found.ok), expect, "{text:?}");
        }
    }
}
