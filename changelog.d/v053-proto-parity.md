---
type: fix
scope: sw-proto
---

依 Python 3.12／PyYAML 6.0.3 的先紅案例，修正 YAML merge 對帶 tag mapping 的展開、原始 NEL 換行正規化、空與非空 binary key 的明確鍵輸出，以及正規表示式條件群組、名稱參照與 Unicode 跳脫的錯誤文字和位置。
規格補上 RPC 整數參數的範圍（128 位元，超出時回錯誤），行為不變。
