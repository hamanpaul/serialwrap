//! issue 361：登入流程等待的命中來源（只有步驟與規則名稱，不含視窗內容）。

/// 命中的規則。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginMatchRule {
    /// 目前視窗（BC-26）。
    Window,
    /// RX 發布邊界的視窗狀態（R361-1）。
    Boundary,
    /// READY 的 nonce 輸出行之後的 prompt 前綴（R361-2）。
    AfterNonce,
}

/// 一個登入等待的結果；`rule` 為 `None` 表示逾時。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoginMatch {
    pub step: &'static str,
    pub rule: Option<LoginMatchRule>,
    /// 本步有發布邊界因紀錄上限而未評估。
    pub publications_lost: bool,
}
