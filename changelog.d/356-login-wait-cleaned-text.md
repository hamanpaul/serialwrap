---
type: change
scope: login
---

Rust 登入流程的每一個 regex 等待（prompt、login、password、post_login_cmd 後、READY 的 nonce 與 prompt、console unlock）改為先比起點之後視窗文字經 `clean_text` 清理後的結果，再比原文，任一命中即命中（issue 356，BC-26，0.5.2 起；Python 0.4.x 只比原文）：自訂 profile 的 `[ \t]*$` 收尾可比到 CRLF／CRCRLF 行尾；以多行模式（`(?m)`）行尾錨定的 regex，在 prompt 或 login 提示後換行接 log 時不再錯過（issue 361 的一部分）。非多行的 `$`（例如出貨 shell 範本 `.*[$#] $`）只認視窗尾端，以及 log 接在 prompt 同一行的情況，仍會錯過（本條單獨的限制；同版的 BC-31～BC-33 另行處理，見各條）。副作用：清理後的比對對象是整段等待視窗，行尾錨定的 regex 會命中其中任一完整行，READY probe 前已印出的 prompt 行可滿足 READY 的 prompt 步驟，送 post_login_cmd 前的 CLI prompt 行可滿足其後的等待。新增 `RxShared::wait_for_regex_cleaned_first_cancellable`（只給登入流程用，file transfer 的等待不變）與 `crates/sw-core/tests/i356_login_wait_cleaned.rs`；`login_fsm_full` 以 `BC26_DIVERGENT_ROWS` 登記與 golden 不同的 `login_fsm_scenarios:046`（虛擬耗時 15.0 秒變 0.0 秒，結果與 TX 序列不變）。
