> 審查者：codex gpt-6-astra（擁有者 2026-11-08 指定；12-11 起 Opus 實作項目固定由 astra 審查）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| STAGE3-f46f7dc-1 | Medium | 已修 `9ecba490` | 0 | 以兩版掃描器實測：舊版漏掉 `assert start_daemon(root, role="auxiliary") is not None`，新版能識別；`role == "auxiliary"` 仍不算宣告。新增反例均通過，T-43b 目前只停在最後的預期紅燈斷言。 |

## B 新發現

已執行 `git log --stat f46f7dc2..9ecba490` 並逐一 `git show`；範圍內只有 `9ecba490`，無 merge commit。

1. **情況表與斷言**：34 個新節點的名稱、參數符合 brief；本輪未變更節點集合，既有 P-11／P-12 向量零修改。T-43b 修復原漏判，但新增一項誤判，詳見下方 finding。
2. **實跑**：在 `git archive 9ecba490` 的暫存複本執行，保留正常 conftest。涵蓋本輪修改的完整 Python 測試檔、全部 34 個新節點及 SI 原有 9 個節點。34 個新節點為 **31 紅、3 綠**；SI 原有 9 個全部通過，無既有節點失敗。
3. **範圍與接線**：本輪只改允許的 `tests/test_stage3_ab_contract_scope.py`，commit 使用 `test(stage3):`。T-37、T-39、T-43 系列確實驅動 harness，通過的守門列有接受／拒收對照。原工作樹維持乾淨。
4. **SPEC-GAPS**：第 1～8 項的定位未因本輪改變：生產端與 marker 驗收仍待後續實作；自訂介面仍待定稿；INFRA、daemon 分支與相對 `.py` 差異依既有裁決。第 9 項的模組層位置參數漏判是既有問題；字典比較誤判則由本輪引入，未見擁有者或編排者追認，不能僅以實作者標為「已知限制」結案。

實際測試命令：

```bash
export PATH=$(echo "$PATH" | tr ':' '\n' | grep -v '^/mnt/' | paste -sd:)
export PYTHONDONTWRITEBYTECODE=1
export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-stage3-stage3-dpr3-side-identity-target
export TMPDIR=/tmp/d3t2.T9RvvL
cd /tmp/d3r2.Zzj32o

heavy-slot serialwrap-dpr3 nice -n 10 env -u SERIALWRAP_LIVE_GATE \
  python3 -m pytest -p no:cacheprovider --basetemp "$TMPDIR/b" -q \
  tests/test_stage3_ab_contract_scope.py \
  tests/test_slice21_identity_pair.py \
  'tests/test_stage3_ab_diff.py::test_na_side_with_execution_evidence_is_violation[daemon_identity_row]' \
  tests/test_stage3_suites.py::test_verify_run_identity_a_side_classified \
  tests/test_stage3_suites.py::test_bridge_label_ignored_live_used \
  tests/test_stage3_suites.py::test_l23_empty_side_requires_no_identity \
  tests/test_stage3_suites_blackbox.py::test_blackbox_case_without_identity_row_violation \
  tests/test_stage3_suites_blackbox.py::test_source_commit_build_identity_uses_build_dir \
  tests/test_stage3_suites_blackbox.py::test_execution_environment_evidence_matches_location \
  tests/test_stage3_suites_blackbox_producers.py::test_blackbox_start_paths_write_identity_row \
  tests/test_stage3_suites_blackbox_producers.py::test_daemon_is_rust_follows_side_role \
  > review-pytest.log 2>&1
```

最後一行：`31 failed, 122 passed in 87.49s (0:01:27)`。

[完整測試輸出](/tmp/d3r2.Zzj32o/review-pytest.log)。未跑完整 pytest、cargo、Docker 或 bundle 測試。

**STAGE3-9ecba49-1 [Medium]** [tests/test_stage3_ab_contract_scope.py:862](tests/test_stage3_ab_contract_scope.py:862) — **T-43b 把純字典比較誤認為 auxiliary 宣告，拒收沒有啟動或授權行為的程式。**

具體輸入：在 `tests/contract_blackbox/p8_fixtures.py` 加入：

```python
def _review_role_matches(row):
    return row == {"role": "auxiliary"}
```

預期：只比較既有資料，不應新增宣告點。實際：`visit_operand()` 將 `ast.Dict` 交回一般掃描，其值被記為 auxiliary 宣告，T-43b 回報「白名單外宣告了輔助 daemon」。

已做兩層實測：

- 相同輸入：`f46f7dc2` 回傳空集合；`9ecba490` 回傳該函式。
- 僅在記憶體補入合法 `verify_bundle` 宣告後，完整 T-43b 通過；再加入上述純比較，完整 T-43b 失敗。未修改任何來源檔。

這會讓合法的身分資料比較被守門拒收。ID-6 限制的是 auxiliary **宣告點**，並未禁止字典比較寫法。

**確切修法**：比較運算元為字典時，以比較情境遞迴掃描鍵與值，排除純被比較的 auxiliary 值；其中若包含呼叫、keyword 或其他宣告行為，仍照常檢查。補上上述合法比較的通過對照，並保留比較式內 `start_daemon(..., role="auxiliary")` 必須被抓到的反例。

## 既有碼待辦（不計入結論）

- 模組層 `os.environ.setdefault("SW_D3_ROLE", "auxiliary")` 在前後兩版均漏判，屬 SPEC-GAP 9 的既有缺口。
- 前輪的重複 component 問題仍在：`tools/stage3/ab_diff.py:4155` 拒收同 component 多筆建置紀錄；多 bundle 的 S-G 紀錄方式仍待裁定。

## 對裁決的異議（不計入結論）

無。

結論：需修正