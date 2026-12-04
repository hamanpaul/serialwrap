# 每命令完成條件

部分 console 持續輸出非同步 log，命令已完成卻沒有可辨識的 shell prompt。
`cmd submit --completion-regex` 讓呼叫端為單一 `line`／`background` 命令指定完成
條件；其他命令、省略此參數的呼叫與 profile 設定均維持原行為。

```bash
serialwrap cmd submit --selector COM0 \
  --cmd 'echo value; rc=$?; printf "__RUN_RC__=%s\n__RUN_END__\n" "$rc"' \
  --completion-regex '(?m)^__RUN_RC__=[0-9]+\r*\n__RUN_END__\r*$'
```

範例標記須由呼叫端替換為每次唯一的 nonce。Regex 只比對本命令送出後的新 RX，
不接受 buffer 內歷史完成標記。完成條件應同時要求行首錨定的 numeric RC 與獨立
END 行，避免 shell 回顯含有字面標記的命令被誤當成執行結果；`\r*` 可容忍板端
ONLCR 產生的多個 CR。呼叫端仍須驗證唯一 payload、BEGIN／END 與實際 RC 值，
broker 的非 partial 完成不代表 target 命令成功或測試通過。

## Rust 一般 agent 命令的 prompt 完成規則（BC-22）

適用於未指定 `completion_regex`、非 passthrough 的 `line`／`background` agent 命令。只使用本命令 TX 邊界後的有效 RX；完成、stdout 與 evidence 取自同一 snapshot，提交前重驗 epoch、profile、RX revision、human 狀態及期限。舊 prompt 不可完成新命令。

完成、裁切與學習是獨立判斷，優先序如下：

1. 同 epoch 的已知完整 prompt 字面等於尾端時，優先以其精確裁切；無 human 時無 echo 也可使用同行 suffix，保留前面的 stdout 與 NUL。
2. 完整 echo 前綴與尾 prompt 相等時可互證；只有來源完整、真實行首可證明的整段同行前綴可作 evidence。clear／修剪窗頭與截取的 suffix 不可充當行首證據；後續真實換行與完整前綴可重新學習。舊前綴與新 prompt 不同只阻止互證，不阻止下列 heuristic。
3. 保留既有安全的有 echo 純符號同行邊界。其餘依最後尚未換行的尾行，要求非空 regex match，且尾行以 `#`、`$`、`>` 或 `%` 加可選水平空白結尾。match 從行首開始可裁整個尾行；只匹配尾端符號等非行首 match，回 `done`、`partial=true` 並保留整個尾行。heuristic 本身不建立 evidence。
4. 以文字箭頭 `=>` 結尾的輸出不接受為 heuristic；尾行恰為 `=>` 加水平空白且非空 match 涵蓋整個箭頭時可完成。`=>` 在 cwd 或尾行內部、末尾為其他 prompt 符號時不因箭頭否決。

完整命令緊接換行、原始起點等於 TX 邊界、TX 後 RX 未遺失、起點及命令窗口無 human 訊號時，stdout 可採 **TX 邊界 echo 假設**剝除首行；這是假設而非行首證明，不參與互證、學習、候選分類或 recovery。只遺失 TX 前前綴不因此設 partial；TX 後必要 RX 遺失則保留內容並設 partial。未證明的命令樣式內容若被保留，也設 partial。裝置不回顯而首行輸出恰等於命令，或 TX 後到達的非同步資料恰等於命令時，該行可能被誤剝；rc.1 與 Python 0.4.x 也有此限制。

human pending、submit 在途、in-flight 或 raw 半行不能被 heuristic 當成乾淨 echo；無自身 echo 且 human 在途時不以 heuristic 完成。已有可證明自身 echo 的精確路徑仍依既有資格處理。有效候選受 human 或結尾條件否決時，等待期限並回 `PROMPT_TIMEOUT`、`partial=true`、`recovery_action=NONE`，不把它當無候選送救援；完全無候選時沿既有 recovery，結果依設定與狀態而異。過期或截止後的 snapshot 不得補成正常成功。

例子（`P` 是已知完整 prompt，假設無額外 human 訊號，實際 stdout 仍受 echo 來源及 RX 修剪影響）：

| 情況 | RX／條件 | 結果 |
|---|---|---|
| `cd` 改 cwd | 舊 prompt `root@t:/# ` 後送 `cd /tmp`，echo 後尾端 `root@t:/tmp# `；新尾行符合 profile regex | 可依尾行 heuristic 完成；舊前綴不同不建立互證 evidence |
| 無 echo | `abcroot@t:/# ` 尾端恰為已知完整 `P` | 精確裁掉 `P`，保留 `abc` |
| 符號 suffix | 無已知完整字面，尾行 `root@t:/# `，regex 只匹配 `# ` | `done`、`partial=true`，保留整個尾行 |
| human 在途 | 無自身 echo，收到 `P`；human 訊號持續到期限 | 不因 prompt 解除保護；逾時 uncertain，不送救援鍵 |
| 提早完成 | 尚未完成的命令輸出尾行恰好像符合規則的 prompt | 可能立即 `done`；後來 RX 不回填已提交結果 |

prompt 後緊接非同步輸出，使 prompt 不再位於可用的開放尾端時，可能逾時；先收到並已提交 prompt 後的 RX 不會回填。新 prompt 不符合 profile regex、又無可用字面或明示完成條件時仍可能逾時。若要取得更可靠的命令專屬條件，考慮下方 `--completion-regex` 與唯一 nonce；仍須由呼叫端驗證結果。

## WAL 查證

以 `serialwrap log tail-raw --selector COM0 --from-seq 0 --limit 200` 從適當游標分頁，依外層 `cmd_id` 找 `dir=META`、`meta.event=command_prompt_decision`；此記號只在一般 agent evaluator 採納成功 snapshot 時寫入，不是所有 timeout 或 producer 命令都有。以記號的 `meta.wal_after_seq` 與 `meta.wal_through_seq` 查同 COM 的 `(wal_after_seq, wal_through_seq]`，將該範圍 RX 的 `payload_b64` 解碼；RX 本身沒有 `cmd_id`，不可單憑 cmd_id 搜 RX。若 `truncated=true`，依最後 `seq` 翻頁；輪替後也要涵蓋歸檔。META 另有 `method`、`heuristic`、`boundary_proven`、`reasons`、`partial`；`tx_boundary_echo_assumed` 表示實際用了該假設，並帶 `heuristic=true`、`boundary_proven=false`。META 本身不記命令、prompt 或 stdout 原文，mirror 格式不變。

WAL 寫入為 best effort，失敗時沿既有健康與 loss 回報；輪替、遺失與查詢分頁都可能使證據不足。秘密依既有規則遮罩，不能保證 raw log 含完整未遮罩輸出。

## CLI／RPC／結果契約

- CLI：`cmd submit --completion-regex <pattern>`。
- RPC：`command.submit` 的可選 `completion_regex` 字串；省略／null 使用 profile
  prompt。
- 檢查：最多 1024 UTF-8 bytes、可用 Python `re` 編譯、非空且不匹配空串。
  CLI、RPC、arbiter 與直接 `execute_command` 均於排隊／UART TX 前拒絕無效值，
  錯誤碼為 `INVALID_COMPLETION_REGEX`。
- `command.get.command.completion_regex` 保留指定值，未指定為 null。正常命令
  執行前的 WAL META 帶 `event: command_completion`、`completion_regex` 與 cmd_id。
- 等待完成改用此 regex；stdout 擷取仍使用 profile prompt，但僅裁切完成標記
  之後的 prompt。前置 prompt／echo redraw 不會裁掉其後的 producer 結果，完成
  標記保留於 stdout。
  超時、partial、recovery 與結果擷取保留既有語意。
- `reboot`／精確 SysRq reboot 仍優先走既有 recovery；此參數不取代開機／READY
  驗證。Interactive 流程仍使用自己的 lease／按鍵契約。

既有未指定參數的七參數 arbiter callback 維持相容；只有指定完成 regex 時才透過
新增的可選 keyword 傳到 execute。

## Passthrough 完成條件（SC-35）

`platform=passthrough` 的 session（含 `others-template`）一經 explicit target、`session pin`
或 sticky 選定，attach 時不 login、不送 `ready_probe`，停在 `ATTACHED`（零 TX）；連續 30 秒
沒有 RX 自動升 `READY`，之後才可下 `line`／`background` 命令。動態偵測（僅在沒有 template
匹配時才選中 passthrough）與 `fallback` session 的每次 re-attach 仍會先由獨立的 PROBE bridge
送一個 `\n` 偵測探測；要避免請 pin 該 profile 或使用 explicit target。passthrough 命令的完成條件依序判定：

1. 有 `completion_regex`（`cmd submit --completion-regex`）→ 以該 regex 完成，即上
   方的 producer 完成條件。
2. 否則 profile 的 `prompt_regex` 通過 `valid_completion_regex`（可編譯、非空、不匹配
   空字串）→ 以 prompt 完成。
3. 前兩層皆無可用條件（如 `others-template` 的 `.*`），或已指定的 regex／prompt 始終未命中 → 沿用既有等待迴圈：有新 RX 就續等；連續
   `min(timeout_s, 30)` 秒沒有新 RX，或達到 effective timeout 即停，回傳

   ```json
   {"ok": false, "error_code": "PROMPT_TIMEOUT", "partial": true, "recovery_action": "NONE"}
   ```

   已擷取的 RX（經 `clean_text`）保留在 background capture chunks，應以 `command.result_tail`（`serialwrap cmd result-tail --cmd-id`）讀回；`command.get` 的 `stdout` 為空，不含此段輸出。

passthrough 未命中完成條件時，不送 Ctrl-C（`\x03`）與 Ctrl-D（`\x04`）、不轉
`ATTACHED`、不 force recover，session 維持 `READY`；`reboot` 命令不套用特例。
`file push`／`file pull` 對 passthrough（任何 state）回 `PROFILE_NOT_COMMAND_CAPABLE`
且零 TX。`mode=interactive` 行為不變，仍使用 lease 與按鍵契約。

建議：console 不送 prompt 時，每次 `cmd submit` 都帶 `--completion-regex`，不要依賴第 3
層的逾時判定。

## 回歸驗證範圍

PTY 測試使用 producer 先回顯命令、再輸出 numeric RC／END 並刻意不送 shell
prompt，驗證 line／background 非 partial 完成與完整 stdout。另覆蓋 echo-only、
歷史 marker、無效 regex 零 TX、預設 prompt、CLI→RPC→queue→execute 傳遞、結果
metadata、前置 prompt 不截斷 stdout 與 reboot 不覆寫。此 broker 行為可由 pytest
覆蓋；Cargo 與 RPC 覆蓋 `=> ` 分段輸出、無換行 `abc`、NUL、短／未知 prompt、
READY／echo 前綴證據來源、clear 失效與 RX 修剪 partial。產品 rootfs／factory
reset 的真機時序由獨立 TestPilot ST-06 case 驗證。
