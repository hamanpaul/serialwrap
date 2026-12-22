## A 前輪 finding 核對

無。

## B 新發現

**STAGE3-bd10f04-1 [Medium] contracts/stage3_case_disposition.yaml:325 — 新登記的替代覆蓋無法計分，完整通過的證據仍被判 INCOMPLETE。**

本輪首次加入 31 列 `alt_coverage.kind: exit_row`，但 [`assemble_exit`](tools/stage3/ab_verdict.py:1863) 對此一律記 `na_unresolved`，連同出口已收到的承接案結果也不核對。

具體重現：從真實處置表取 Windows 的 `l15-exclusive-open`、`win-com-open-exclusive` 兩列，以既有 `fakes_disposition.segments_for` 產生合法分段。承接案兩側 PASS、被替代案兩側 NA 紀錄齊全：

- 預期：替代覆蓋成立，該列 `na_resolved`，出口 PASS。
- 實際：該列 `na_unresolved`，出口 INCOMPLETE，附 `alternative coverage not assessable here`。
- 相同最小集合使用 `96bf7d7c` 資料時為 PASS；使用 HEAD 資料時為 INCOMPLETE。

**確切修法：**保留裁決要求的 NA_BOTH 與 `exit_row`，在啟用資料前補齊替代覆蓋計分：同出口引用核對已驗證的承接列；跨出口引用須接收同候選且身分一致的出口證據。補上承接案 PASS 可解決，以及缺證據、非 PASS、候選不符仍不解決的回歸測試。不可改填 `l1_set` 規避。

驗證：四個無 fixture 的相關守門測試直接呼叫通過；280 列分母與原有 19 列非 FULL 處置碼均未變。未執行完整 pytest、cargo、Docker 或 bundle 測試；未修改檔案，工作樹乾淨。

## 既有碼待辦（不計入結論）

`a02_extra_nodes` 漏登記：起點與 HEAD 均為零列，[判定器](tools/stage3/ab_verdict.py:1877) 因而不要求額外節點的同候選 PASS 證據。以缺少全部額外節點證據的合成通過輸入驗證，兩版 Linux 出口均為 PASS。

需補登 `s24-flash-holder-gone`、Linux `s24-mcu-rpc-shapes`、`s24-sup-systemd-runtime`、`s24-upd-guards`、`s24-upd-rollback-cross-stage` 的額外覆蓋節點。此風險已存在於起點，不計為本輪新缺陷。

## 對裁決的異議（不計入結論）

無。

結論：需修正