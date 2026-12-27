---
type: perf
scope: rx
---

板端 RX 平時只查 WAL、mirror 路徑各一次；缺檔、查詢失敗、輪替、完整檢查滿 50 ms 或不健康時當筆恢復完整檢查。非 RX append 與 health 查詢維持即時。只有 RX 流量時，目錄不可寫或目錄換掉但兩檔仍在的健康通知最多晚 50 ms；外部刪檔仍在下一筆重建並記 META。

無外部 console holder 時合併顯示喚醒，最多延後 50 ms；未知與 grace 內仍逐塊立即喚醒。保留內容、順序、尾段與清空 Display 的時點；控制命令前交付累積 RX，新 console 不重複回放，關閉沿用既有丟棄規則。補強 C6 stderr 完整行標記、落盤 WAL 與失敗檢查；CPU 計時不可用時標為「未量」並繼續其餘驗收。
