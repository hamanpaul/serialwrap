//! 一筆命令何時算做完：看到它自己印出的結果標記（`docs/design-file-transfer.md`「每筆命令何時算做完」）。
//!
//! 標記在命令文字裡是拆開寫的，所以回顯裡看不到完整的標記，只有命令執行之後才會出現；成功與失敗都會印。工具探測、chunk、
//! md5、mv、清理與 pull 本體都用本模組判定，prompt 與回顯不參與。讀 checksum 時，輸出從哪裡到哪裡也只由
//! [`checksum_output`] 決定。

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

    /// `text` 裡完整的標記，依序為 `(開始, 結束, 是否成功)`。
    fn complete(self, text: &str) -> impl Iterator<Item = (usize, usize, bool)> + '_ {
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
    marks: Vec<(Mark, bool)>,
    /// 讀 checksum 的命令：這次傳輸的 id。看得到它的標記時只看 [`checksum_output`]，不看 `marks`。
    checksum_id: Option<String>,
}

const CHECKSUM: Mark = Mark::Status("SW_XFER_MD5_");

/// 讀 checksum 的命令（[`super::templates::checksum_command`]）自己的輸出 → `(它在 text 裡的開始, 結果標記)`；看不到這次傳輸
/// 的標記時為 `None`。
///
/// 輸出從這次傳輸的標記之後開始，只有 `md5sum` 讀 stdin 的內容與結果標記，不會有檔名。所以第一個完整的結果標記就是結果，前後
/// 直接接任何文字都算；`md5sum` 沒有輸出，或輸出的結尾沒有換行時，它本來就不在行首。
pub fn checksum_output(text: &str, id: &str) -> Option<(usize, Option<Found>)> {
    let mark = checksum_mark(id);
    let from = text.find(&mark)? + mark.len();
    let found = CHECKSUM.complete(&text[from..]).next();
    Some((from, found.map(|(start, end, ok)| Found { mark: 0, ok, start: from + start, end: from + end })))
}

impl ResultMarks {
    pub fn new(cmd: &str, marks: &[Mark]) -> Self {
        let in_cmd = |mark: Mark| mark.complete(cmd).next().is_some();
        ResultMarks { marks: marks.iter().map(|mark| (*mark, in_cmd(*mark))).collect(), checksum_id: None }
    }

    /// 讀 checksum 的命令（[`super::templates::checksum_command`]）的結果標記。
    ///
    /// 看得到完整的結果標記，卻看不到這次傳輸的標記，表示後者被 log 切斷了：命令已經做完，不必再等。檔名就含有完整的結果
    /// 標記時不能這樣推論，看到的可能只是回顯或錯誤訊息裡的檔名，所以只認 [`checksum_output`]。
    pub fn checksum(cmd: &str, id: &str) -> Self {
        let mut marks = Self::new(cmd, &[CHECKSUM]);
        marks.marks.retain(|(_, in_cmd)| !in_cmd);
        marks.checksum_id = Some(id.to_string());
        marks
    }

    /// `text`（這筆命令送出之後的 RX）中最先出現的結果標記；可以接在沒有換行的 log 後面，後面也可以直接接 log。
    pub fn find(&self, text: &str) -> Option<Found> {
        if let Some((_, found)) = self.checksum_id.as_ref().and_then(|id| checksum_output(text, id)) {
            return found;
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

    /// 讀 checksum：這次傳輸的標記之後，第一個完整的標記就是結果。檔名含有完整的標記時，在那之前看到的都可能是檔名。
    #[test]
    fn checksum_result_is_the_first_mark_after_the_transfer_mark() {
        let id = "ft-0123abcd";
        let own = [
            ("SW_ft-0123abcd=SW_XFER_MD5_43\r\n", Some(false)),
            ("SW_ft-0123abcd=SW_XFER_MD5_43", Some(false)),
            ("log SW_ft-0123abcd=SW_XFER_MD5_169[ 1.2] usb\n", Some(false)),
            ("SW_ft-0123abcd=0123  -\r\nSW_XFER_MD5_42\r\n", Some(true)),
            ("SW_ft-0123abcd=0123SW_XFER_MD5_42", Some(true)),
            ("SW_ft-0123abcd=0123  -\r\n[ 1.2] SW_XFER_MD5_42[ 1.3] usb", Some(true)),
            ("SW_ft-0123abcd=x: SW_XFER_MD5_MODE=1\r\n0123  -\r\nSW_XFER_MD5_42\r\n", Some(true)),
            ("a\r\nSW_XFER_MD5_43\r\nSW_ft-0123abcd=0123  -\r\nSW_XFER_MD5_42\r\n", Some(true)),
            // 結果標記還沒到：之前的不算。
            ("SW_ft-0123abcd=0123  -\r\n", None),
            ("SW_XFER_MD5_42\r\nSW_ft-0123abcd=0123  -\r\nSW_XFER_MD5_4", None),
        ];
        // `(看不到這次傳輸的標記, 命令文字沒有完整的標記時)`；命令文字有的話一律不算。
        let broken = [
            ("SW_ft-0123abce=SW_XFER_MD5_42\r\n", Some(true)),
            ("SW_ft-01[ 1.2] usb\r\n23abcd=0123  -\r\nSW_XFER_MD5_42\r\n", Some(true)),
            ("sh: can't open /tmp/SW_XFER_MD5_42\r\n", Some(true)),
            ("a\r\nSW_XFER_MD5_42\r\nb", Some(true)),
            ("SW_XFER_MD5_4", None),
            ("", None),
        ];
        for (path, named) in [("/tmp/a", false), ("/tmp/SW_XFER_MD5_42", true), ("/tmp/a\nSW_XFER_MD5_42\nb", true)] {
            let cmd = super::super::templates::checksum_command(path, id);
            let marks = ResultMarks::checksum(&cmd, id);
            let ok = |text: &str| marks.find(text).map(|found| found.ok);
            assert_eq!(ok(&cmd), None, "回顯");
            for (text, expect) in own {
                assert_eq!(ok(text), expect, "{path:?}：{text:?}");
                assert_eq!(ok(&format!("{cmd}\r\n{text}")), expect, "{path:?}，有回顯：{text:?}");
            }
            for (text, expect) in broken {
                assert_eq!(ok(text), expect.filter(|_| !named), "{path:?}：{text:?}");
            }
        }
    }
}
