---
type: fix
scope: regression
---
F5 共用 console 的兩個案例在判定失敗時也會清掉自己打的半行，避免後續案例被半行保護擋下而連帶失敗；判定條件不變。
