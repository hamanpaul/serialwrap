---
type: perf
scope: core
---

daemon 的正規表示式只編譯一次（0.5.3 效率計畫 C2）。0.5.0～0.5.2 的 Rust daemon 每筆命令會重編 5 次正規表示式（profile 的 prompt 2 次、`echo b > /proc/sysrq-trigger` 判定 3 次），帶 `--completion-regex` 時該樣式再重編 5 次；登入一次會重編 prompt 與 bootloader prompt 十多次；開機靜默期每收到一塊 RX 都重編 login、prompt、`boot_done_regex` 與 bootloader prompt，靜默期的 CPU 用量因此大幅上升。

- profile 的 `prompt_regex`、`login_regex`、`password_regex`、`boot_done_regex` 與 `bootloader_prompts` 在 template 建立或更換時編好，session、命令執行與登入流程共用同一份。內容相同的 template 共用；template 換掉後改用新樣式，舊樣式在不再被使用後釋放。
- `--completion-regex` 每筆命令只編一次：RPC 檢查、排入佇列、執行前檢查與完成判定共用同一份結果。
- 固定樣式（`echo b > /proc/sysrq-trigger` 判定、U-Boot 預設 bootloader prompt、檔案傳輸的固定樣式、永不命中的 `(?!)`）在行程內只編一次。
- 比對結果、錯誤碼與錯誤訊息、ReDoS 拒絕條件都不變；不合法的樣式也只編一次，各處照舊略過、回錯或改用永不命中的樣式。
- 仍會在執行期編譯的只有每次產生的樣式：READY probe 的 nonce、self-test 的標記、event 規則註冊，以及每次檔案傳輸開始時的 prompt 樣式。
