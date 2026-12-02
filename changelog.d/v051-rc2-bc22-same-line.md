---
type: fix
scope: command
---

Rust BC-22 在完整命令 echo 後，將同行尾端 regex 命中分成候選辨認與安全裁切：前綴含英數的候選（如 `abc# `、`abc # `）保留為不確定輸出，逾時時保留完整 stdout 且不送救援鍵；安全的純符號前綴（如 `/ # `）仍可完成。無 echo、human pending 半行與 `=> ` 輸出的既有安全邊界維持不變。
