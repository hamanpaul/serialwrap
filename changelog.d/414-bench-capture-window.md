---
type: fix
scope: bench
---
修正 issue 414 量測成果核對：前景大輸出以送端與 WAL 證明全量，stdout 依 Python 基線視窗核對；capture 逐塊清理後依基線重播淘汰，限制起終序號，並在記憶體取樣前重讀五個互異 ID 的結果。worker 先隔離整個 /run，再建立需要的目錄，支援空 /run。
