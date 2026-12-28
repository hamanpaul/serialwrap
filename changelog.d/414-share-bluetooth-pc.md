---
type: fix
scope: share
---
有藍牙裝置的 Windows 電腦可以分享 COM 了：確認選定的不是藍牙埠時，只讀登錄中實際記載埠名的那一層，不再因為只有系統帳戶可讀的 `Properties` 而拒絕所有 COM。記載埠名的各層只要有一層讀不到就仍然拒絕（issue 414）。
