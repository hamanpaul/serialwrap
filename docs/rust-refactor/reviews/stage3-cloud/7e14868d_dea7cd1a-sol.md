## A 前輪 finding 核對

無。前輪沒有待修 finding，無累計未修項目。

## B 新發現

1. **規則核對：符合。**

   | 規則 | 實作位置與結果 |
   |---|---|
   | EN-1 | `tools/stage3/suites/l3_realhw.py:142`：保留 `is-enabled` 條件，`is-active` 僅增加接受 rc 4、`inactive` |
   | EN-2 | 已由 IN-8 取代，不屬本項 |
   | EN-3 | `regression/serialwrap_regression/plugin.py:170` 寫入來源；`l2_regression.py:112、377` 核對解析後路徑，逾時報告亦適用 |
   | EN-4 | `l2_regression.py:128、149、337`：略過特殊檔與帳密檔、記錄省略項目，拒收連結形式的報告根目錄與 `report.json` |
   | EN-5 | `f10_login_creds.py:44、73`、`f10_device_handoff.py:123`：兩處共用候選來源，不退回其他 profile 目錄 |
   | RS-1／RS-2 | 標記產生留給 PR B；本輪消費端已接入報告命名、來源辨識及 remote 資源名稱／清掃。L2、L3 均在外部命令前拒絕無效標記 |

   自行構造的 systemctl 錯誤、逾時、空輸出，以及 plugin 路徑缺漏、相對路徑、不存在、解析失敗等反例均被拒絕。未發現本輪新增「查不清楚卻放行」的路徑。

2. **無 Stage 3 設定：符合。** standalone 對照節點通過；原本已設定 `SERIALWRAP_PROFILE_DIR` 時改變 f10 來源，是 EN-5 明定的行為。

3. **測試與 FAIL 判定：符合。** 已逐一核對五個 commit；沒有 merge commit，`tests/`、契約與凍結鎖均未變更。未發現削弱斷言或新增產品 FAIL 降級路徑。非凍結 plugin 報告判 INFRA，符合 EN-3。

4. **實跑：驗收第 1 項完成；第 2 項未完成。** 為遵守 60 分鐘上限，第二批在累計約 59 分鐘時以 SIGINT 正常中斷，exit code 為 2，不能視為整批通過。

兩批均使用以下環境及前綴，保留 conftest，未使用 `--noconftest`：

```bash
export PATH=$(echo "$PATH" | tr ':' '\n' | grep -v '^/mnt/' | paste -sd:)
export TMPDIR=$(mktemp -d /tmp/sw.XXXXXX)
export PYTHONDONTWRITEBYTECODE=1
export CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-stage3-stage3-l23-engine-target
git rev-parse HEAD
git status --short
```

第一批命令：

```bash
heavy-slot serialwrap-l23a nice -n 10 env -u SERIALWRAP_LIVE_GATE \
  python3 -m pytest -p no:cacheprovider --basetemp "$TMPDIR/pytest" -q \
  tests/test_stage3_suites_l23.py tests/test_stage3_l23_producers.py \
  tests/test_realhw_cases.py tests/test_changelog_fragments.py \
  tests/test_resource_markers.py tests/test_stage3_no_exception_text.py
```

最後一行：

```text
321 passed in 636.72s (0:10:36)
```

A-1～A-6 的 15 個節點全部通過。

第二批重新建立 `TMPDIR`，命令：

```bash
heavy-slot serialwrap-l23a nice -n 10 env -u SERIALWRAP_LIVE_GATE \
  python3 -m pytest -p no:cacheprovider --basetemp "$TMPDIR/pytest" -q \
  tests/test_acceptance_cases.py tests/test_f7_failure_verdict.py \
  tests/test_p1oc_docs.py tests/test_p1oc_pt_quiet_oracle.py \
  tests/test_realhw_pin_gate.py tests/test_realhw_procobs.py \
  tests/test_regression_brcm_reboot.py tests/test_regression_guards.py \
  tests/test_regression_harness.py tests/test_regression_legacy_upgrade.py \
  tests/test_regression_pluginfiles.py tests/test_regression_preflight.py \
  tests/test_regression_usb_reattach.py tests/test_regression_windows_caps.py \
  tests/test_s1x_a6_holder_shape.py tests/test_stage0_f12_oracle.py \
  tests/test_stage0_hw_cases.py tests/test_stage3_ab_diff.py \
  tests/test_stage3_ab_manifest.py tests/test_stage3_ab_verdict.py \
  tests/test_stage3_contracts.py tests/test_stage3_dut_state.py \
  tests/test_stage3_suites.py tests/test_stage3_suites_blackbox.py \
  tests/test_stage3_suites_l23_endpoint_record.py tests/test_transfer_portability.py
```

中斷摘要最後一行：

```text
1780 passed, 1 skipped in 2896.71s (0:48:16)
```

`test_stage3_dut_state.py` 未完成；其後四個檔案未執行。唯一 skip 是 `test_stage0_f12_oracle.py:422` 的 Windows 原生測試。未執行含真 docker 測試、僅引用未改動 f09 的 `test_docker_upgrade.py`。

其他檢查：契約檢查與 `regen_lock.py --check` 均 rc 0；policy check 為 25 pass、0 fail、2 warn（R-19、R-22）。審查後 HEAD 仍為 `dea7cd1a`，工作樹乾淨；未修改檔案。

**NO FINDINGS。** 本結論限於本輪增量程式審查，驗收第 2 項仍有上述缺項。

## 既有碼待辦（不計入結論）

無。

## 對裁決的異議（不計入結論）

無。

結論：可放行