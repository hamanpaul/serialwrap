---
type: fix
scope: stage3
---

N-03 修正一：殘留掃描排除執行中的 setuid 程式。

- **`exe` 讀不到、四個 UID 呈 setuid 狀態的程序不再讓掃描不明**：同機另一個工作以 `sudo` 啟動的程序（`Uid: 1000 0 0 0`、`exe` 回 EACCES、晚於本次 run 啟動）先前一律讓殘留掃描回「不明」，A 側釋放檢查與 suite 收尾因此停下。現在 real UID 等於本工具 UID、effective／saved／fs 三欄都不同，且受測映像已確認沒有 setuid／setgid 位元與 file capability 時排除；四欄都等於本工具 UID、real 與 effective 相同但 saved 或 fs 不同、`status` 讀不到或格式錯、排除前再讀一次 UID 發現已改變，仍照舊判不明。`exe` 讀得到且是受測映像的程序不受影響，照舊列為殘留。
- **釋放證據記錄被排除的程序**：`leaked_daemon` 的 detail 與 suite 的稽核紀錄，每個因此被排除的程序都帶 pid、comm、starttime、四個 UID 與排除理由；舊式（啟動早於本次 run）的排除項格式不變。
- **映像檢查結果由呼叫端傳入**：`scan_by_exe`／`settled_exe_scan` 新增 `image_checked`（預設 `False`，等同映像檢查沒做或結果不明）；A→B 釋放檢查由快照（`PreStopSnapshot.image_checked`）帶入，兩個 suite 收尾掃描先對比對路徑呼叫新的 `launch_images_verified`。映像不存在、沒有 `os.getxattr`、xattr 讀取失敗或有 capability／setuid／setgid 一律視為未確認。
- 既有測試 `test_posix_pids_by_exe_does_not_exclude_setuid_process_with_matching_real_uid` 的預期依 2026-12-23 編排者裁決改寫為「映像檢查未確認時不排除」；`pids_by_exe` 不帶映像檢查結果，因此該案例仍回不明。
