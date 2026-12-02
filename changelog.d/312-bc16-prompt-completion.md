### 修正

- BC-16 的密碼 echo 與 prompt 先於 writer 回報時，讓符合 profile 的 prompt 進入內部完成判定窗口，避免 line-buffer human pending 卡住後續命令；密碼與 echo 在外部 sinks 仍維持遮罩。
