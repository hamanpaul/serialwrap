//! 單行文字的可延續比對：文字每次只在尾端增長時，不必每次都從行首重跑 regex。
//!
//! 以同一個 Python pattern 編成 Thompson NFA，逐字元推進狀態集合；每個字元的成本只與 pattern 的狀態數有關，
//! 與該行已有多長無關。只回答「有沒有比對」與「有沒有結束在行尾的比對」，不回答最左比對的範圍。
//! 含 lookaround、反向參照、條件式或 `\b` 的 pattern 無法這樣表示，由呼叫端改用一般搜尋。

use regex_automata::nfa::thompson::{Compiler, Config, State, NFA};
use regex_automata::util::primitives::StateID;

/// NFA 的大小上限；超過（例如很大的有界重複）就不提供可延續比對。
const NFA_SIZE_LIMIT: usize = 1 << 20;

/// 目前為止的文字中的比對情形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineMatch {
    /// 有任何比對（含空比對），等同 `search` 有結果。
    pub any: bool,
    /// 有比對正好結束在文字結尾。
    pub at_end: bool,
}

/// 一行文字的比對狀態。文字不得含換行。
///
/// `Clone` 複製 NFA 的共用參照與目前狀態（[`super::PyRegex::line_matcher`] 以未推進的原型複製，計畫 C2）。
#[derive(Clone)]
pub struct LineMatcher {
    nfa: NFA,
    /// 讀完前 `position` 個位元組後的狀態，尚未展開空轉移。
    frontier: Vec<StateID>,
    position: usize,
    /// 較早的位置已有比對；之後再增加文字也不會消失。
    matched: bool,
    /// 展開用的暫存：每個狀態最後一次拜訪的回合。
    visited: Vec<u64>,
    round: u64,
    stack: Vec<StateID>,
    closure: Vec<StateID>,
    work: u64,
}

impl LineMatcher {
    /// `pattern` 為 regex-syntax 語法，行尾錨點已改寫成文字結尾。
    pub(super) fn new(pattern: &str) -> Option<LineMatcher> {
        let nfa = Compiler::new()
            .configure(Config::new().nfa_size_limit(Some(NFA_SIZE_LIMIT)))
            .build(pattern)
            .ok()?;
        let states = nfa.states().len();
        Some(LineMatcher {
            nfa,
            frontier: Vec::new(),
            position: 0,
            matched: false,
            visited: vec![0; states],
            round: 0,
            stack: Vec::new(),
            closure: Vec::new(),
            work: 0,
        })
    }

    /// 換一行，或既有文字被改動：從頭開始。
    pub fn reset(&mut self) {
        self.frontier.clear();
        self.position = 0;
        self.matched = false;
    }

    /// 已讀進的位元組數。
    pub fn position(&self) -> usize {
        self.position
    }

    /// 累計拜訪過的狀態數。
    pub fn work(&self) -> u64 {
        self.work
    }

    /// 讀到 `line` 的結尾並回報比對情形。`line` 必須以先前讀過的內容開頭。
    pub fn extend(&mut self, line: &str) -> LineMatch {
        debug_assert!(!line.contains('\n') && line.is_char_boundary(self.position));
        let bytes = line.as_bytes();
        while self.position < bytes.len() {
            // 比對只能從字元邊界開始。
            if line.is_char_boundary(self.position) && self.expand(bytes, true) {
                self.matched = true;
            } else if !line.is_char_boundary(self.position) {
                self.expand(bytes, false);
            }
            self.step(bytes[self.position]);
            self.position += 1;
        }
        let at_end = self.expand(bytes, true);
        LineMatch { any: self.matched || at_end, at_end }
    }

    /// 由 `frontier`（與可選的新起點）展開空轉移到 `closure`；回傳是否已到達比對成功的狀態。
    fn expand(&mut self, bytes: &[u8], start_here: bool) -> bool {
        self.round += 1;
        self.closure.clear();
        self.stack.clear();
        self.stack.extend(self.frontier.iter().rev());
        if start_here {
            self.stack.push(self.nfa.start_anchored());
        }
        let mut matched = false;
        while let Some(id) = self.stack.pop() {
            if std::mem::replace(&mut self.visited[id.as_usize()], self.round) == self.round {
                continue;
            }
            self.work += 1;
            match self.nfa.state(id) {
                State::ByteRange { .. } | State::Sparse(_) | State::Dense(_) => self.closure.push(id),
                State::Look { look, next } => {
                    if self.nfa.look_matcher().matches(*look, bytes, self.position) {
                        self.stack.push(*next);
                    }
                }
                State::Union { alternates } => self.stack.extend(alternates.iter()),
                State::BinaryUnion { alt1, alt2 } => self.stack.extend([*alt1, *alt2]),
                State::Capture { next, .. } => self.stack.push(*next),
                State::Fail => {}
                State::Match { .. } => matched = true,
            }
        }
        matched
    }

    fn step(&mut self, byte: u8) {
        self.round += 1;
        self.frontier.clear();
        for id in &self.closure {
            let next = match self.nfa.state(*id) {
                State::ByteRange { trans } if trans.matches_byte(byte) => Some(trans.next),
                State::Sparse(sparse) => sparse.matches_byte(byte),
                State::Dense(dense) => dense.matches_byte(byte),
                _ => None,
            };
            if let Some(next) = next {
                if std::mem::replace(&mut self.visited[next.as_usize()], self.round) != self.round {
                    self.frontier.push(next);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::pyre::{compile, compile_open_ended, PyFlags};

    /// 固定種子的 xorshift。
    fn next(state: &mut u64, bound: usize) -> usize {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        (*state % bound as u64) as usize
    }

    /// 逐字元延續的結果，在每個位置都與對整行重跑 `search` 相同。
    #[test]
    fn i363_line_matcher_equals_search_at_every_position() {
        const PATTERNS: &[&str] = &[
            r"(?m)^root@t:.*# ", r".*[$#] $", r"(?m)[>#]\s*$", r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
            r"(?m)^~ # ", r"root@prplOS", r"(?mi)^(=>|cmd>) $", r"(?m)^login$", r"(?s).*", r"[>#]*", r"", r"é+#",
            r"(?i)ROOT@T:[^#]{2,5}#\Z", r"\Aroot", r"(a|b#)*# $", r"\w+@\w+:\S*[#$] ?$",
            r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
        ];
        const TOKENS: &[&str] = &[
            "root@t:", "/# ", "# ", "#", "$ ", "> ", "=> ", "CMD> ", " ", "\t", "a", "b#", "é", "é#", "~ # ", "login",
            "root@prplOS", "root@Speedport Smart 4 Typ B:/", "x7", ".", "\r", "\u{1b}[0m",
        ];
        let mut state = 0x1357_9bdf_0246_8ace;
        for pattern in PATTERNS {
            let regex = compile(pattern, PyFlags(0)).expect("測試 regex");
            // 「結束在行尾的比對」以 Python 語意的 `(?:…)\Z` 對照。
            let (flags, body) = match pattern.find(')') {
                Some(end) if pattern.starts_with("(?") && !pattern.starts_with("(?:") => pattern.split_at(end + 1),
                _ => ("", *pattern),
            };
            let ending = compile(&format!(r"{flags}(?:{body})\Z"), PyFlags(0)).expect("行尾對照 regex");
            let mut matcher = regex.line_matcher().unwrap_or_else(|| panic!("應支援：{pattern}"));
            for _ in 0..400 {
                matcher.reset();
                let mut line = String::new();
                for _ in 0..=next(&mut state, 8) {
                    for ch in TOKENS[next(&mut state, TOKENS.len())].chars() {
                        line.push(ch);
                        if next(&mut state, 3) == 0 {
                            continue;
                        }
                        let found = matcher.extend(&line);
                        assert_eq!(found.any, regex.search(&line).is_some(), "{pattern} any：{line:?}");
                        assert_eq!(found.at_end, ending.search(&line).is_some(), "{pattern} at_end：{line:?}");
                    }
                }
            }
        }
    }

    /// 每個字元的成本與行長無關。
    #[test]
    fn i363_line_matcher_work_is_linear() {
        for pattern in [r".*[$#] $", r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$"] {
            let regex = compile(pattern, PyFlags(0)).expect("測試 regex");
            let mut matcher = regex.line_matcher().expect("支援");
            let line = "#".repeat(8_192);
            for end in 1..=line.len() {
                matcher.extend(&line[..end]);
            }
            assert!(matcher.work() < 40 * line.len() as u64, "{pattern}：{}", matcher.work());
        }
    }

    /// 無法以 NFA 表示的 pattern 不提供可延續比對。
    #[test]
    fn i363_line_matcher_is_unavailable_for_lookaround_and_references() {
        for pattern in [r"a(?=b)", r"(?<!x)#", r"(a)\1", r"\broot\b"] {
            let regex = compile(pattern, PyFlags(0)).expect("測試 regex");
            assert!(regex.line_matcher().is_none(), "{pattern}");
        }
    }

    /// issue 361 去掉結尾錨點的式子不等於原 pattern，不得拿原 pattern 重新解析成逐字比對。
    #[test]
    fn i363_line_matcher_is_unavailable_for_open_ended_form() {
        let open = compile_open_ended(r".*[$#] $", PyFlags(0)).expect("測試 regex").expect("可去掉錨點");
        assert!(open.line_matcher().is_none());
        assert!(compile(r".*[$#] $", PyFlags(0)).expect("測試 regex").line_matcher().is_some());
    }
}
