---
type: fix
scope: command
---

Rust BC-22 在完整命令 echo 後，將同行尾端 regex 命中分成候選辨認與安全裁切：前綴含英數的候選（如 `abc# `、`abc # `）保留為不確定輸出，逾時時保留完整 stdout 且不送救援鍵；安全的純符號前綴（如 `/ # `）仍可完成。無 echo 或完整 echo 後，從行首起的 prefix 匹配亦可作為候選，但只限尚未換行的最後一行。沒有完整 prompt 字面 evidence 時，只有最後一行以 `[#$>%][ \t]*` 結尾且 regex 整個實際 match 範圍不含 `=>` 才完成；此為固定尾端集合的啟發式，不證明 prompt 身分，缺少條件時保留完整候選輸出並以 `PROMPT_TIMEOUT`／partial／NONE 結束，不送救援鍵、不降級 READY。完整已知 prompt suffix 優先於行首 prefix，保留同行 prompt 字面與診斷輸出；箭頭判斷以 regex 實際匹配範圍為準，合法 identity prefix 的工作目錄可含 `=>`。human pending 半行與 evidence 來源維持不變。
