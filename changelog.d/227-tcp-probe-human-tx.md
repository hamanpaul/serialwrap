---
type: docs
scope: rust-tests
---
- 強化 issue 227 在途 TCP console 的零 human TX 驗收：確認 actor data lane 已處理 A、B 各段輸入，等待 human TX writer 結算，並以 submit 前暫停涵蓋部分 byte 延後外洩；另標記 BC-20 後僅能注入的重探前置。
