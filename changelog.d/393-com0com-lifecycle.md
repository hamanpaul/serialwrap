---
type: fix
scope: console
---
修正 issue 393：DUT 移除時撤銷 com0com console 的退避與在途重開，釋放 handle；重新接上 bridge 才可再開。同次掃描確認的同板別名改綁後，新 hub 與公開清單共用唯一 pair 解析，避免 console 消失或沿用異板設定；歧義設定不開啟並警告。
