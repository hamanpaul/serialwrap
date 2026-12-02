---
type: fix
scope: command
---

Rust BC-22 在完整命令 echo 後，將同行尾端 regex 命中分成候選辨認與安全裁切：前綴含英數的候選（如 `abc# `、`abc # `）保留為不確定輸出，逾時時保留完整 stdout 且不送救援鍵；安全的純符號前綴（如 `/ # `）仍可完成。無 echo 或完整 echo 後，從行首起的 prefix 匹配亦可作為候選，但只限尚未換行的最後一行，並以行首作完成邊界；已換行結束的行不適用。human pending 半行與 `=> ` 輸出的既有安全邊界維持不變。完整已知 prompt suffix 現在優先於行首 prefix，保留同行 prompt 字面與診斷輸出；未錨定 regex 命中 `=>` 後仍有值的行時維持等待，直到真實 prompt 到達。箭頭輸出防線依 regex 實際匹配範圍辨識，避免把工作目錄內含 `=>` 的合法 prefix prompt 排除。
