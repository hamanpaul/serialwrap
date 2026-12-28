//! 一筆命令何時算做完：看到它自己印出的結果標記（`docs/design-file-transfer.md`「每筆命令何時算做完」）。
//!
//! 標記在命令文字裡是拆開寫的，所以回顯裡看不到完整的標記，只有命令執行之後才會出現；成功與失敗都會印。工具探測、chunk、
//! md5、mv、清理與 pull 本體都用本模組判定，prompt 與回顯不參與。讀 checksum 時，輸出從哪裡到哪裡也只由
//! [`checksum_output`] 決定。

use std::sync::LazyLock;

use super::templates::{checksum_marks, ENCODER_FAILURE_SENTINEL, SENTINEL_BEGIN, SENTINEL_END};
use sw_proto::pycompat::strip_ansi;
use sw_proto::pyre::{compile, PyFlags, PyRegex};

/// 命令執行之後才會完整出現的標記。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark<'a> {
    /// 固定文字與它代表的結果（pull 本體：成功與失敗各有一個標記）。
    Fixed(&'static str, bool),
    /// 前綴後面接「42 + 結束碼」（[`super::templates::with_status`]）：42 是成功，43～297 是失敗。
    Status(&'a str),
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
    compile(r"SW_[A-Za-z0-9_]+_(?:4[2-9]|[5-9][0-9]|[12][0-9][0-9])", PyFlags(0)).expect("固定 pattern 必可編譯")
});

impl<'a> Mark<'a> {
    fn needle(self) -> &'a str {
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

    /// `text` 裡完整的標記，依序為 `(開始, 結束, 是否成功)`。
    fn complete(self, text: &'a str) -> impl Iterator<Item = (usize, usize, bool)> + 'a {
        text.match_indices(self.needle()).filter_map(move |(start, _)| {
            let (len, ok) = self.parse(&text[start..])?;
            Some((start, start + len, ok))
        })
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
    marks: Vec<(Mark<'static>, bool)>,
    /// 讀 checksum 的命令：這次傳輸的 id。只看 [`checksum_output`]，沒有 `marks`。
    checksum_id: Option<String>,
}

/// 讀 checksum 的命令（[`super::templates::checksum_command`]）自己的輸出 → `(它在 text 裡的開始, 結果標記)`。兩個標記都帶這次
/// 傳輸的隨機值，所以第一個完整的結果標記就是結果，前後直接接任何文字都算。
///
/// 看得到結果標記，卻看不到開始的標記（`None`），表示後者被 log 切斷了：命令已經做完，不必再等。這時還要排除回顯，標記在命令
/// 文字裡緊接在 `"` 後面：數字開頭的 log 剛好插在它後面時，看起來也是完整的標記。
pub fn checksum_output(text: &str, id: &str) -> (Option<usize>, Option<Found>) {
    let [begin, result] = checksum_marks(id);
    let from = text.find(&begin).map(|at| at + begin.len());
    let is_echo = |at: usize| strip_ansi(&text[..at]).trim_end().ends_with('"');
    let is_own = |at: usize| from.map_or_else(|| !is_echo(at), |from| at >= from);
    let found = Mark::Status(&result).complete(text).find(|(start, ..)| is_own(*start));
    (from, found.map(|(start, end, ok)| Found { mark: 0, ok, start, end }))
}

impl ResultMarks {
    pub fn new(cmd: &str, marks: &[Mark<'static>]) -> Self {
        let in_cmd = |mark: Mark| mark.complete(cmd).next().is_some();
        ResultMarks { marks: marks.iter().map(|mark| (*mark, in_cmd(*mark))).collect(), checksum_id: None }
    }

    /// 讀 checksum 的命令（[`super::templates::checksum_command`]）的結果標記。
    pub fn checksum(id: &str) -> Self {
        ResultMarks { marks: Vec::new(), checksum_id: Some(id.to_string()) }
    }

    /// `text`（這筆命令送出之後的 RX）中最先出現的結果標記；可以接在沒有換行的 log 後面，後面也可以直接接 log。
    pub fn find(&self, text: &str) -> Option<Found> {
        if let Some(id) = &self.checksum_id {
            return checksum_output(text, id).1;
        }
        let first = |(index, (mark, own_line)): (usize, &(Mark, bool))| {
            mark.complete(text).find_map(|(start, end, ok)| {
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

    /// 讀 checksum：這次傳輸的標記之後，第一個完整的結果標記就是結果；看不到前者時，除了回顯裡的都算。
    #[test]
    fn checksum_result_is_the_first_mark_after_the_transfer_mark() {
        let id = "ft-0123abcd";
        let own = [
            ("SW_ft-0123abcd=SW_0123abcd_43\r\n", Some(false)),
            ("SW_ft-0123abcd=SW_0123abcd_43", Some(false)),
            ("log SW_ft-0123abcd=SW_0123abcd_169[ 1.2] usb\n", Some(false)),
            ("SW_ft-0123abcd=0123  -\r\nSW_0123abcd_42\r\n", Some(true)),
            ("SW_ft-0123abcd=0123SW_0123abcd_42", Some(true)),
            ("SW_ft-0123abcd=0123  -\r\n[ 1.2] SW_0123abcd_42[ 1.3] usb", Some(true)),
            ("SW_ft-0123abcd=x: SW_XFER_MD5_MODE=1\r\n0123  -\r\nSW_0123abcd_42\r\n", Some(true)),
            ("a\r\nSW_0123abcd_43\r\nSW_ft-0123abcd=0123  -\r\nSW_0123abcd_42\r\n", Some(true)),
            // 固定的文字不是標記。
            ("SW_ft-0123abcd=0123  -\r\nSW_XFER_MD5_64BIT=1\r\nSW_XFER_MD5_43\r\nSW_0123abcd_42\r\n", Some(true)),
            ("SW_ft-0123abcd=0123  -\r\nSW_XFER_MD5_42\r\n", None),
            // 結果標記還沒到：之前的不算。
            ("SW_ft-0123abcd=0123  -\r\n", None),
            ("SW_0123abcd_42\r\nSW_ft-0123abcd=0123  -\r\nSW_0123abcd_4", None),
        ];
        // 看不到這次傳輸的標記。
        let broken = [
            ("SW_ft-0123abce=SW_0123abcd_42\r\n", Some(true)),
            ("SW_ft-01[ 1.2] usb\r\n23abcd=0123  -\r\nSW_0123abcd_42\r\n", Some(true)),
            ("a\r\nSW_0123abcd_42\r\nb", Some(true)),
            ("SW_0123abcd_4", None),
            // 檔名與別次傳輸的標記。
            ("sh: can't open /tmp/SW_XFER_MD5_42\r\n", None),
            ("a\r\nSW_XFER_MD5_42\r\nb", None),
            ("SW_0123abce_42\r\n", None),
            ("", None),
        ];
        let marks = ResultMarks::checksum(id);
        let ok = |text: &str| marks.find(text).map(|found| found.ok);
        for path in ["/tmp/a", "/tmp/SW_XFER_MD5_42", "/tmp/a\nSW_XFER_MD5_42\nb"] {
            let cmd = super::super::templates::checksum_command(path, id);
            assert_eq!(ok(&cmd), None, "回顯");
            for (text, expect) in own.into_iter().chain(broken) {
                assert!(expect.is_none() || ANY_STATUS.search(text).is_some(), "{text:?}：等待用的樣式也要命中");
                assert_eq!(ok(text), expect, "{path:?}：{text:?}");
                assert_eq!(ok(&format!("{cmd}\r\n{text}")), expect, "{path:?}，有回顯：{text:?}");
            }
        }
    }
}
