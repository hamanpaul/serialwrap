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

適用於未指定 `completion_regex`、非 passthrough 的 `line`／`background` agent 命令。只使用本命令 TX 邊界後的有效 RX；完成、stdout 與 evidence 取自同一 snapshot，提交前重驗 epoch、profile、RX revision、human 狀態及期限。舊 prompt 不可完成新命令。下方的靜置觀察期（Q）與飢餓上限（C）只適用其中的 `line` 命令，`background` 不等待；0.5.1 產品不啟用靜置（Q＝0），0.5.2 起啟用。

### 靜置觀察期（Q）與飢餓上限（C）

**Rust 0.5.2 起啟用（BC-30，issue 363，擁有者決定 2026-12-18）**：Q 採下列公式值，並加上飢餓上限 C。0.5.1 產品不啟用（Q＝0，所有鮑率），prompt 符合完成規則時在該次判定即完成。只有 Q 而沒有 C 時，console 持續印 log、間隔短於 Q（115200 約 55.6 ms）會讓每次新的 RX 都重新起算靜置，每筆 `line` 命令都等滿期限並回 `PROMPT_TIMEOUT`＋partial；C 就是為了避免這種情況。其餘完成判定規則（已知字面與 evidence、symbol／regex heuristic、`=>` 結尾不算 prompt、human 保護、中間候選、期限優先與 recovery）不變。

一般 agent `line` 命令以 profile prompt 完成時，prompt 只是候選：須在命令 TX 完整送出，或最後一次非空 raw RX／資料發布之後（取較晚者）再靜置 Q，才做正常完成。期間出現新的 RX（含 ANSI、NUL 與被遮罩資料）或資料發布，先前的靜置與判定即失效並重新起算；已讀到但尚未發布到視窗的 raw RX 不以舊快照採用，發布後依發布時間重新起算。Q 由該 session 的 `UartProfile` 計算：

```text
每字元位元數 = 1（起始）+ 資料位元數 + 同位位元數（無為 0，有為 1）+ 整數停止位元數
Q_ns = 50_000_000 + floor(64 × 每字元位元數 × 1_000_000_000 / 鮑率)
```

全程飽和運算，鮑率為 0 或無法取得時第二項為 0（Q＝50 ms）。8N1 在 115200、38400、9600 分別為 55,555,555、66,666,666、116,666,666 ns。Q 在每個連線世代建立命令執行器時，依當時 session 的 UART profile 計算一次並沿用至該世代結束；profile 只能在沒有連線世代時套用（有連線世代、排空或開埠中的 `SetProfile` 回 `SESSION_RECOVERING`），所以重新 attach、重新開埠與換 profile 都產生新世代並重算。50 ms 涵蓋觀測到的主機晚讀，64 是 USB 最大封包位元組數；兩者是擁有者同意試行的常數，**不提供** profile、CLI、RPC 或環境變數設定（測試專用的 Q 覆寫只存在於 `test-fakes` 建置）。

**飢餓上限 C**：固定 500 ms，且不小於 2Q（鮑率約 3200 以下時由 2Q 決定），同樣不可設定。

- 本命令 TX 邊界之後，第一個合格候選出現在已發布批次的時刻記為 t_c，之後出現的候選不重設。t_c 以 RX 發布的時刻為準，與 daemon 當時多忙無關。
- 靜置滿過一次 Q、當時沒有合格候選，而且輸出停在完整行時，t_c 作廢，之後的候選重新起算。例如命令 echo 剛好在 `2>` 之後被切成兩次讀取，前半會短暫像 prompt；補完並安靜滿 Q 之後，它不再影響後面的判定。停在半行時不作廢。
- 靜置一直被新的 RX 重置時，t_c＋C 之後第一個可採用的快照照 Q＝0 的分類採用，取當下最新的候選。那一刻視窗若停在還沒換行的半行 log，就等下一個可採用的快照。
- **輸出不停、視窗一直停在半行時（BC-54，issue 474，1.0.0 之後的版本起）**：上一條要等讀取剛好停在換行，輸出不停時可能一直等不到，命令其實已經結束卻等到期限。因此另外看「shell 收到本命令之後，行首就是 READY 時學到的完整 prompt 字面」的那一行（例如 `root@prplOS:/# 1 FFFF…`）：這行換行後再過 C，第一次收到換行時，就以截到該換行為止的內容採用（有多行時取最新一行），結果為 `done`、`partial=true`，其後的半行不進 stdout。判定期間又收到新資料不影響採用。這一批剛好停在換行時也照這條採用。
  - 中間只要靜置滿 Q 就重新起算，所以停在還沒換行的詢問（`Continue [y/N]? `）時不會採用，照原本的規則等到期限。
  - 只認學到的完整字面：只有寬鬆 regex、字面不在行首、字面後面是本命令的回顯（重畫，含折行），都不適用；純符號 prompt（`# `、`~ # `）不當成完整字面學習，所以也不適用。
  - 「shell 收到本命令」是指同一行上先有這個 prompt、後面接著完整的命令回顯：送出時主控台就停在 prompt，或 shell 之後重畫了整筆命令（後面沒有別的字；有的話可能是另一筆開頭相同的命令）。沒有看到時不適用，因為之後出現的 prompt 可能是上一筆命令晚到的。主控台沒有回顯、送出時 prompt 後面已有別的輸出，或回顯被打斷（例如背景程式仍在大量輸出時接著下一筆命令）都屬於這種情況，照原本的規則等到期限。
  - 滿 C 之後不再有換行，或輸出太多、已把命令回顯或 prompt 擠出 RX 視窗時，也照原本的規則。
- 以上限採用時，decision META 的 `reasons` 帶 `quiet_starved`；滿 Q 採用者不帶。
- 除了 BC-54 那一條，所有 prompt 形狀同一套規則，包括純符號 prompt（例如 `~ # `）與沒有學到字面的寬鬆 regex。
- 上限不解除任何否決：human 訊號、`=>` 結尾、舊 prompt、期限優先都照舊。

已知代價：

- 平時每筆 `line` 命令比 0.5.1 多等一個 Q。
- 持續印 log（間隔短於 Q）時，每筆命令約多 C 的延遲。
- 這時 prompt 後面已累積了 log，結果多為 `done`、`partial=true`，stdout 夾帶 prompt 之後到達的 log 行。META 的 `quiet_starved` 只表示「以上限採用」，不能分辨命令已正確結束但夾帶 log，還是輸出仍在進行就提早完成；要確認請看 raw log，或改用 `--completion-regex` 與唯一 nonce。
- 輸出持續超過 C、且中途有 prompt 樣式的行時，仍會提早完成。行首是完整 prompt 字面的行（例如 `cat` 一份含同一個 prompt 的終端紀錄）一定會提早完成；其他樣式要看讀取是否剛好停在換行。
- 期限早於 t_c＋C 時不會以上限完成，仍照期限結算；在持續印 log 的 console 上，`timeout_s` 要大於命令本身的時間加 C。
- 持續印 log 的 console 上，以 Ctrl-U 清掉半行之後的第一筆命令可能等滿期限（板子不重印 prompt 時，human 訊號要到逾時才消除）。要避開，可改送 Ctrl-C 並等 prompt 出現。

Q 與 C 在本節只套用在 agent `line` 命令的完成判定。Rust 0.5.3 起（issue 415，BC-27 擴充），人機仲裁閘門的 human 行結案與 BC-22 `pending_human` 的結清也套用同一組 Q 與 C（見下方[human 行在途時的 agent 命令](#human-行在途時的-agent-命令)的「何時結束」）；0.5.2 在 RX 發布當下結案，不等 Q 也不等 C。

- **適用範圍**（Q 與 C 相同）：未指定 `completion_regex`、非 passthrough、非 reboot 的一般 agent `line` 命令。`background`、指定 `completion_regex`、login／ready probe、self-test、recover、檔案傳輸、passthrough、interactive 與 reboot 不加這項等待，維持各自既有的完成出口。
- **期限優先**：命令期限與 Q 或 t_c＋C 同時到達時算期限到。期限當下只分類並擷取 partial，不補成正常成功：已有合格候選但未滿 Q 時回 `PROMPT_TIMEOUT`、`partial=true`、`recovery_action=NONE`，不送救援鍵，session 維持 `READY`，其他 agent 排隊中的命令不受影響。期限正好停在半行 log、快照本身認不出候選時，只要 t_c 仍有效且候選還在，結果相同，stdout 移除 prompt、保留其後已到達的內容。「候選還在」指下列任一成立：截到最後一個完整行再判定仍有合格候選；或 t_c 那次的候選所在行（不是命令 echo）現在仍以同一個候選字面開頭。兩者都不成立（候選已被後續輸出推翻，或已被 RX 視窗裁掉），以及從來沒有候選時，沿用原本的 recovery，真正卡住的命令仍會收到救援鍵。被 human 訊號或 `=>` 否決者不算候選。短於 Q 的 silence cutoff 不得提前結束觀察（絕對期限仍優先）；silence cutoff 早於絕對期限到期時，套用同一條規則。
- **採用前重驗**：判定被採用前，在同一臨界區重新檢查 RX 活動世代、視窗 revision、epoch、profile revision、human 狀態、raw 發布在途狀態、期限與這筆命令是否已中止；前七項任一改變，舊判定不提交、不寫 decision META、不學 prompt evidence，並依新狀態重新判定。例外：BC-54 以截到換行的內容採用時，新到或還在發布途中的 RX 不影響換行以前的內容，所以不看 RX 活動世代、視窗 revision 與 raw 發布在途狀態；其餘各項照舊。
- **已中止的命令**：命令被 `command.cancel`、detach、`device.release` 或停止序的排空（phase1／drain）中止（授權已撤銷、連線世代已失效，或命令紀錄已是終態）後，舊的靜置等待者之後越過 Q 或期限，其判定視為過期：不寫 decision META、不學 prompt evidence、不改命令紀錄；等待者照原時機結束，前景槽的釋放時機不變（被取消的執行中命令仍於 Q、飢餓上限或期限後釋放）。判定已經採用、META 已寫出之後才中止者，記號保留，命令終態沿用既有的 canceled／`COMMAND_ABORTED_IN_FLIGHT` 語意。單純的停機凍結不算中止：停止序步驟 1a 的 `begin_shutdown` 只凍結 TX fence（不再接受新 TX）並沖刷尚未啟動的命令，不終止目前前景工作，所以凍結之後、排空之前越過 Q 或期限的命令照常結案（`done` 或 `PROMPT_TIMEOUT`）、照常寫 decision META（越過 Q 採用者並學 prompt evidence；期限出口不學 evidence，與未中止時相同）；要到排空使連線世代失效，之後才越過者才算已中止。
- **中間候選**：沒有 human 訊號時，靜置後（或以飢餓上限採用時）也可接受 prompt 之後只有完整行的中間候選。有相等的已知完整字面時只移除該字面、其後各行保留在 stdout；只有 regex 時整個候選行與其後內容都保留。結果為 `done`、`partial=true`，不學 evidence。prompt 後面若還有尚未換行的內容，不屬於中間候選。
- **控制事件不被阻塞**：靜置等待期間，human 輸入、裝置移除（detach）、`device.release`、manager 停止排空（daemon 停止序的 manager 部分）、`session.list` 與 `command.cancel` 都照常處理，不需等到 Q 或期限（經真 Service／RPC 路徑驗證）。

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
| 提早完成 | 尚未完成的命令輸出尾行恰好像符合規則的 prompt，之後停頓滿 Q | 可能提早 `done`（0.5.1 沒有 Q，在該次判定即可能提早；`partial` 視候選種類；TX 之後的 RX 有遺失或保留未證明的命令樣式前綴時仍為 `true`）；後來 RX 不回填已提交結果 |

prompt 後的完整非同步行可由上述中間候選保留；未完成的尾行仍可能使結果逾時。先收到並已提交 prompt 後的 RX 不會回填。新 prompt 不符合 profile regex、又無可用字面或明示完成條件時仍可能逾時。若要取得更可靠的命令專屬條件，考慮下方 `--completion-regex` 與唯一 nonce；仍須由呼叫端驗證結果。

### 已知限制與量測範圍

- **提早完成**：命令輸出中途出現符合 prompt 的內容（`cat` 之類印出 prompt 樣式內容）時，可能提早完成（`done`；`partial` 視候選種類：中間候選與保留整個尾行的 regex 候選為 `true`，已知字面或行首 regex 裁切者為 `false`（但 TX 之後的 RX 有遺失，或保留了未證明的命令樣式前綴時仍為 `true`）），後續輸出不回填。這與 0.4.x、rc.1 同類，但範圍略大：rc.2 起有中間候選，prompt 樣式行之後全是完整行時，即使該行不是尾行，也可能以 `done`、`partial=true` 完成（rc.1 只在該行恰為尾行時完成）。0.5.2 起須在該行之後停頓滿 Q，或輸出在該行之後持續超過飢餓上限 C，才會提早完成；0.5.1 沒有 Q，在該次判定即完成。decision META 與 raw log 可查證。要避開請改用 `--completion-regex` 與唯一 nonce。
- **`background` 命令的 prompt 後面黏著 log（Rust 0.5.4 起，issue 458）**：console 持續印 log 時，prompt 可能和下一行 log 落在同一行（例如 `root@t:~# [ 5.0] eth0: link up`）。`background` 命令執行期間不採用這種中間候選，以免提早結束擷取，所以會等到期限；期限到時（或 RX 靜默超過 `min(timeout_s, 30 秒)` 時），若這種 prompt 仍在 RX 視窗內，就回 `PROMPT_TIMEOUT`、`partial=true`、`recovery_action=NONE`，不送救援鍵，session 維持 `READY`。先前會送 Ctrl-C 並轉 `ATTACHED`，log 不停時一直停在那裡。需要準時得知完成時，改用 `--completion-regex` 與唯一 nonce。期限到時輸出停在半行，沿用原有的逾時判定，通常會送 Ctrl-C：半行可能是未換行的詢問（例如 `Continue [y/N]? `），無法和剛收到一半的 log 區分。prompt 之後又印了超過視窗上限（131,072 字元）的 log 而被裁掉時，仍照舊救援。輸出中途印出 prompt 樣式的行、但命令其實還在執行時，同樣不會救援，需自行送 Ctrl-C 或 `session recover`（`line` 命令也是如此）。
- **命令逾時且沒看到 prompt**：板上的程式可能還在執行並等待輸入，所以救援失敗後不會在 log 不停時自動送 Enter 重探；要等 RX 靜默 3 秒，或手動 `session recover`。
- **輸出極端時不救援（0.5.2 起，C-1b）**：期限結算前補檢查積壓輸出的工作量有固定上限。一般輸出都檢查得完；可能檢查不完的是很長、不換行、每次讀取都停在 prompt 符號附近，或不斷以 `\r` 改寫的行，尤其 `prompt_regex` 含 lookaround、反向參照、條件式或 `\b` 時。此時無法確定有沒有合格候選，只要連線沒有重建，一律回 `PROMPT_TIMEOUT`、`partial=true`、`recovery_action=NONE`，stdout 完整保留，不送救援鍵、不沖佇列；命令若真的卡住，這次不會自動救援，需自行送 Ctrl-C 或 `session recover`。檢查得完的輸出不受影響。
- **1.5 stop bits**：`UartProfile.stop_bits` 是整數，YAML 的 `1.5` 在載入時已被截斷；Q 照載入後的整數值計算，不改設定格式與載入行為。1.5 stop bits 只出現在 5 data bits 的少見設定，此情形 Q 的字元時間略有低估。
- **量測範圍**：Q 的兩個常數只依據一台 Windows 主機高負載下約 17.6 分鐘的連續輸出，晶片為 115200 的 CP210x 與 38400 的 CH340；CH340 在 115200、FTDI、Linux／WSL usbip 路徑沒有實測。
- **驗證範圍**：靜置與飢餓上限以 Linux 的 ActorRig（注入時鐘）與真 Service／RPC 測試驗證，產品值以產品 rig 與 e2e 驗證；Windows 原生 COM、實體 UART 與 Stage 3 的真機時序尚未驗證。

## human 行在途時的 agent 命令

本節為 BC-27、issue 364 的人機仲裁閘門，以及 issue 264 的半行閘門，**只適用 Rust 0.5.2 起**；Python 0.4.x 沒有這個閘門，agent 命令照舊立即送出（human 打到一半的半行照舊會和 agent 命令黏成同一行）。passthrough session 不設閘門。閘門在「human 行在途」或「半行在途」任一成立時關閉；本節以下所說的等待、期限、忙碌與卡住，對兩者一體適用。

- **何時算「human 行在途」**：raw owner console（第一個 human console）或其 DeferredBuffer 回放的 human TX 被 UART 接受時（寫入結果不明也視為已接受，fail closed）開啟 human 行。當下沒有在途行時，該次 TX 有幾個行終止符就開幾條（CR、LF 各算一條，相鄰的 CR LF 只算一條）；已有在途行時，後續 TX 的終止符不再加計。line-buffer console 送出的整行、agent 命令、`interactive_send`、救援鍵與登入 TX 都不開 human 行；沒有終止符的半行不開 human 行，改由下面的「半行」規則管理。
- **何時結束**：開行 TX 的邊界之後，批 0 prompt 候選分類器每找到一個 prompt 候選就依序關閉一條（尾端候選，或之後只跟著完整行的中間候選；prompt 不必是最後一行）；在 RX 發布時判定，同一個候選不會關閉兩條。邊界所在的那一行只有在邊界位於行首，或同一行邊界之前的內容本身就是 prompt 候選時才採候選。連線世代變更（detach、重新 attach、release、flash、reboot 失效）、登入／READY 再確認成功、明示 `session recover`（含 force），以及與 DeferredBuffer 失效（BC-02）同一事件時，所有在途行歸零；console 離線不算結束。BC-22 的 pending_human 也改以同一個分類器、在同一時點結清（取代「尾行從行首完整符合 prompt_regex」）。
- **結案觀察（Rust 0.5.3 起，issue 415，BC-27 擴充）**：0.5.2 在候選發布當下就結案；0.5.3 起只有最後一條在途行改為觀察：候選足以關閉它時先不結案，`現在 ≥ 最近一批 RX 的到達時刻＋Q`，或 `現在 ≥ 首個足夠的候選所在批的發布時刻＋C`，才結案（Q、C 與上方 line 命令同一組，依 session 的 UART 設定）。觀察期間每批 RX 都重算靜置起點並以同一個分類器重新分類；重新分類後候選不足（例如 prompt 之後同一行接著出現文字，或換行後出現未完成的行）時回到一般的關閉狀態，之後的 RX 再分類為足夠時接著觀察，只要相鄰 RX 批次間隔都小於 Q，C 起點不重設。同批「prompt＋未完成文字」視同該批已足夠過，C 從該批發布時刻起算。候選不足期間若曾靜置滿 Q（相鄰兩批間隔 ≥ Q），輸出不再連續，下一個足夠候選以它自己那批的發布時刻重新起算 C，並重新等滿 Q；不足期間其餘批次不提前起算。human 行與 BC-22 `pending_human` 共用這份邏輯。一次送多行時，最後一條以外的行仍在候選當下關閉，只有最後一條要觀察，不是各等一次。觀察期間閘門維持關閉、不算卡住、不判到期；有命令等待時計時器排在觀察的到期時刻，原期限（W、Cmax）落在觀察期內的命令延到結案（開閘）或重新分類（候選不足時已過期限者立即到期）的時刻處理。BC-22 `pending_human` 以同一時機結清，human 狀態事件 `PromptSettled` 的時間是到期時刻（不是處理當下），所以處理延遲不改變它與 agent 命令完成判定的先後。觀察中 human 又按 Enter 送出新的一行時，觀察中的那條先結案、新的一行接著讓閘門保持關閉。連線結束（detach、release、flash、停止）或換了連線時，觀察一起作廢，不以舊連線的 prompt 結案；其他歸零事件（登入／READY 再確認成功、recover、DeferredBuffer 失效）清掉 human 行的觀察，`pending_human` 本身照 BC-22 不因此結清，其觀察保留到結清或作廢。刻意的代價：human 命令結束後，排隊中的 agent 命令多等 Q（115200 bps 約 56 ms）；human 的輸出持續（間隔短於 Q）時，多等到 C。沒有在途 human 行、也沒有 `pending_human` 時，RX 路徑不多做事。
- **何時算「半行在途」（issue 264）**：raw owner console 或其 DeferredBuffer 回放的 human TX 被 UART 接受時（寫入結果不明也視為已接受），若最後一個清行位元組（CR、LF、Ctrl-U）之後還有其他位元組，就開啟或延續半行：human 已打、但還沒按 Enter 的字早已送到板子，agent 命令若此時送出會被板子接在後面當成同一行執行。半行與 BC-22 完成判定共用同一個狀態（`human_raw_line_open`），沒有第二份半行狀態。line-buffer console 的整行、agent 命令、`interactive_send`、救援鍵與登入 TX 都不開半行。沒有 human 行、只有半行時，稽核 META 的 `human_client_id` 為開啟半行的 console client。
- **半行何時結束**，共五種：
  1. **Enter 或 Ctrl-U**：CR、LF、Ctrl-U（0x15）都是清行位元組。一次 human TX 中最後一個清行位元組之後沒有其他位元組，半行就結束；後面還有位元組（例如 `abc` Ctrl-U `d`），半行仍在途。CR／LF 另照上一點開啟 human 行。
  2. **Ctrl-U 立即生效**：不必等任何 RX，TX 被 UART 接受時就結束。
  3. **Ctrl-C 之後出現 prompt**：Ctrl-C（0x03）本身不結束半行；該次 TX 邊界之後出現 prompt 候選（與 human 行結案同一個批 0 分類器、同一次判定，可以是同一個候選）時才結束。在那之前 human 又送出其他按鍵，這次 Ctrl-C 就作廢，半行照一般半行處理。乾淨 prompt 上單獨按 Ctrl-C 也照這一條。
  4. **程式執行中按的鍵**（OD-126）：送出時已有 human 行在途（包括同一次 TX 前面就按了 Enter）的按鍵，視為給執行中程式的輸入（例如 `less` 裡按的 `q`）。在途 human 行因 prompt 候選全部結案、而半行仍在途時，從該 prompt 的 RX 發布時刻起等 200 ms（常數，不可設定），再看期滿當下的板端畫面。Rust 0.5.3 起 human 行在靜置 Q 之後才結案（見上方「結案觀察」），200 ms 仍從該 prompt 的發布時刻起算，開閘取「human 行結案」與「半行判定」兩者較晚者：Q 短於 200 ms 時在 prompt＋200 ms，長於 200 ms（低鮑率）時在 prompt＋Q。判定只看讓 human 行結案的那個 prompt 候選（它在 RX 中的位置與 prompt 字面），不再用 profile 的 `prompt_regex` 比對整行，所以有沒有行尾錨點結果都一樣：
     - 候選之後同一行接著可見文字、還沒換行：shell 重新顯示了先打好的內容，半行仍在途。
     - 候選之後已換行，而最後一個未換行的行以同一個 prompt 字面開頭、後面還有可見文字：半行仍在途。
     - 其他情況（候選之後沒有文字或只有終端控制序列；最後一行是空行、只有 prompt，或不以該 prompt 開頭的未完成 log 行）：半行結束。候選已被 RX 視窗裁掉時，只看最後一個未換行的行。

     半行仍在途時，之後只由其他四種方式結束。這 200 ms 內閘門維持關閉，但不算卡住、不判到期：新送到的命令一律等待、不回 `pending_human`；原期限落在這段期間的命令延到判定後再處理（半行結束就開閘，否則已過期限的立即到期）。human 在這段期間又按鍵，取消這次判定，照前三種或一般半行處理。
  5. **歸零事件**：會把 human 行歸零的事件（連線世代變更、登入／READY 再確認成功、明示 `session recover`、DeferredBuffer 失效）同時結束半行。
- **寫入結果晚於 RX**：板子的回應可能在「UART 已接受」與「寫入結果回報」之間就到達。回報時立即以現有 RX 補判，不等下一批 RX：human 或 `interactive_send` 的 Ctrl-C 邊界之後已有 prompt 候選，半行立即結束；human 按鍵是不是給執行中程式的輸入，以送出當下有沒有在途 human 行決定，human 行已在回報前結案時，閘門到回報為止維持關閉，200 ms 仍從該 prompt 的發布時刻起算。回報前連線世代已變，或 human 又送了其他位元組，舊的候選不採用。Enter 開啟的 human 行仍以寫入提交返回後的位置為邊界（issue 364 不變）：在那之前到達的 prompt 可能早於 Enter，不拿來結案。
- **agent 協助清行**：`interactive_send` 被接受的位元組含 CR、LF 或 Ctrl-U 時立即結束半行；含 Ctrl-C 時照第 3 種方式，等該次 TX 邊界之後的 prompt 候選。`interactive_send` 不開 human 行、不開半行，也不更新「最後一次 human TX」。
- **BC-22 不放寬**：完成判定、stdout 裁切與 prompt evidence 對半行的處理一個都不變；即使有閘門，命令開始時若仍有半行（例如 human 按鍵在命令出列之後、TX 之前才被接受），命令仍不會回 `done`。這種命令的換行確認送出後，板子上的半行已隨該行一起執行，半行狀態照既有行為清掉；這不是上述五種結束方式之一，閘門不會因為 agent 命令開始而打開。
- **agent 命令等待**：所有 agent 命令（`line`、`background`、指定 `completion_regex`、`expect_reboot`）在 human 行在途時留在佇列（human 行卡住後才送到的命令除外，見下方[human 行卡住時的 agent 命令](#human-行卡住時的-agent-命令pending_human)）：`status=accepted`、`started_at=null`、零 TX。等待期間 human 的 raw 輸入照常即時送出，不進 DeferredBuffer。human 行結束後依 arbiter 既有排序（priority 小者優先、同 priority 依提交順序）挑下一筆；執行期限從 agent 命令的 TX 完成後才起算，等待時間不計入。等待中取消、detach、release、非停機的停止、停機或 recover 成功，依既有語意結束（`canceled`、`FLUSHED_BY_RECOVERY`、`FLUSHED_BY_SHUTDOWN`），零 TX、不寫完成 META。可信 human 輸入與 `interactive_send` 不受閘門管理。
- **等待期限**：`min(最後一次 human TX + W, 第一次被擋 + Cmax)`，W＝10 秒、Cmax＝60 秒（不可設定）。任何 human TX（任一 console、raw 或回放、單一按鍵）都更新「最後一次 human TX」；RX 不更新。到期時 human 行仍在途，命令以 `status=error`、`error_code=SESSION_BUSY`、`detail={"reason":"human_line_in_flight"}`、`started_at=null` 結束，`done_at` 為到期時刻，零 TX、不寫完成 META。
- **立即回忙碌的入口**：human 行在途時，`session.self_test`、`file.push`、`file.pull` 與 `session.interactive_open` 立即回 `SESSION_BUSY` 並附 `detail={"reason":"human_line_in_flight"}`，零 TX（human 行卡住後 `session.interactive_open` 放行，見下方[human 行卡住時的 agent 命令](#human-行卡住時的-agent-命令pending_human)）。self-test 沿用 BC-13 的被動忙碌形狀（`ok=false`、`classification=SESSION_BUSY`、`recommended_action=wait`），不送 probe、不 suspend human、不更新 `last_probe_at`。
- **`SESSION_BUSY`（`reason=human_line_in_flight`）的意思**：human 在 console 上的命令還沒回到 prompt，請稍後重試。human 停在 `vi`、`top` 這類不回 prompt 的全螢幕程式時，只有在 human 最後一次輸入後 W 之內就送到的命令會等到期限回 `SESSION_BUSY`；human 超過 W 沒有輸入之後才送到的命令立即回 `pending_human`（見下方）。需要立即接手時用 `serialwrap session recover` 清除在途行。
- **WAL 記錄**：每筆實際等待過的命令（含因半行等待者）在等待結束時寫一筆 `command_human_arbitration` META（`contracts/wal_meta_events.schema.json`，catalog revision 14），欄位為 `cmd_id`、`outcome`（`opened`、`expired`、`canceled`、`epoch_changed`、`recovered`、`shutdown`、`pending`；detach／release／停止的沖刷記為 `epoch_changed`；救援或 recover 成功、以及因重開而中止（BC-55）的沖刷記為 `recovered`；`pending` 為 human 行卡住時立即結束為 `pending_human` 的命令）、`wait_started_mono_ns`、`wait_ended_mono_ns` 與 `human_client_id`（開行的 console client；沒有 human 行、只有半行時為開啟半行的 client；回放沿用原 client，不明時為 null）。半行不新增 `detail.reason` 的值，也不新增 META 欄位。沒有在途 human 行、沒有半行、也沒有命令等待時不排計時器、不做額外工作。
- **console 離線後的孤兒輸入（BC-28，issue 355，只適用 Rust 0.5.2 起）**：agent 命令執行期間進入 DeferredBuffer 的 human 輸入，若 console 在 replay 之前因斷線、`session.console_detach`、reap 或 prune 而離線，到最後一個行終止符（CR 或 LF）為止的完整行仍在原本的 replay 點送出，WAL source 為 `human:<原 client_id>`；送出後照一般 human 回放開啟 human 行、更新最後一次 human TX，並受本節閘門管理（例如回放 `vi x` 後不回 prompt，之後的 agent 命令照樣等待並到期回 `SESSION_BUSY`）。line-buffer console 在登入 probe 窗口內放入的整行視為完整行。終止符之後的殘片在離線當下丟棄（`reason=client_gone_fragment`），離線 30 秒內未送出的丟棄（`client_gone_expired`），BC-02 失效點（boot_banner、quiet_rearm、reboot_command、recovery、release、flash）照該 reason 丟棄，連線世代改變而未觸發失效點時以 `connection_changed` 丟棄；已交給 human TX lane 尚未送出者不受 30 秒期限限制，但遇到失效點同樣照該 reason 記錄（含回放已出列、client 才離線者）；回放被撤銷放回前端時若其 client 已離線，放回當下照同一規則切割，殘片記 `client_gone_fragment`；line-buffer console 的孤兒整行被 line editor 因超過 line 上限丟棄記 `line_overflow`、被 arbiter 拒收記 `line_rejected`，human TX backlog 溢位清掉孤兒回放記 `backlog_overflow`；孤兒整行交給命令佇列但還沒開始執行時仍算未送出，同樣受 30 秒與失效規則約束（滿 30 秒仍未開始就不執行，記 `client_gone_expired`，命令以 `SESSION_BUSY` 結束且 `started_at` 為 null；失效點或佇列沖刷照該 reason 記錄，被取消或出列時被拒記 `line_rejected`），開始執行後照一般 human 命令處理；每段孤兒輸入只會送出一次或丟棄並記錄一次，每次丟棄恰寫一筆 WARNING 與一筆 `console_input_rejected` WAL META（不含輸入內容）。Python 0.4.x 照舊在 console 離線時無聲刪除這些輸入。Rust 0.5.3 起（issue 416）：console 由 `session.console_list` 的 prune 或 hub 的 reap 移除時，該 client 已收進 human TX lane、尚未出列的佇列項目比照正常斷線先結算再移除 client，每段一樣只送出一次或丟棄並記錄一次（詳見 `docs/serialwrap-spec.md` 的孤兒輸入段）。
- **已知限制**：
  1. human 輸出中途出現 prompt 樣式的行（例如 `cat` 印出 `root@t:/# ls` 之後還有完整行）時，分類器把它當中間候選。Rust 0.5.3 起（issue 415）閘門要等該行之後靜置滿 Q，或輸出在該行之後持續超過 C，才會提早打開；0.5.2 在該次 RX 發布當下就打開。所以輸出在樣式行之後停頓超過 Q（例如命令跑到一半停下來等待），或連續輸出超過 C，閘門仍可能提早打開，agent 命令可能早於 human 真正的 prompt 送出。一次送多行時，最後一條以外的行在候選當下關閉，樣式行仍會提早關掉前面的行（只有最後一條受靜置保護）。
  2. 分次 type-ahead 若發生在任何 prompt 候選或可獨立成立的 prompt 前綴出現之前，仍不加計行數。Rust 0.5.3 起，已有 prompt、但因同批或 Q 內的未完成文字而被暫緩時，Enter 會先結掉舊行、以本筆 TX 的位置開新行；舊 prompt 與該次回顯整行不算新行的候選，等新命令之後的 prompt 靜置滿 Q 才開閘。前者仍可能在第一個候選之後 Q 開閘，屬於既有限制。
  3. 半行（issue 264）：用退格把字全部刪掉、或按方向鍵叫出歷史命令後，仍算半行在途（serialwrap 不解讀板端的行編輯），要按 Enter 或 Ctrl-U 才結束。
  4. 半行（issue 264）：human 在命令執行時先打了下一行的前半，而該 shell 不會在 prompt 之後重新顯示它時，200 ms 的判定會認為半行已結束，agent 命令仍可能接在後面。
  5. 半行（issue 264）：終端機自動送出的回覆（例如游標位置查詢的回應）也算 human 按鍵，會開啟或延續半行。
  6. 結案觀察（Rust 0.5.3 起，issue 415 後續，C1～C5）：prompt 與未完成文字在同一批 RX 出現，視同「先有足夠候選，隨即被重新分類」，C 從這批發布時刻起算；包含同一行重新顯示先打好的內容、或 prompt 換行後接著未完成的 log。human 行維持在途、不走 200 ms 判定，也不在這批開閘。候選在足夠與不足間反覆、但每批 RX 間隔都小於 Q 時保留 C 起點，持續 log 不會無限延長閘門。候選不足期間曾靜置滿 Q 時，下一個足夠候選才重新起算 C 並等滿 Q；例如 prompt 後 1 秒才按 Ctrl-U，清行回顯還原 prompt 後重新等 Q；執行中半行輸出停 2 秒才補完，補完後重新等 Q，若接著持續輸出則等新的 C。Enter 先結掉舊行，以本筆 TX 位置開新行，回顯整行不算新行候選，等新命令之後的 prompt 靜置 Q。Ctrl-C 依半行規則 3，該 TX 邊界後出現 prompt 就結束半行，prompt 靜置 Q 開閘；退格、方向鍵、`q` 等其他按鍵維持半行，等 Enter、Ctrl-U、Ctrl-C 後 prompt 或 W，W 到期回 `SESSION_BUSY`。一般執行中的程式輸入與完整 prompt 樣式行分類不變。在換行處零間隔切開須完全一致；任意位置切分的相鄰 RX 批次間隔小於 Q 時，依 D5 比較 TX、終態與 pending 清除時刻，沒有提早送出且差距不超過 Q＋200 ms 的時間差列 Low。間隔 ≥ Q 時閘門可能已打開，已送出的命令無法撤回，不在切分一致保證內。中間 prompt 後接著未完成 log 時，若 RX 持續到 C，仍在 C 採用中間候選，不受每批停在換行前後影響；若不足期間先靜置滿 Q，則等候選重新足夠（新 prompt，或補完未完成後綴的換行）。本批內新 prompt 曾足夠、隨即接未完成 log，也以該批重新起算 C；只追加普通文字、重掃到舊 prompt 前綴不算新候選。Ctrl-U 回顯還原 prompt 後，尾端沒有 log 或只有完整 log 都等 Q，未完成 log 則依同一套 Q／C 規則處理，human 行與 pending 同步結清。

  7. prompt 身分的同列重畫只涵蓋 E1 的行首、CR 與 CSI `G`／`1G`；依賴其他罕見 CSI 定位（例如 CSI `H`／`f`）回到行首的重畫可能沿用舊身分，屬已知限制。
  8. 板端把一個 prompt 拆成兩段、中間以清行重畫隔開（先畫 `root@`，清掉後再畫 `t:/# `）時，整行拼起來會像一個 prompt。此時 human 行可能提早結案、半行保護則保留到 human 清行，持續輸出下 agent 命令會回 `SESSION_BUSY`，不會提早送出。

Rust 0.5.3 的 RX 仲裁依 D1～D4 處理：有 human 行在途或 `pending_human` 時，每批 RX 依換行分段，依序附加與重判；每段只看得到截至該段的視窗，到達與發布時刻沿用原批次。因此整批發布與在換行處零間隔切開共用相同的狀態轉換，包括同批先補完舊 log、再開始未完成新行的情形。沒有 human 行與 pending 時不切段、不增加候選掃描；批次中途兩者皆已結清時，剩餘內容一次附加與修剪，走相同閒置路徑。一次貼上 N 行，板端已出現 N 個 prompt 且最後停在 prompt 時，N 行都算結束，最後一個 prompt 靜置滿 Q 即放行，不必再補換行（E3／G36）；三行只有兩個 prompt 時仍須等待第三個（G37）。

觀察中的 prompt 身分（位置、發布時刻及半行 200 ms 的判定資料）與目前資格分開保存；同一 prompt 在 Q／C、只能 C、暫不可採用之間切換，不重設 200 ms。身分是實際採用的 prompt 在原始 RX 中的位置（E1）：重畫起點包含行首、每個非行尾 CR 之後，以及 CSI `G`／`1G` 之後，每次只在相鄰重畫起點界定的原始範圍內判斷，取最後一個含有 prompt 候選的範圍及其起點；不得將不同重畫的部分文字拼成新 prompt（例如清行後分別顯示 `root@` 與 `t:/# `）。半行判定的 prompt 字面也限於該範圍。最後一段重畫只有 log、沒有 prompt 時（例如 `\rlog\r\n`），身分沿用前一個含 prompt 的起點，保留發布時刻與已定下的半行判定（`redisplayed`）。同一行清除後真的出現新 prompt，即使字面相同，也是新身分，半行 200 ms 從新 prompt 發布時刻重新起算。human 行與 pending 共用這個判定。候選由暫不可採用恢復時，結清時刻不得早於恢復當批 RX 的到達時刻，`PromptSettled` 歷史事件也採同一下限；原 prompt 的發布時刻與半行判定資料保留。候選不足期間靜置滿 Q 後，補完舊 log 的換行使候選重新足夠，也可從該批重啟 C。等待期限 W 已落在觀察期內，而重新分類使可用到期時刻消失時，以結束觀察的實際時刻記錄 `done_at`，不得倒填 W。

切分驗收依 D5：整批與換行零間隔切分完全一致；任意位置切分另比較 agent TX 時刻、命令終態與 pending 清除時刻。沒有提早送出、僅有不超過 Q＋200 ms 的時間差列為 Low；缺乏證據提早送出、持續輸出無法在 C 放行，或已送出與等待狀態不一致才阻擋收斂。

### human 行卡住時的 agent 命令（pending_human）

本節為 BC-27、issue 364 第二部分（SESSION_PENDING）與 issue 264（半行），**只適用 Rust 0.5.2 起**；Python 0.4.x 沒有這個結果。

- **何時算「卡住」**：三項同時成立：非 passthrough 且 human 行或半行在途（見上節）；最後一次 human TX 的時刻已知；`現在 − 最後一次 human TX ≥ W`（W＝10 秒）。「最後一次 human TX」與上節等待期限的定義相同（任一 console、raw 或回放、含單一按鍵；RX、agent TX、`interactive_send`、救援鍵都不算）。最後一次 human TX 不明時不算卡住，命令照上節等待；半行在等 200 ms 判定（上節「半行何時結束」第 4 種）的期間也不算卡住。典型情境是 human 開了 `vi`、`top` 之後離開 console，或在 prompt 上打了半行就離開。
- **卡住時新送到的命令**：受管的 agent 命令（`line`、`background`、指定 `completion_regex`、`expect_reboot`）在既有檢查與輸入驗證都通過、紀錄建立之後，若此刻卡住，就不執行、不排隊、零 TX：`command.submit` 回 `ok:true`、`status:"pending_human"` 與 `detail={"reason":"human_line_stuck","idle_s":<秒>,"recommended_action":"resolve_human_line"}`（`idle_s` 為距最後一次 human TX 的秒數，取到小數第 3 位），其他欄位（`cmd_id`、`session_id`、`expect_reboot`、`warning` 等）照常出現。`command.get` 的紀錄同樣以 `status=pending_human` 結束：`started_at=null`、`done_at` 為提交當下、`error_code=null`、`stdout=""`、`partial=false`，`detail` 與回應相同。可信 human 來源不受管，不會得到 `pending_human`。
- **終態**：`pending_human` 之後不會再執行，不占佇列名額；`command.cancel` 對它回 `CMD_NOT_CANCELABLE`（與已 `done` 的命令相同）；detach、release、停止、recover 的佇列沖刷不改寫它。輪詢命令終態的工具要把 `pending_human` 和 `done`／`error`／`canceled` 一樣當成結束。
- **已在等待的命令不受影響**：卡住之前就送到、正在等待的命令照上節期限回 `SESSION_BUSY`，不會轉成 `pending_human`。同一時刻（`現在 − 最後一次 human TX == W`）到期的等待命令回 `SESSION_BUSY`，新送到的命令回 `pending_human`。human 持續輸入（每次間隔都小於 W）時不會卡住。
- **其他入口**：卡住時 `session.self_test`、`file.push`、`file.pull` 照上節立即回 `SESSION_BUSY`（`detail.reason=human_line_in_flight`）。`session.interactive_open` 在卡住時放行，且 soft preempt 不受 human 活躍視窗限制：卡住時（最後一次 human 輸入已達 W＝10 秒）即以 soft preempt 取得 lease（回應帶 `soft_preempted:true`），即使最後一次鍵入仍在 60 秒（`HUMAN_ACTIVE_WINDOW_S`）內。lease 的形狀與 ownership 不變（human 輸入進 DeferredBuffer，`interactive-close` 後還原並回放）；既有 lease 不是 human lease、或請求者 owner 以 `human:` 開頭時，照舊不 soft preempt。沒有 human 行在途時，60 秒的 human 活躍保護照舊：human console 仍是 raw owner、且最後一次鍵入在 60 秒內時回 `SESSION_INTERACTIVE_BUSY`。未卡住（human 最後一次 TX 未滿 W）時仍照上節回 `SESSION_BUSY`。lease 的 `interactive_send` 不開啟 human 行，也不更新「最後一次 human TX」。
- **CLI**：`serialwrap cmd submit` 收到 `ok:true` 且 `status=pending_human` 時結束碼為 2（命令沒有執行）；stdout 照樣輸出回應 JSON，stderr 不輸出。其他 `ok:true` 照舊為 0，`ok:false` 照舊為 2；`cmd status` 等其他子命令不變。
- **排除方式**：以 `serialwrap session interactive-open --selector <COM>` 取得 lease，用 `interactive-send` 送 Ctrl-Z、`:q` 加 Enter 等按鍵讓板子回到 prompt（prompt 出現後 human 行依上節結案），再 `interactive-close`；human 只留下半行時，用 `interactive-send` 送 Ctrl-U 清行即可（立即結束半行，不必等 RX），或送 Ctrl-C 並等板子回 prompt；或執行 `serialwrap session recover --selector <COM>` 清除在途行；或請 human 回到 console 結束程式讓板子回到 prompt。之後重送原命令。卡住時 `interactive-open` 立即以 soft preempt 取得 lease，不必等 human 的 60 秒活躍視窗結束。
- **WAL 記錄**：每筆 `pending_human` 命令寫一筆 `command_human_arbitration` META，`outcome=pending`，`wait_started_mono_ns` 與 `wait_ended_mono_ns` 都是提交當下，`human_client_id` 為開啟目前在途行的 console client（不明時為 null）。

## WAL 查證

以 `serialwrap log tail-raw --selector COM0 --from-seq 0 --limit 200` 從適當游標分頁，依外層 `cmd_id` 找 `dir=META`、`meta.event=command_prompt_decision`；此記號在一般 agent 命令的 evaluator 採納成功 snapshot 時寫入；`line` 命令在期限出口以「未滿 Q 的合格候選」結算時也寫一筆（`decision_kind=deadline`）。無候選的 timeout、判定失效或身分過期、producer 命令（指定 `completion_regex`）不寫，所以不是所有 timeout 或命令都有。**命令已中止時也沒有決策記號**：`command.get` 為 `canceled`，或為 `error` 且 `error_code=COMMAND_ABORTED_IN_FLIGHT`／`FLUSHED_BY_*` 的命令，其舊等待者之後越過 Q 或期限不會補寫記號（查證時以命令終態為準，不會看到與終態矛盾的 `decision_kind=completed`／`deadline`）；只有判定已採用並寫出記號之後才中止者，記號仍在；停止序只凍結、尚未排空前正常完成的命令（`done`、`PROMPT_TIMEOUT`）不是已中止，照常有記號（`decision_kind` 分別為 `completed`、`deadline`）。以記號的 `meta.wal_after_seq` 與 `meta.wal_through_seq` 查同 COM 的 `(wal_after_seq, wal_through_seq]`，將該範圍 RX 的 `payload_b64` 解碼；RX 本身沒有 `cmd_id`，不可單憑 cmd_id 搜 RX。若 `truncated=true`，依最後 `seq` 翻頁；輪替後也要涵蓋歸檔。META 另有 `method`、`heuristic`、`boundary_proven`、`reasons`、`partial`；`tx_boundary_echo_assumed` 表示實際用了該假設，並帶 `heuristic=true`、`boundary_proven=false`。

一般 `line` 命令的 META 自 0.5.2 起另帶七個靜置觀測欄位（全缺或成套出現，共 24 欄；`background` 沒有此七欄，為 17 欄）。0.5.1 產品不啟用靜置（Q＝0），`line` 命令也不寫這七欄；以中間候選完成的命令在 0.5.1 不寫 `command_prompt_decision`，只能由 raw log 與命令結果的 `partial` 查證。七個欄位為：`observation_mode`（固定 `line_quiet`）、`quiet_required_ns`（該筆命令實際使用的 Q）、`quiet_anchor_mono_ns`（採用所用的靜置起算 monotonic 時刻）、`decision_mono_ns`（採用或期限的 monotonic 時刻）、`rx_activity_generation`（該快照採用的 raw 活動世代）、`candidate_position`（`tail`／`middle`）與 `decision_kind`（`completed`／`deadline`）。`reasons` 另可含 `quiet_settled`（滿 Q 後採用）、`quiet_not_reached`（期限先到、未滿 Q，必與 `decision_kind=deadline` 並存）、`quiet_starved`（靜置一直被重置，滿飢餓上限 C 才採用，必與 `decision_kind=completed` 並存，不與前兩者並存）、`middle_prompt` 與 `post_prompt_lines`（中間候選，兩者成對）。`decision_kind=completed` 且不含 `quiet_starved` 時，`decision_mono_ns` 不早於 `quiet_anchor_mono_ns + quiet_required_ns`；含 `quiet_starved` 時則必早於該時刻。判定在採用前因新活動而失效、或 epoch／profile 變更使身分過期時不寫記號；晚到的 RX 不回填已提交的 snapshot。META 本身不記命令、prompt 或 stdout 原文，mirror 格式不變。

WAL 寫入為 best effort，失敗時沿既有健康與 loss 回報；輪替、遺失與查詢分頁都可能使證據不足。秘密依既有規則遮罩，不能保證 raw log 含完整未遮罩輸出。

## BC-16 手動密碼回顯與 prompt 分流

手動密碼輸入的換行確認寫出後，以注入的單調 Clock 設五秒讀空門檻。門檻到期本身不解除窗口；主 reader 或零期限 drain 對同一窗口取得 TimedOut／Data(0) 才可因期限結束。窗口仍開啟時，非空 RX 的外部出口持續遮罩。

若 reader 已依 profile prompt regex 接受完成 prompt，原文只留在內部 RxWindow 供完成判定；WAL、mirror、event、human console、agent log 與 background capture 仍使用遮罩 bytes。有效讀空只結算狀態，不重播 RX 或新增外部資料。

## 取消執行中的命令（issue 418）

`command.cancel`（CLI `cmd cancel`）只撤銷命令本身尚未送出的部分，不會讓板子上已經在跑的程式停下來，也不提前釋放前景槽。命令紀錄在下列每種情況都維持 `canceled`：

| 取消時點／條件 | 效果 |
|---|---|
| 還在佇列 | 零 TX |
| 已出列、尚未交 OS | 零 TX |
| 命令送到一半 | 尾段不送，WAL 記一筆 `command_aborted_in_flight` META（`COMMAND_ABORTED_IN_FLIGHT`） |
| 已送完，期限前自己回到 prompt | 正常釋放，佇列中的下一筆照常送出 |
| 已送完，期限到仍在跑 | 與沒有取消時相同：依 `timeout_recovery_keys` 送救援鍵。救回則留 `READY` 並沖刷佇列（排隊的命令回 `FLUSHED_BY_RECOVERY`）；救不回則轉 `ATTACHED`，之後的命令回 `SESSION_NOT_READY` |
| 第一個救援鍵之後才取消 | 後續的救援鍵照送 |
| `timeout_recovery_keys: []` | 不送鍵，轉 `ATTACHED` |
| 開機靜默窗期間到期 | 不送鍵，轉 `ATTACHED` |
| 期限前 detach、`device.release` 或停機 | 命令中止，不送救援鍵 |
| passthrough | 不送救援鍵 |

救援鍵使用自己的 TX 授權，不受命令取消影響，所以取消後下一筆命令不會被送進仍在執行的程式；救援鍵仍受連線世代、凍結、交接、開機靜默與 WAL 健康狀態的檢查，與沒有取消時相同。這是 Python 0.4.x 的行為；Rust 0.5.0～0.5.2 取消後不送救援鍵、session 留在 `READY` 並直接送出下一筆，屬於迴歸，0.5.3 修正。取消當下立即送 Ctrl-C 不在本規則內：要中斷正在跑的程式，請用 `session recover` 或 `interactive-send` 送按鍵。

## 命令在途時板子重開（BC-55，issue 468，只適用 Rust 1.0.0 之後的版本）

板子自己重開時，在途命令所屬的 shell 已經不在，命令不會再有結果。daemon 不再等到命令逾時。誤判的代價比多等高，所以有疑問一律照舊等。

- **適用**：agent 的 `line`／`background` 命令，以及 agent 帶 `--expect-reboot` 或直接下 `reboot` 的命令。指定 `completion_regex` 的命令由呼叫端決定何時算完成，不適用；可信 human 的命令由人判斷，也不適用。
- **證據**：開機 banner（`U-Boot`、`CFE version` 等）在命令送出之後才收到，而且要中止的當下，RX 顯示板子已開完機——停在還沒換行的登入提示（`login_regex`），或由後往前先遇到 `boot_done_regex` 那一行，而不是提示符或另一個 banner。提示符也會用這條連線學到的完整內容比對，所以前後黏著別的輸出通常也認得。
- **時機**：READY 再確認原本就要送出探測（開機靜默窗已結束、RX 靜默滿 3 秒），只被這筆命令擋住時。有沒有人在用 console 都不影響。
- **與逾時的先後**：兩者都由 session 決定，先到先贏。已中止就以中止為結果、不送救援鍵；救援已開始就照救援流程結束。
- **結果**：回 `status: error`、`error_code: COMMAND_ABORTED_IN_FLIGHT`、`partial: true`；已收到的輸出用 `cmd result-tail` 讀取。WAL 有一筆 META：`event: command_aborted_in_flight`、`reason: reboot`。reboot 命令則照原本「prompt 沒有回來」的結果結束（`recovery_action: EXPECT_REBOOT`，不寫這筆 META），只是不必等滿期限。已取消的命令維持 `canceled`。
- **之後**：不送救援鍵，立刻照原本的條件再確認 READY。排在後面的命令（agent 與真人）和命令逾時的時候一樣，以 `FLUSHED_BY_RECOVERY` 結束，不會送到剛開機的主控台，要自行重送。這段期間 `state` 一直是 `READY`，請等 `session list` 的 `ready_reconfirm_pending` 變回 `false` 再送；太早送，agent 命令會得到可重試的 `AUTOBOOT_QUIET`。
- **人在命令期間打的字**：原本就暫存著，等這次確認結束才送出，所以這次確認用的 Enter 不會執行打到一半的一行。下列情況是字先送出、之後才再確認：板子沒回應（探測逾時後送出），或決定中止之後、命令結束之前剛好又收到輸出（探測要再等一次靜默）。這時半行已在板子上，不論 console 有沒有 human lease，再確認的 Enter 都等到最後一次送出後 60 秒（BC-57，見 `docs/serialwrap-spec.md` §9.3）；過了 60 秒仍會送出，那半行會被執行。板子重開前打的字照舊丟棄。

命令執行到哪裡無法得知，不要自動重送。

照舊等到命令逾時：開完機沒有出現登入提示或 `boot_done_regex`（直接進 shell，或 profile 沒設定）、沒有設定 `boot_done_regex` 而登入提示之後又印出 log、從 banner 到開完機超過 5 分鐘、開機完成後一直有輸出而沒有安靜滿 3 秒（或連續輸出超過 RX 視窗的 131,072 字元，把開機完成訊息擠掉）、提示符已經出現、期限先到、檔案傳輸、interactive、self-test、recover、passthrough。

已知代價：命令自己印出整份開機紀錄（先有 banner，最後停在開機完成訊息之後、沒有回到提示符），接著又安靜滿 3 秒還沒結束，會被當成重開而提早中止。那支程式其實還在跑，daemon 送出的 Enter 會進到它的輸入；它若不回提示符，session 會暫時落到 `ATTACHED`，之後自動重試。例如 `cat boot.log; sleep 20`，或在板子上用 `microcom` 看另一塊板開機、停在對方的登入提示。3 秒內回到提示符的不受影響；可以指定 `--completion-regex` 避開。另外，命令印出整份開機紀錄後已回到提示符、但提示符前後黏著別的輸出，而它只有符號（例如 `~ # `）或這筆命令剛換過目錄時，可能認不出來而提早中止；這時 shell 是閒置的，那個 Enter 沒有影響。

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

   background capture 在 RX 靜默滿 `quiet_window_s` 時結束；Rust 1.0.0 之後的版本起，同一 session 的下一筆命令（任何模式）開始時也會立即結束先前的擷取（之前只有非 background 命令如此），詳見 `docs/serialwrap-spec.md` §6.2。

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

## 命令輸出的區塊清理（0.5.3，計畫 C3）

文字清理以 ASCII 控制位元組定位需處理的位置，純文字區段整段附加，不逐字元建構輸出。
`clean_text_cow`、`strip_ansi_cow`、`decode_utf8_replace_cow` 與 `to_printable_cow` 在不需轉換時借用原始區塊；
原有回傳 `String` 的介面繼續提供擁有權，需要交給持久物件時才取得副本。

清理順序與逐字元起點相同：先移除 CR，再解析 ANSI，最後處理 BEL、退格與 DEL。
NUL 與其餘控制字元是否保留沿用各介面既有規則；WAL mirror 的不可列印位元組仍轉為小寫 `\xNN`。
不完整 ANSI 序列保留在文字裡，之後重算整份視窗時才可能消失。UTF-8 仍逐 RX 批次解碼；
多位元組字元若被切斷，沿用原有替代字元結果，不新增跨批解碼狀態。秘密遮罩的啟停與候選判定不變。

`crates/sw-proto/tests/pycompat_blocks.rs` 以固定種子的 100,000 組位元組串流逐批比對起點實作，
另檢查所有切割位置、既有 Python golden 及配置次數。逐字元參照只在 `test-fakes` 編譯。

prompt 候選分類器也直接借用不需清理的輸入，不先將借用結果轉成 `String`。
`c3_t2_classifier_does_not_copy_clean_plain_input` 直接呼叫分類器，檢查 ASCII 與多位元組純文字
不配置整段原文的副本；分類器其他判定所需的資料結構沿用原有行為。
