---
type: feat
scope: stage3
---
依 G3 將遺留義務範圍升為 schema_version 2：僅 stage=legacy 可使用 null item_id，非 legacy 列限 Stage 0～2 必要目錄義務；依 G4 新增精確七欄的 legacy_review_record，要求帶時區時間、來源雜湊及外層核定欄位相符，且只有 accepted 可通過。這修復 T14 changelog 記錄的兩項 SPEC-GAP：scope schema 不接受 null item_id／fixture 使用合成 ID，以及 review 附件細部結構未定義。G1（原始報告綁定）與 G2（legacy 來源清冊產生器）仍待後續處理。
