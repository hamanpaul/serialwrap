---
type: change
scope: tests
---

- sw-cli 清空子行程環境的測試只在量測時傳遞 `LLVM_PROFILE_FILE`，讓既有六次 CLI 呼叫的覆蓋率計數進入指定池；產品啟動行為與環境隔離斷言不變。
