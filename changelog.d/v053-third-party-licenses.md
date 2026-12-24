---
type: feat
scope: release
---

安裝包附第三方授權清單：版本根的 `THIRD-PARTY-LICENSES.txt` 逐一列出執行檔靜態連結的 Rust 套件、版本、來源、校驗碼與授權全文（Linux 與 Windows 各一份）。清單由 `scripts/rust/third_party_licenses.py` 依 `Cargo.lock` 產生，建包時核對，與相依不符就中止。
