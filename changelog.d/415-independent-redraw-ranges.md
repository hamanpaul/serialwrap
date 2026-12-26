---
type: fix
scope: arbiter
---

修正 issue 415 prompt 身分的跨重畫拼接：human 行、pending 與半行字面只採用相鄰行首／CR／CSI G／1G 起點之間的獨立範圍，避免兩次清行各印出部分文字時拼成不存在的新 prompt、丟掉既定半行保護。真正重畫出完整 prompt 時仍重新等滿 200 ms。
