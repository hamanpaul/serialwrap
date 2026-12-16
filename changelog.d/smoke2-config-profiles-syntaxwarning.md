---
type: change
scope: tests
---

`tests/test_config_profiles.py` 內 YAML 字串的 `\s` 改為 `\\s`，消除 invalid escape sequence 的 SyntaxWarning；執行期字串內容與測試行為不變。
