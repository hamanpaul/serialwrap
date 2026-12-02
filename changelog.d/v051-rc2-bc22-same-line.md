---
type: fix
scope: command
---

Rust BC-22 在完整命令 echo 後，接受未錨定 prompt regex 的同行尾端純符號匹配，並保留命令輸出；含英數的同行尾端（如 `abc# `）仍視為不確定輸出，避免提前截斷。無 echo、human pending 半行與 `=> ` 輸出的既有安全邊界維持不變。
