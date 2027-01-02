---
type: fix
scope: setup
---
`~/.agents/skills/serialwrap` 是你自己建立的連結時，同版本重跑 `serialwrap setup` 仍會把它換成新版 skill，但現在會在 stderr 印一行說明原本連到哪裡、該目標的內容沒有更動，要換回去請自行重建連結（issue 511）。連到 data 目錄 skill 的連結與升級（有備份、退回時會換回來）不會印這行；退出碼與 JSON 不變。
