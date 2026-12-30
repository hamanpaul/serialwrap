---
type: fix
scope: regression
---
回歸案例 `f11-flood-probe-classified` 的洪水改為佔住前景 shell、忽略 Ctrl-C，並在 90 秒後自己結束。原本放在背景時 shell 仍會回應，輸出較慢的板子每次探測都擠得過去，只能記為 SKIP。洪水中沒有觀察到 `RX_FLOOD` 分類時不再記為 PASS。
`f5-deferred-dropped-after-reboot` 在在途命令結束後再掃一次 WAL，沒有取得命令終態時不記為 PASS。
