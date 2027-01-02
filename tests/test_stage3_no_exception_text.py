# tests/test_stage3_no_exception_text.py
"""Stage 3 小 PR「T5B／T3 回傳文字不含例外字串」的規則、情況表與紅燈測試。

依據：編排者裁決 s3.md「T6-1 第 10 輪」第 2 項（報告任何欄位不寫例外字串）、「T6-1 第 11 輪」第 2 項
（T5B `SuiteRun.notes` 與 T3 `verify_frozen` 違規字串只放型別與受控 code）、待辦「T5B／T3 回傳文字不含例外字串」、
2026-12-11 第 6 項（5B-2 在本項合併後 rebase；與 5B-1 共用的 notes 字串由本項統一改）。
盤點表（每個寫入點的 ID、現況與處置）見 PR 本文；本檔的列號 SN-xx／VF-xx 即盤點 ID。

== 規則（每條可測） ==========================================================================================

R1  回傳文字（`SuiteRun.notes` 每一項、`verify_frozen` 與其 helper 回傳的每一筆違規字串）只由固定模板與受控值組成。
    受控值僅有：例外標籤（R2）、識別字詞（R5）、可攜相對路徑（R4）、int／None／bool 字面、序號。
R2  例外標籤＝型別名稱；`HarnessError` 且 `code` 屬於原因碼登錄表者為 `HarnessError(<code>)`（子類別用子類別名稱）。
    標籤永不含例外訊息、`args`、`detail`、`__cause__`／`__context__` 的文字。
R3  標籤產生不得拋例外、不得呼叫例外物件的 `__str__`／`__repr__`；屬性讀取失敗或型別名稱不是 Python 識別字時
    退回 `Exception`。因此判定結果（status、rc、違規清單的筆數與順序）不因例外物件的內容而改變。
R4  回傳文字不得含絕對路徑（POSIX 或 Windows）、含 `..` 的路徑、控制字元（含換行）或非 ASCII 字元。manifest 宣告的
    可攜相對路徑（片段只含 `[A-Za-z0-9_.@+=-]`，以 `/` 分隔，總長 ≤256）可原樣保留（與 plan 格式一致）；其餘一律 `<withheld>`。
R5  外部自由文字不得直接內插：識別字詞（case id、suite 名、extra arg、component、board、目錄項目名）須符合
    `[A-Za-z0-9][A-Za-z0-9_.:+@=-]{0,127}`，行程 `comm` 須符合 `[A-Za-z0-9_.:+@=() -]{1,32}`，否則 `<withheld>`；
    數值只有 int／None／bool 照印，其他物件只記型別名稱；`git` stdout 只有 40～64 位小寫十六進位才照印。
R6  `verify_frozen` 的違規字串其冒號前前綴、順序、筆數不變（T6-1 以第一筆前綴分類）；`SuiteRun` 的 status、rc、
    identity 不變，只有 notes 的文字變。固定模板的違規（雜湊不符等）逐位元組不變。
R7  來源例外訊息不改，只在 sink 收斂；`required_cases.validate_current_lock` 回傳的自由文字清單不得逐字進入違規字串，
    每個來源錯誤改記 `required cases invalid: lock validation error <i>`（i 自 1 起）。
R8  以哨兵（絕對路徑、換行、非 ASCII、假密碼）經由例外訊息、`HarnessError.detail`、manifest 路徑、檔名、`comm`、
    token 注入時，回傳文字整份序列化後不含任何哨兵片段。
R9  產品程式的 f-string 不得直接內插 `except ... as NAME` 綁定的例外變數（AST 守門，防回退）。

== 情況表（維度：來源 × 觸發類型 × 內容；精確預期字串見各測試） ==================================================
payload 內容：P1 含路徑；P2 含多行；P3 含非 ASCII；P4 `HarnessError` 的 detail 同時含路徑、多行、非 ASCII、假密碼。
例外型 sink 一律跑 P1～P4；標籤依序為 `OSError`／`ValueError`／`RuntimeError`／`HarnessError(HARNESS_MANIFEST_INVALID)`。

來源＝notes（`{L}`＝上述標籤；`PLAIN`＝本檔使用的單案 id）
 N01  SN-04  一般例外／HarnessError × P1～P4   `run_side: {L} (PLAIN)`
 N02  SN-05  同上                                `endpoints.json write failed: {L} (cases: PLAIN)`
 N03  SN-15  同上                                `PLAIN: func-test result inspection failed: {L}`
 N04  SN-17  OSError／HarnessError 等（檔案缺漏／不可列舉）  `PLAIN: cannot enumerate bridge runs: {L}`（僅 OSError 型別走此 sink；其他型別由 N03、N10 兩個 sink 收斂）
 N05  SN-22  同上                                `PLAIN: cannot establish DUT reboot allowance: {L}`
 N06  SN-26  同上（docker 查詢）                 `PLAIN: docker cleanup query failed for <run_id>: {L}`
 N07  SN-32  同上                                `cannot load frozen cases for PLAIN: {L}`
 N08  SN-35  同上                                `PLAIN: cannot preserve func-test report: {L}`
 N09  SN-36  同上（啟動失敗）                    `PLAIN: func-test launch failed: {L}`
 N10  SN-37  同上                                `PLAIN: cannot inspect L1.5 evidence: {L}`
 N11  SN-38  同上                                `PLAIN: docker cleanup inspection failed: {L}`
 N12  SN-41  同上                                `PLAIN: suite timeout clock check failed: {L}`
 N13  SN-43  同上                                `PLAIN: l15 run: {L}`
 N14  SN-12  驗證失敗 × 非 int 的 rc（物件 repr 含哨兵）  `PLAIN: func-test rc is outside {0, 1}: _Evil`
 N15  SN-14  驗證失敗 × 非 bool 的 timed_out              `PLAIN: func-test timeout state is invalid: _Evil`
 N16  SN-18  檔案缺漏／異常 × 非標準目錄項目名（非 ASCII、空白）  `PLAIN: bridge run entry has a non-canonical name: <withheld>`
 N17  SN-30  驗證失敗 × manifest extra arg（含路徑、多行、非 ASCII）  `unsupported func-test extra argument: <withheld>`
                                                 （選項只留名稱：`--selftest-report=<path>` → `--selftest-report`）
 N18  SN-40  驗證失敗 × 行程 comm（含路徑、多行）          `leaked daemon scan excluded: pid=501 comm=<withheld> starttime=7000`
 N19  SN-06  驗證失敗 × 凍結 cases.yaml 的 suite 名       `unsupported runner: <withheld> (1 cases): PLAIN`
 N20  SN-08  驗證失敗 × manifest case id（含路徑、多行）   `run_side: ValueError (<withheld>)`
 N21  SN-19  檔案缺漏 × wire.ndjson 不可讀（OSError；其他型別由 N10 收斂）  `PLAIN: wire evidence unavailable: OSError`
 N22  SN-34  一般例外／HarnessError × 中斷（KeyboardInterrupt）後保存 report 失敗  `PLAIN: cannot preserve interrupted report: {L}`
             （中斷會再拋出而沒有 SuiteRun，note 只存在 `_guard_state["notes"]`，故以該狀態斷言）
 （POSIX symlink 項目名列見 tests/test_stage3_no_exception_text_posix.py）

來源＝notes／envelope reason（contract-blackbox adapter，5B-2；`BB`＝該測試檔使用的單案 id；測試在 tests/test_stage3_suites_blackbox.py 第 15 節）
 例外型 sink 帶「攔得到的型別家族」：oserror（只攔 OSError）、valueerror（UnicodeError／ValueError／RecursionError）、
 any（Exception）；每個家族另加「型別名稱含換行、路徑、憑證片段」的例外（R3：標籤退回 `Exception`），any 另含 HarnessError
 （標籤帶受控 code）。標籤規則與 N01～N13 相同。
 CB01  release manifest 不可讀（oserror）                     `release manifest unreadable: {L} (BB)`
 CB02  release manifest 不是合法 JSON（valueerror）            `release manifest is invalid: {L} (BB)`
 CB03  凍結 cases 載入失敗（any）                              `cannot load frozen cases: {L} (BB)`
 CB04  run 目錄建立失敗（oserror）                             `BB: cannot prepare run directory: {L}`
 CB05  pytest 子行程啟動失敗（any）                            `BB: contract-blackbox launch failed: {L}`
 CB06  l1 結果判讀失敗（any；envelope reason 為同一字串）      `BB: contract-blackbox result inspection failed: {L}`
 CB07  invariant 證據寫入失敗（oserror；reason 為同一字串）    `BB: cannot write invariant evidence: {L}`
 CB08  envelope 寫入失敗（oserror）                            `BB: cannot write runner observation: {L}`
 CB09  adapter 最外層例外（any）                               `BB: contract-blackbox run: {L}`
 CB10  例外物件的屬性讀取即拋例外（R3）× launch／outer_run     標籤仍精確、status 不變、run_side 不拋
 CB11  驗證失敗 × 行程 comm（含路徑、多行）                     `leaked daemon scan excluded: pid=501 comm=<withheld> starttime=7000`
 CB12  驗證失敗 × manifest case id（含路徑、多行；note 前綴與案例清單）  `<withheld>: case is not a contract-blackbox suite`、
                                                              `unsupported contract-blackbox extra argument: extra_args[0] (BB, <withheld>)`、
                                                              `<withheld>: contract-blackbox run: {L}`
 CB13  驗證失敗 × case id（`_evaluate` 的 problem 字串）       `required case skipped: <withheld>`
 CB14  固定模板不變（平台不支援）                              `unsupported contract-blackbox platform in 5B-2: windows (BB)`

來源＝違規字串（verify_frozen；除另註外為單一故障）
 V01  VF-01  驗證失敗 × 路徑      repo_root 不符            `["manifest repo_root mismatch"]`
 V02  VF-03  檔案缺漏 × 路徑      manifest 本身被刪         `file missing: manifest source`
 V03  VF-04  驗證失敗 × 路徑      manifest 本身被改         `manifest sha256 mismatch: manifest source`
 V04  VF-05  檔案缺漏 × 路徑      repo 內凍結檔被刪         `file missing: <allowed_differences 的 repo 相對路徑>`
 V05  VF-06  驗證失敗 × 路徑      repo 外絕對路徑 profile   `profile sha256 mismatch: <withheld>`
 V06  VF-05  檔案缺漏 × 路徑      repo 外絕對路徑 profile   `file missing: <withheld>`
 V07  VF-21  檔案缺漏 × 路徑      release manifest 被刪     `file missing: release manifest side B`
 V08  VF-23  檔案缺漏 × 路徑      bundle 元件被刪           `["file missing: side A cli"]`
 V09  VF-24  檔案缺漏 × 路徑      source-manifest／exit catalog 被刪  `file missing: <repo 相對常數>`
 V10  VF-19  HarnessError × P4    trusted pair map          `trusted pair map invalid: HarnessError(HARNESS_MANIFEST_INVALID)`
 V11  VF-30  HarnessError × P1～P4 verify_case_coverage      `required cases invalid: HarnessError(HARNESS_CASE_SET_INCOMPLETE)`
 V12  VF-26  驗證失敗 × 自由文字清單（含路徑、多行、非 ASCII）  `required cases invalid: lock validation error 1`、`… 2`
 V13  VF-28  驗證失敗 × git stdout 原文  `contract_revision mismatch: manifest <40 hex> repo <withheld>`
 V14  VF-08/11/14/15 驗證失敗 × 工作樹成員名（空白、非 ASCII、控制字元）  `tool revision tree mismatch: tools/stage3 extra <withheld>`
 V15  VF-31  驗證失敗 × manifest 的 case id、board  `unknown case: <withheld>`、`authorization board not in dut: <withheld>`

== 情況表列 → 測試對照（斷言皆為精確值） =======================================================================
 N01  test_notes_exact_for_exception_sinks[run_side-*]            notes == ("run_side: {L} (PLAIN)",)，status／rc 精確
 N02  …[endpoints_write-*]   N03 …[verdict_inspection-*]   N04 …[enumerate_bridge_runs-*]   N05 …[reboot_allowance-*]
 N06  …[docker_query-*]      N07 …[load_rows-*]            N08 …[preserve_report-*]        N09 …[launch-*]
 N10  …[inspect_evidence-*]  N11 …[docker_inspection-*]    N12 …[clock_check-*]            N13 …[l15_run-*]
 N14  test_notes_rc_and_timeout_objects_are_typed[rc]         N15 …[timed_out]
 N16  test_notes_non_canonical_bridge_entry_name_is_withheld  N17 test_notes_extra_arg_token_is_withheld、test_notes_extra_arg_option_keeps_only_the_name[*]
 N18  test_notes_excluded_process_comm_is_sanitized           N19 test_notes_unsupported_suite_name_is_withheld
 N20  test_notes_case_id_token_is_withheld
 N21  …[wire_evidence-*]        N22  test_notes_interrupted_report_preserve_failure_has_label_only[*]
 V01  test_frozen_repo_root_mismatch_has_no_paths             V02/V03 test_frozen_manifest_source_has_no_paths[missing|changed]
 V04  test_frozen_repo_file_missing_uses_repo_relative_path   V05/V06 test_frozen_external_profile_path_is_withheld[changed|missing]
 V07  test_frozen_release_manifest_missing_has_no_paths       V08 test_verify_bundle_missing_component_has_no_paths
 V09  test_frozen_source_manifest_and_catalog_missing_use_relative_paths
 V10  test_frozen_trusted_pair_map_invalid_has_only_code      V11 test_frozen_case_coverage_harness_error_has_only_code[P1..P4]
 V12  test_frozen_lock_errors_are_replaced_by_serial_numbers  V13 test_frozen_contract_revision_stdout_is_withheld
 V14  test_tool_tree_member_names_are_withheld                V15 test_case_coverage_identifier_tokens_are_withheld
 R1/R8 test_sentinel_never_reaches_notes[…]（總檢查，所有例外型 sink × P1～P4）、test_sentinel_never_reaches_violations（V 列）
 R2/R3 test_safe_text_*（單元）、test_exploding_exception_objects_do_not_change_the_outcome
 CB01～CB09  test_stage3_suites_blackbox.py::test_blackbox_exception_sinks_record_only_the_controlled_label[<sink>-<payload>]
             （note 精確值、status／rc、整份 notes 與寫出的檔不含哨兵；紅燈基準＝型別名稱含哨兵與 HarnessError 的 code 兩類 payload）
 CB06～CB08  test_stage3_suites_blackbox.py::test_blackbox_envelope_reason_and_notes_share_the_controlled_label
 CB10        test_stage3_suites_blackbox.py::test_blackbox_exploding_exception_objects_do_not_change_the_outcome
 CB11        test_stage3_suites_blackbox.py::test_blackbox_excluded_process_comm_is_sanitized
 CB12        test_stage3_suites_blackbox.py::test_blackbox_case_id_tokens_are_withheld_in_notes_and_labels、
             test_blackbox_outer_exception_note_prefix_withholds_a_free_text_case_id
 CB13        test_stage3_suites_blackbox.py::test_blackbox_required_case_skipped_note_withholds_a_free_text_case_id
 CB14        test_stage3_suites_blackbox.py::test_blackbox_unsupported_platform_note_keeps_the_controlled_template
 R9    test_products_never_interpolate_bound_exception_variables（f-string）、test_products_never_read_exception_text_outside_raise
       （str()／repr()／`%`／.format()／.args／.detail）及兩支守門自測 test_ast_guard_detects_the_historical_leak_shapes、
       test_exception_text_guard_detects_non_fstring_leak_shapes；守門對象 GUARDED_PRODUCTS 含 contract_blackbox.py，
       test_guarded_products_cover_every_suite_adapter 防止新增 adapter 漏列
 R6    既有 tests/test_stage3_ab_manifest*.py、tests/test_stage3_suites*.py 的其餘斷言（前綴、固定模板不變）
"""
from __future__ import annotations

import ast
import dataclasses
import importlib
import json
import re
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

import pytest

from fakes_yaml import cached_yaml  # noqa: F401 - 匯入即啟用 YAML 解析快取（issue 516）
import fakes_suites as fs
import stage3_fakes as fakes
from test_stage3_ab_manifest import (  # noqa: F401  (autouse fixture 需在本模組的命名空間內才會生效)
    _ToolRevisionRecordingRunner,
    _load,
    _pin_seed_source_for_fake_repositories,
    _pin_tools_identity_for_direct_frozen_checks,
    _read_json,
    _repo_snapshot,
    _trusted_source_reader,
    _verify,
    _write_json,
)
from test_stage3_suites import NOW, PLAIN, _flag, _manifests, make_ctx  # noqa: F401
from tools.stage3 import ab_manifest
from tools.stage3.reason_codes import HarnessError

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]

# 哨兵：絕對路徑、換行、非 ASCII、假密碼各出現一次以上。
SENT_PATH = "/sentinel_root/secret dir/cfg.yaml"
SENT_FORBIDDEN = ("/sentinel_root/", "sentinel_root", "secret dir", "hunter2", "PASSWORD", "密碼", "パスワード", "ünï", "\n")
SENT_DETAIL = f"cannot open {SENT_PATH}\nPASSWORD=hunter2 密碼=パスワード ünï"

PAYLOADS: dict[str, tuple[BaseException, str]] = {
    "p1-path": (OSError(f"[Errno 2] No such file or directory: '{SENT_PATH}'"), "OSError"),
    "p2-multiline": (ValueError("first line\nsecond line PASSWORD=hunter2"), "ValueError"),
    "p3-non-ascii": (RuntimeError("非 ASCII 密碼=パスワード ünï"), "RuntimeError"),
    "p4-harness": (HarnessError("HARNESS_MANIFEST_INVALID", SENT_DETAIL), "HarnessError(HARNESS_MANIFEST_INVALID)"),
}
PAYLOAD_IDS = tuple(PAYLOADS)


def _raise(exc: BaseException):
    def thrower(*_args: Any, **_kwargs: Any):
        raise exc
    return thrower


def _assert_clean(value: Any) -> None:
    """整份回傳文字（逐項）不含任何哨兵片段。"""
    items = [value] if isinstance(value, str) else [str(item) for item in value]
    for item in items:
        for fragment in SENT_FORBIDDEN:
            assert fragment not in item, (fragment, item)


class _Evil:
    """repr／str 都含哨兵的物件，用於 rc、timed_out 等外部輸入欄位。"""

    def __repr__(self) -> str:
        return f"{SENT_PATH}\nPASSWORD=hunter2 密碼"

    __str__ = __repr__


# ---------------------------------------------------------------- 單元：safe_text（R2～R5）


def _safe_text() -> Any:
    return importlib.import_module("tools.stage3.safe_text")


def test_safe_text_exception_label_uses_type_name_and_registered_code_only():
    label = _safe_text().exception_label
    assert label(ValueError(SENT_DETAIL)) == "ValueError"
    assert label(OSError(2, SENT_PATH)) == "FileNotFoundError"  # errno 2 會建出子類別
    assert label(HarnessError("HARNESS_MANIFEST_INVALID", SENT_DETAIL)) == "HarnessError(HARNESS_MANIFEST_INVALID)"
    assert label(HarnessError("HARNESS_CASE_SET_INCOMPLETE")) == "HarnessError(HARNESS_CASE_SET_INCOMPLETE)"

    class Sub(HarnessError):
        pass

    assert label(Sub("HARNESS_ARTIFACT_MISMATCH", SENT_DETAIL)) == "Sub(HARNESS_ARTIFACT_MISMATCH)"
    forged = HarnessError("HARNESS_MANIFEST_INVALID", SENT_DETAIL)
    forged.code = "HARNESS_NOT_REGISTERED"
    assert label(forged) == "HarnessError"
    forged.code = SENT_DETAIL
    assert label(forged) == "HarnessError"
    assert label(type("weird\nname", (Exception,), {})(SENT_DETAIL)) == "Exception"
    assert label(type("N" * 65, (Exception,), {})()) == "Exception"


def test_safe_text_exploding_exception_objects_never_raise():
    label = _safe_text().exception_label

    class ExplodingCode(HarnessError):
        def __init__(self) -> None:
            Exception.__init__(self, SENT_DETAIL)

        @property
        def code(self):
            raise RuntimeError(SENT_DETAIL)

        @property
        def detail(self):
            raise RuntimeError(SENT_DETAIL)

        def __str__(self):
            raise RuntimeError(SENT_DETAIL)

        __repr__ = __str__

    class Meta(type):
        @property
        def __name__(cls):  # type: ignore[override]
            raise RuntimeError(SENT_DETAIL)

    Weird = Meta("Weird", (Exception,), {})
    assert label(ExplodingCode()) == "ExplodingCode"
    assert label(Weird(SENT_DETAIL)) == "Exception"


def test_safe_text_token_name_and_path_labels():
    st = _safe_text()
    assert st.WITHHELD == "<withheld>"
    for good in ("FT-001", "S3-L15-RELEASE-AB-LINUX", "a.b:c+d@e=f-g_h", "0", "x" * 128):
        assert st.token_label(good) == good
    for bad in ("", "a b", "é", "a\nb", "/x", "x" * 129, "-x", ".x", None, 5, SENT_PATH, SENT_DETAIL):
        assert st.token_label(bad) == "<withheld>", bad
    for good in ("gpg-agent", "(sd-pam)", "Web Content", "a_b.c:d+e@f=g-h", "x" * 32):
        assert st.name_label(good) == good
    for bad in ("", "x" * 33, "a/b", "a\nb", "é", None, SENT_DETAIL):
        assert st.name_label(bad) == "<withheld>", bad
    for good in ("tests/acceptance/cases.yaml", "tools/stage3", "contracts", "reports/Tracked.json", "a-b/c_d.e@f+g=h",
                 "tests/acceptance/stage_exits.json"):
        assert st.path_label(good) == good
    for bad in ("", "/abs/x", "C:\\x\\y", "reports\\x", "a/../b", "a//b", "./a", "a/", "a b", "a\nb", "é/x", "../x",
                "x/" * 130, SENT_PATH, None, 5):
        assert st.path_label(bad) == "<withheld>", bad


def test_safe_text_option_label_keeps_only_the_option_name():
    st = _safe_text()
    for token, shown in (
        ("--repeat", "--repeat"),
        ("--repeat=5", "--repeat"),
        ("--selftest-report=/other/report.json", "--selftest-report"),
        ("-v", "-v"),
        ("unexpected-token", "unexpected-token"),
        ("--a=b=c", "--a"),
        ("--", "<withheld>"),
        ("---x", "<withheld>"),
        ("--x y", "<withheld>"),
        ("--é", "<withheld>"),
        ("--" + "x" * 65, "<withheld>"),
        ("", "<withheld>"),
        (None, "<withheld>"),
        (SENT_PATH, "<withheld>"),
        (SENT_DETAIL, "<withheld>"),
    ):
        assert st.option_label(token) == shown, token


def test_safe_text_value_label_and_hex_label():
    st = _safe_text()
    assert [st.value_label(v) for v in (0, 7, -3, True, False, None)] == ["0", "7", "-3", "True", "False", "None"]
    assert st.value_label(_Evil()) == "_Evil"
    assert st.value_label(1.5) == "float"
    assert st.value_label(SENT_DETAIL) == "str"
    assert st.value_label(type("weird\nname", (), {})()) == "object"
    assert st.hex_label("a" * 40) == "a" * 40
    assert st.hex_label("a" * 64) == "a" * 64
    for bad in ("", "A" * 40, "a" * 39, "a" * 65, SENT_DETAIL, None):
        assert st.hex_label(bad) == "<withheld>", bad


# ---------------------------------------------------------------- notes：例外型 sink（N01～N13）


def _suites_mod() -> Any:
    return importlib.import_module("tools.stage3.suites")


def _l15_mod() -> Any:
    return importlib.import_module("tools.stage3.suites.l15_functest")


def _inject_run_side(ctx, mp, exc):
    mp.setattr(_suites_mod(), "_read_case_rows", _raise(exc))


def _inject_endpoints_write(ctx, mp, exc):
    mp.setattr(_suites_mod(), "_write_json", _raise(exc))


def _inject_verdict_inspection(ctx, mp, exc):
    mp.setattr(_l15_mod(), "_result_run_is_verifiable", _raise(exc))


def _inject_enumerate_bridge_runs(ctx, mp, exc):
    original = Path.iterdir

    def iterdir(self):
        if self.name == "bridge":
            raise exc
        return original(self)

    mp.setattr(Path, "iterdir", iterdir)


def _inject_wire_evidence(ctx, mp, exc):
    original = Path.read_text

    def read_text(self, *args, **kwargs):
        if self.name == "wire.ndjson":
            raise exc
        return original(self, *args, **kwargs)

    mp.setattr(Path, "read_text", read_text)


def _inject_reboot_allowance(ctx, mp, exc):
    mp.setattr(_l15_mod(), "_case_reboot_count", _raise(exc))


def _inject_docker_query(ctx, mp, exc):
    ctx.runner.raise_on("docker:", exc)


def _inject_load_rows(ctx, mp, exc):
    mp.setattr(_l15_mod(), "_load_rows", _raise(exc))


def _inject_preserve_report(ctx, mp, exc):
    mp.setattr(_l15_mod(), "_save_root_report", _raise(exc))


def _inject_launch(ctx, mp, exc):
    ctx.runner.raise_on("functest:", exc)


def _inject_inspect_evidence(ctx, mp, exc):
    mp.setattr(_l15_mod(), "_identity_from_reports", _raise(exc))


def _inject_docker_inspection(ctx, mp, exc):
    mp.setattr(_l15_mod(), "_docker_checks", _raise(exc))


def _inject_clock_check(ctx, mp, exc):
    module = _l15_mod()
    state = {"armed": False}
    original_match = module.release_match_paths
    original_clock = module._clock_value

    def arm(*args, **kwargs):
        value = original_match(*args, **kwargs)
        state["armed"] = True
        return value

    def clock_value(clock):
        if state["armed"]:
            state["armed"] = False
            raise exc
        return original_clock(clock)

    mp.setattr(module, "release_match_paths", arm)
    mp.setattr(module, "_clock_value", clock_value)


def _inject_l15_run(ctx, mp, exc):
    mp.setattr(_l15_mod(), "_run_impl", _raise(exc))


# 每列：(id, 注入函式, docker?, 預期 notes 的產生方式, 預期 (status, rc), 是否為單筆完整 tuple)
# 預期 note 內的 {L} 為例外標籤，{RUN} 為本次 docker run_id。
EXCEPTION_SINKS: dict[str, dict[str, Any]] = {
    "run_side": dict(inject=_inject_run_side, note=f"run_side: {{L}} ({PLAIN})", exact=True,
                     outcome=("INFRA_ERROR", None)),
    "endpoints_write": dict(inject=_inject_endpoints_write, note=f"endpoints.json write failed: {{L}} (cases: {PLAIN})",
                            exact=True, outcome=("INFRA_ERROR", 0)),
    "verdict_inspection": dict(inject=_inject_verdict_inspection,
                               note=f"{PLAIN}: func-test result inspection failed: {{L}}", exact=False,
                               outcome=("INFRA_ERROR", 0)),
    # `_run_directories` 只攔 OSError；其他例外型別由外層的 _case_verdict／_identity_from_reports 兩個 sink 收斂。
    "enumerate_bridge_runs": dict(inject=_inject_enumerate_bridge_runs,
                                  note=f"{PLAIN}: cannot enumerate bridge runs: {{L}}", exact=False,
                                  other_notes=(f"{PLAIN}: func-test result inspection failed: {{L}}",
                                               f"{PLAIN}: cannot inspect L1.5 evidence: {{L}}"),
                                  outcome=("INFRA_ERROR", 0)),
    # `_verify_generation` 只攔 OSError／UnicodeError；其他例外型別由外層 `_identity_from_reports` 的 sink 收斂。
    "wire_evidence": dict(inject=_inject_wire_evidence,
                          note=f"{PLAIN}: wire evidence unavailable: {{L}}", exact=False,
                          other_notes=(f"{PLAIN}: cannot inspect L1.5 evidence: {{L}}",),
                          outcome=("INFRA_ERROR", 0)),
    "reboot_allowance": dict(inject=_inject_reboot_allowance,
                             note=f"{PLAIN}: cannot establish DUT reboot allowance: {{L}}", exact=False,
                             outcome=("INFRA_ERROR", 0)),
    "docker_query": dict(inject=_inject_docker_query, docker=True,
                         note=f"{PLAIN}: docker cleanup query failed for {{RUN}}: {{L}}", exact=False,
                         outcome=("INFRA_ERROR", 0)),
    "load_rows": dict(inject=_inject_load_rows, note=f"cannot load frozen cases for {PLAIN}: {{L}}", exact=True,
                      outcome=("INFRA_ERROR", None)),
    "preserve_report": dict(inject=_inject_preserve_report,
                            note=f"{PLAIN}: cannot preserve func-test report: {{L}}", exact=False,
                            outcome=("INFRA_ERROR", 0)),
    "launch": dict(inject=_inject_launch, note=f"{PLAIN}: func-test launch failed: {{L}}", exact=False,
                   outcome=("INFRA_ERROR", None)),
    "inspect_evidence": dict(inject=_inject_inspect_evidence,
                             note=f"{PLAIN}: cannot inspect L1.5 evidence: {{L}}", exact=False,
                             outcome=("INFRA_ERROR", 0)),
    "docker_inspection": dict(inject=_inject_docker_inspection, docker=True,
                              note=f"{PLAIN}: docker cleanup inspection failed: {{L}}", exact=True,
                              outcome=("INFRA_ERROR", 0)),
    "clock_check": dict(inject=_inject_clock_check, note=f"{PLAIN}: suite timeout clock check failed: {{L}}",
                        exact=True, outcome=("INFRA_ERROR", 0)),
    "l15_run": dict(inject=_inject_l15_run, note=f"{PLAIN}: l15 run: {{L}}", exact=True,
                    outcome=("INFRA_ERROR", None)),
}
SINK_IDS = tuple(EXCEPTION_SINKS)


def _run_sink(make_ctx, monkeypatch, sink_id: str, payload_id: str):
    sink = EXCEPTION_SINKS[sink_id]
    exc, label = PAYLOADS[payload_id]
    ctx = make_ctx(case_ids=(PLAIN,), docker=bool(sink.get("docker")))
    sink["inject"](ctx, monkeypatch, exc)
    inst, result = ctx.run("B")
    templates = [sink["note"]]
    if "other_notes" in sink and not isinstance(exc, OSError):
        templates = list(sink["other_notes"])
    notes = []
    for template in templates:
        note = template.replace("{L}", label)
        if "{RUN}" in note:
            note = note.replace("{RUN}", _manifests(inst.report_dir)[0]["run_id"])
        notes.append(note)
    return result, notes


@pytest.mark.parametrize("payload_id", PAYLOAD_IDS)
@pytest.mark.parametrize("sink_id", SINK_IDS)
def test_notes_exact_for_exception_sinks(make_ctx, monkeypatch, sink_id, payload_id):
    result, expected = _run_sink(make_ctx, monkeypatch, sink_id, payload_id)
    sink = EXCEPTION_SINKS[sink_id]
    for note in expected:
        assert note in result.notes, result.notes
    if sink["exact"]:
        assert result.notes == tuple(expected)
    assert (result.status, result.rc) == sink["outcome"]


@pytest.mark.parametrize("payload_id", PAYLOAD_IDS)
@pytest.mark.parametrize("sink_id", SINK_IDS)
def test_sentinel_never_reaches_notes(make_ctx, monkeypatch, sink_id, payload_id):
    """R1／R8 總檢查：不論哪個 sink、哪種 payload，整份 notes 序列化後都不含哨兵。"""
    result, _note = _run_sink(make_ctx, monkeypatch, sink_id, payload_id)
    _assert_clean(list(result.notes))


def test_exploding_exception_objects_do_not_change_the_outcome(make_ctx, monkeypatch):
    """R3：產生標籤時屬性讀取就會拋例外的例外物件，不得改變 status／rc 或讓 run_side 拋出。"""

    class ExplodingCode(HarnessError):
        def __init__(self) -> None:
            Exception.__init__(self, SENT_DETAIL)

        @property
        def code(self):
            raise RuntimeError(SENT_DETAIL)

        def __str__(self):
            raise RuntimeError(SENT_DETAIL)

        __repr__ = __str__

    ctx = make_ctx(case_ids=(PLAIN,))
    monkeypatch.setattr(_suites_mod(), "_read_case_rows", _raise(ExplodingCode()))
    _inst, result = ctx.run("B")
    assert (result.status, result.rc) == ("INFRA_ERROR", None)
    assert result.notes == (f"run_side: ExplodingCode ({PLAIN})",)


@pytest.mark.parametrize("payload_id", PAYLOAD_IDS)
def test_notes_interrupted_report_preserve_failure_has_label_only(make_ctx, monkeypatch, payload_id):
    """N22：中斷後保存 report 失敗的 note。中斷（KeyboardInterrupt）會再拋出而沒有 SuiteRun，
    note 只存在 `_guard_state["notes"]`，因此攔截 `_run_impl` 取得該狀態後斷言精確值。"""
    exc, label = PAYLOADS[payload_id]
    ctx = make_ctx(case_ids=(PLAIN,))
    ctx.runner.raise_on("functest:", KeyboardInterrupt())
    monkeypatch.setattr(_l15_mod(), "_save_root_report", _raise(exc))
    captured: dict[str, Any] = {}
    original = _l15_mod()._run_impl

    def spy(*args: Any, **kwargs: Any):
        captured["state"] = kwargs["_guard_state"]
        return original(*args, **kwargs)

    monkeypatch.setattr(_l15_mod(), "_run_impl", spy)
    with pytest.raises(KeyboardInterrupt):
        ctx.run("B")
    notes = captured["state"]["notes"]
    assert notes == [f"{PLAIN}: cannot preserve interrupted report: {label}"]
    _assert_clean(notes)


# ---------------------------------------------------------------- notes：非例外輸入（N14～N20）


@pytest.mark.parametrize("field", ["rc", "timed_out"])
def test_notes_rc_and_timeout_objects_are_typed(make_ctx, field):
    ctx = make_ctx(case_ids=(PLAIN,))
    real = ctx.runner

    def runner(argv, **kwargs):
        result = real(argv, **kwargs)
        if "runner.py" not in " ".join(map(str, argv)):
            return result
        values = {"rc": result.rc, "timed_out": result.timed_out, "elapsed_s": result.elapsed_s,
                  "stdout": result.stdout, "stderr": result.stderr}
        values[field] = _Evil()
        return SimpleNamespace(**values)

    runner.spawn = real.spawn  # type: ignore[attr-defined]
    ctx.runner = runner  # type: ignore[assignment]
    _inst, result = ctx.run("B")
    if field == "rc":
        expected = f"{PLAIN}: func-test rc is outside {{0, 1}}: _Evil"
    else:
        expected = f"{PLAIN}: func-test timeout state is invalid: _Evil"
    assert expected in result.notes, result.notes
    assert result.status == "INFRA_ERROR"
    _assert_clean(list(result.notes))


def test_notes_non_canonical_bridge_entry_name_is_withheld(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN,))
    real = ctx.runner

    def runner(argv, **kwargs):
        result = real(argv, **kwargs)
        bridge = Path(_flag(list(argv), "--report-dir") or "") / PLAIN / "bridge"
        if bridge.is_dir():
            (bridge / "ünï secret").mkdir(exist_ok=True)
        return result

    runner.spawn = real.spawn  # type: ignore[attr-defined]
    ctx.runner = runner  # type: ignore[assignment]
    _inst, result = ctx.run("B")
    assert f"{PLAIN}: bridge run entry has a non-canonical name: <withheld>" in result.notes, result.notes
    assert result.status == "INFRA_ERROR"
    _assert_clean(list(result.notes))


def test_notes_extra_arg_token_is_withheld(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN,))
    m = dataclasses.replace(ctx.m, suite=dataclasses.replace(ctx.m.suite, extra_args=(SENT_DETAIL,)))
    _inst, result = ctx.run("B", m=m)
    assert result.notes == ("unsupported func-test extra argument: <withheld>",)
    assert (result.status, result.rc) == ("INFRA_ERROR", None)


@pytest.mark.parametrize(
    ("token", "shown"),
    [
        ("--selftest-report=/sentinel_root/secret dir/r.json", "--selftest-report"),
        ("--repeat=5", "--repeat"),
        ("--case", "--case"),
        ("unexpected-token", "unexpected-token"),
        ("--" + SENT_DETAIL, "<withheld>"),
    ],
)
def test_notes_extra_arg_option_keeps_only_the_name(make_ctx, token, shown):
    ctx = make_ctx(case_ids=(PLAIN,))
    m = dataclasses.replace(ctx.m, suite=dataclasses.replace(ctx.m.suite, extra_args=(token,)))
    _inst, result = ctx.run("B", m=m)
    assert result.notes == (f"unsupported func-test extra argument: {shown}",)
    assert (result.status, result.rc) == ("INFRA_ERROR", None)


def test_notes_excluded_process_comm_is_sanitized(make_ctx):
    from tools.stage3 import release_check

    ctx = make_ctx(case_ids=(PLAIN,))
    side = ctx.side("A")
    excluded = (
        release_check.ExcludedProcess(501, SENT_DETAIL, 7000),
        release_check.ExcludedProcess(502, "(sd-pam)", 6000),
    )
    probe = fs.RecordingProbe(scan={str(side.daemon_exe): [release_check.ExeScan(pids=(), excluded=excluded)]})
    _inst, result = ctx.run("A", probe=probe, not_before=12345)
    assert result.status == "PASS", result.notes
    assert result.notes == (
        "leaked daemon scan excluded: pid=501 comm=<withheld> starttime=7000",
        "leaked daemon scan excluded: pid=502 comm=(sd-pam) starttime=6000",
    )


def test_notes_unsupported_suite_name_is_withheld(make_ctx, monkeypatch):
    suites = _suites_mod()
    ctx = make_ctx(case_ids=(PLAIN,))
    original = suites._read_case_rows

    def rows(m):
        data = {key: dict(value) for key, value in original(m).items()}
        data[PLAIN]["suite"] = SENT_DETAIL
        return data

    monkeypatch.setattr(suites, "_read_case_rows", rows)
    _inst, result = ctx.run("B")
    assert result.notes == (f"unsupported runner: <withheld> (1 cases): {PLAIN}",)
    assert (result.status, result.rc) == ("INFRA_ERROR", None)


def test_notes_case_id_token_is_withheld(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN,))
    m = dataclasses.replace(ctx.m, case_ids=(SENT_DETAIL,))
    _inst, result = ctx.run("B", m=m)
    assert result.notes == ("run_side: ValueError (<withheld>)",)
    assert (result.status, result.rc) == ("INFRA_ERROR", None)


# ---------------------------------------------------------------- 違規字串：verify_frozen（V01～V15）


def _frozen(tmp_path: Path, **kwargs: Any):
    path = fakes.write_ab_manifest(tmp_path, platform="linux", layer="l1.5", stage="3", **kwargs)
    return path, _load(path, repo_root=tmp_path)


def test_frozen_repo_root_mismatch_has_no_paths(tmp_path):
    _path, manifest = _frozen(tmp_path)
    other = tmp_path.parent / f"{tmp_path.name}-other-root"
    other.mkdir()
    violations = ab_manifest.verify_frozen(manifest, repo_root=other)
    assert violations == ["manifest repo_root mismatch"]


@pytest.mark.parametrize("operation", ["missing", "changed"])
def test_frozen_manifest_source_has_no_paths(tmp_path, operation):
    path, manifest = _frozen(tmp_path)
    if operation == "missing":
        path.unlink()
        expected = "file missing: manifest source"
    else:
        doc = _read_json(path)
        doc["run_id"] = "changed-after-load"
        _write_json(path, doc)
        expected = "manifest sha256 mismatch: manifest source"
    violations = _verify(manifest, tmp_path)
    assert expected in violations
    assert [item for item in violations if "manifest source" in item] == [expected]
    for item in violations:
        assert str(tmp_path) not in item, item


def test_frozen_repo_file_missing_uses_repo_relative_path(tmp_path):
    _path, manifest = _frozen(tmp_path)
    relative = manifest.allowed_differences.path
    assert re.fullmatch(r"[A-Za-z0-9_./-]+", relative) and not relative.startswith("/")
    (tmp_path / relative).unlink()
    violations = _verify(manifest, tmp_path)
    assert f"file missing: {relative}" in violations
    for item in violations:
        assert str(tmp_path) not in item, item


@pytest.mark.parametrize("operation", ["changed", "missing"])
def test_frozen_external_profile_path_is_withheld(tmp_path, operation):
    path = fakes.write_ab_manifest(tmp_path)
    private_profile = tmp_path.parent / f"{tmp_path.name}-private-profile.yaml"
    private_profile.write_text("profile: private\n", encoding="utf-8")
    doc = _read_json(path)
    doc["profile_files"] = [{"path": str(private_profile), "sha256": fakes.sha256_file(private_profile)}]
    _write_json(path, doc)
    manifest = _load(path, repo_root=tmp_path)
    assert _verify(manifest, tmp_path) == []
    if operation == "changed":
        private_profile.write_text("profile: changed\n", encoding="utf-8")
        expected = "profile sha256 mismatch: <withheld>"
    else:
        private_profile.unlink()
        expected = "file missing: <withheld>"
    violations = _verify(manifest, tmp_path)
    assert expected in violations
    for item in violations:
        assert str(private_profile) not in item and str(tmp_path) not in item, item


def test_frozen_release_manifest_missing_has_no_paths(tmp_path):
    _path, manifest = _frozen(tmp_path)
    (tmp_path / manifest.sides[1].release_manifest.path).unlink()
    violations = _verify(manifest, tmp_path)
    assert "file missing: release manifest side B" in violations
    for item in violations:
        assert str(tmp_path) not in item, item


def test_verify_bundle_missing_component_has_no_paths(tmp_path):
    _path, manifest = _frozen(tmp_path)
    side = manifest.sides[0]
    cli = Path(side.bundle_dir) / side.manifest_doc["components"]["cli"]["path"]
    cli.unlink()
    violations = ab_manifest.verify_bundle(side.bundle_dir, side.manifest_doc, label="side A")
    assert violations == ["file missing: side A cli"]


@pytest.mark.parametrize("target", ["source-manifest", "exit-catalog"])
def test_frozen_source_manifest_and_catalog_missing_use_relative_paths(tmp_path, target):
    _path, manifest = _frozen(tmp_path)
    relative = ("docs/rust-refactor/evidence/denominators/source-manifest.json" if target == "source-manifest"
                else "tests/acceptance/stage_exits.json")
    (tmp_path / relative).unlink()
    violations = _verify(manifest, tmp_path)
    assert f"file missing: {relative}" in violations
    for item in violations:
        assert str(tmp_path) not in item, item


def _windows_frozen(tmp_path: Path):
    from test_stage3_ab_manifest import _windows_l15_transport_fixture

    path = _windows_l15_transport_fixture(tmp_path)
    return path, _load(path, repo_root=tmp_path)


def test_frozen_trusted_pair_map_invalid_has_only_code(tmp_path, monkeypatch):
    _path, manifest = _windows_frozen(tmp_path)
    monkeypatch.setattr(ab_manifest, "_validate_windows_l15_transport",
                        _raise(HarnessError("HARNESS_MANIFEST_INVALID", SENT_DETAIL)))
    violations = _verify(manifest, tmp_path)
    assert "trusted pair map invalid: HarnessError(HARNESS_MANIFEST_INVALID)" in violations
    _assert_clean(violations)


COVERAGE_DETAILS = {
    "p1-path": f"required cases invalid: cannot read frozen cases: [Errno 2] {SENT_PATH}",
    "p2-multiline": "required cases invalid: first line\nsecond line PASSWORD=hunter2",
    "p3-non-ascii": "required cases invalid: 非 ASCII 密碼=パスワード ünï",
    "p4-harness": SENT_DETAIL,
}


@pytest.mark.parametrize("detail_id", tuple(COVERAGE_DETAILS))
def test_frozen_case_coverage_harness_error_has_only_code(tmp_path, monkeypatch, detail_id):
    _path, manifest = _frozen(tmp_path)
    exc = HarnessError("HARNESS_CASE_SET_INCOMPLETE", COVERAGE_DETAILS[detail_id])
    monkeypatch.setattr(ab_manifest, "verify_case_coverage", _raise(exc))
    violations = _verify(manifest, tmp_path)
    assert violations[-1] == "required cases invalid: HarnessError(HARNESS_CASE_SET_INCOMPLETE)"
    _assert_clean(violations)


def test_frozen_lock_errors_are_replaced_by_serial_numbers(tmp_path, monkeypatch):
    _path, manifest = _frozen(tmp_path)
    errors = [f"無法讀取目前來源 manifest：{SENT_PATH}", f"PR base 的 cases.yaml 不是有效 YAML：\n{SENT_DETAIL}"]
    monkeypatch.setattr(ab_manifest, "_stage3_lock_errors", lambda *a, **k: list(errors))
    violations = _verify(manifest, tmp_path)
    tail = [item for item in violations if item.startswith("required cases invalid:")]
    assert tail == ["required cases invalid: lock validation error 1", "required cases invalid: lock validation error 2"]
    _assert_clean(violations)


def test_frozen_contract_revision_stdout_is_withheld(tmp_path, monkeypatch):
    _path, manifest = _frozen(tmp_path)
    original = _ToolRevisionRecordingRunner.__call__

    def call(self, argv, **kwargs):
        args = list(argv)
        if args and args[0] == "git" and "rev-parse" in args and args[-1] == "HEAD:contracts":
            return dataclasses.replace(original(self, argv, **kwargs), stdout=SENT_DETAIL + "\n")
        return original(self, argv, **kwargs)

    monkeypatch.setattr(_ToolRevisionRecordingRunner, "__call__", call)
    violations = _verify(manifest, tmp_path)
    assert f"contract_revision mismatch: manifest {manifest.contract_revision} repo <withheld>" in violations
    _assert_clean(violations)


@pytest.mark.parametrize("name", ["ünï secret.py", "with space.py"], ids=["non-ascii", "space"])
def test_tool_tree_member_names_are_withheld(tmp_path, name):
    _path, manifest = _frozen(tmp_path)
    blobs = _repo_snapshot(tmp_path)
    (tmp_path / "tools" / "stage3" / name).write_text("# extra\n", encoding="utf-8")
    violations = ab_manifest._tool_revision_frozen_errors(
        manifest, repo_root=tmp_path, run=_ToolRevisionRecordingRunner(tmp_path, blobs), tool_revision="1" * 40,
    )
    assert "tool revision tree mismatch: tools/stage3 extra <withheld>" in violations
    assert [item for item in violations if "<withheld>" in item and not item.endswith("<withheld>")] == []
    for item in violations:
        assert "ünï" not in item and "with space" not in item, item


def test_tool_revision_control_character_path_is_withheld(tmp_path):
    _path, manifest = _frozen(tmp_path)
    runner = _ToolRevisionRecordingRunner(tmp_path, _repo_snapshot(tmp_path))
    violations = ab_manifest._tool_revision_input_errors(
        repo_root=tmp_path, relative=f"tools/{SENT_PATH}\nPASSWORD=hunter2", revision="1" * 40, run=runner,
    )
    assert violations == ["tool revision path contains ASCII control characters: <withheld>"]


def test_case_coverage_identifier_tokens_are_withheld(tmp_path):
    _path, manifest = _frozen(tmp_path)
    evil_case = f"{SENT_PATH}\nPASSWORD=hunter2"
    auth = dataclasses.replace(manifest.authorization, boards=(evil_case,)) if manifest.authorization else None
    changed = dataclasses.replace(manifest, case_ids=(*manifest.case_ids, evil_case), authorization=auth)
    violations = ab_manifest.verify_case_coverage(
        changed, repo_root=tmp_path, base_revision="t3-trusted-base", source_reader=_trusted_source_reader(tmp_path),
    )
    assert "unknown case: <withheld>" in violations
    if auth is not None:
        assert "authorization board not in dut: <withheld>" in violations
    _assert_clean(violations)


def test_sentinel_never_reaches_violations(tmp_path, monkeypatch):
    """R1／R8 總檢查（違規字串）：所有例外型 sink 同時注入哨兵，整份違規清單不含哨兵。"""
    _path, manifest = _windows_frozen(tmp_path)
    detail_error = HarnessError("HARNESS_CASE_SET_INCOMPLETE", SENT_DETAIL)
    monkeypatch.setattr(ab_manifest, "_validate_windows_l15_transport",
                        _raise(HarnessError("HARNESS_MANIFEST_INVALID", SENT_DETAIL)))
    monkeypatch.setattr(ab_manifest, "verify_case_coverage", _raise(detail_error))
    monkeypatch.setattr(ab_manifest, "_stage3_lock_errors", lambda *a, **k: [SENT_DETAIL])
    violations = _verify(manifest, tmp_path)
    assert "trusted pair map invalid: HarnessError(HARNESS_MANIFEST_INVALID)" in violations
    assert "required cases invalid: lock validation error 1" in violations
    assert "required cases invalid: HarnessError(HARNESS_CASE_SET_INCOMPLETE)" in violations
    _assert_clean(violations)


# ---------------------------------------------------------------- R9：AST 守門


def _bound_exception_names(function: ast.AST) -> set[str]:
    return {handler.name for handler in ast.walk(function) if isinstance(handler, ast.ExceptHandler) and handler.name}


def _calls_exception_label(node: ast.AST) -> bool:
    return (isinstance(node, ast.Call)
            and ((isinstance(node.func, ast.Name) and node.func.id == "exception_label")
                 or (isinstance(node.func, ast.Attribute) and node.func.attr == "exception_label")))


def _interpolated_exception_variables(tree: ast.AST) -> list[tuple[str, int, str]]:
    """回傳 (函式, 行號, 名稱)：f-string 內插了 ``except ... as NAME`` 綁定的例外或 ``.detail``。

    `raise` 敘述內建構例外訊息的 f-string 不算（那是例外來源；它們只能經 sink 進入回傳文字，
    而 sink 一律改用 ``exception_label``）。
    """
    findings: list[tuple[str, int, str]] = []
    parents: dict[int, ast.AST] = {}
    for parent in ast.walk(tree):
        for child in ast.iter_child_nodes(parent):
            parents[id(child)] = parent

    def inside_raise(node: ast.AST) -> bool:
        current: ast.AST | None = parents.get(id(node))
        while current is not None:
            if isinstance(current, ast.Raise):
                return True
            current = parents.get(id(current))
        return False

    for function in ast.walk(tree):
        if not isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        names = _bound_exception_names(function)
        for node in ast.walk(function):
            if not isinstance(node, ast.JoinedStr) or inside_raise(node):
                continue
            for part in ast.walk(node):
                if not isinstance(part, ast.FormattedValue) or _calls_exception_label(part.value):
                    continue
                for inner in ast.walk(part.value):
                    if isinstance(inner, ast.Name) and inner.id in names:
                        findings.append((function.name, node.lineno, inner.id))
                    if isinstance(inner, ast.Attribute) and inner.attr == "detail":
                        findings.append((function.name, node.lineno, "detail"))
    return findings


_TEXT_ATTRIBUTES = frozenset({
    "args", "detail", "message", "msg", "strerror", "filename", "filename2", "__cause__", "__context__",
    "__str__", "__repr__",
})
_TEXT_CALLS = frozenset({"str", "repr", "ascii", "format"})


def _exception_text_reads(tree: ast.AST) -> list[tuple[str, int, str]]:
    """回傳 (函式, 行號, 形式)：在 `raise` 之外以 ``str()``／``repr()``／``%``／``.format()``／``.args``／``.detail``
    等方式取得例外文字。例外變數與其別名（``x = exc``）都納入；f-string 內插由另一支守門處理。"""
    findings: list[tuple[str, int, str]] = []
    parents: dict[int, ast.AST] = {}
    for parent in ast.walk(tree):
        for child in ast.iter_child_nodes(parent):
            parents[id(child)] = parent

    def inside_raise(node: ast.AST) -> bool:
        current: ast.AST | None = parents.get(id(node))
        while current is not None:
            if isinstance(current, ast.Raise):
                return True
            current = parents.get(id(current))
        return False

    def mentions(node: ast.AST, names: set[str]) -> bool:
        return any(isinstance(inner, ast.Name) and inner.id in names for inner in ast.walk(node))

    for function in ast.walk(tree):
        if not isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        names = _bound_exception_names(function)
        if not names:
            continue
        for node in ast.walk(function):
            if (isinstance(node, ast.Assign) and isinstance(node.value, ast.Name) and node.value.id in names):
                names |= {target.id for target in node.targets if isinstance(target, ast.Name)}
        for node in ast.walk(function):
            if inside_raise(node):
                continue
            if isinstance(node, ast.Call):
                func = node.func
                if isinstance(func, ast.Name) and func.id in _TEXT_CALLS and any(mentions(a, names) for a in node.args):
                    findings.append((function.name, node.lineno, f"{func.id}()"))
                elif isinstance(func, ast.Attribute) and func.attr == "format" and (
                    any(mentions(a, names) for a in node.args) or any(mentions(k.value, names) for k in node.keywords)
                ):
                    findings.append((function.name, node.lineno, ".format()"))
            elif isinstance(node, ast.BinOp) and isinstance(node.op, ast.Mod) and mentions(node.right, names):
                findings.append((function.name, node.lineno, "%"))
            elif (isinstance(node, ast.Attribute) and node.attr in _TEXT_ATTRIBUTES
                  and isinstance(node.value, ast.Name) and node.value.id in names):
                findings.append((function.name, node.lineno, f".{node.attr}"))
    return findings


# 回傳文字（notes、envelope reason）的產生處；5B-2 起含 contract-blackbox adapter（CB 列）。
# T6-2 L2／L3 接線起含硬體層的守門與起停模組（它們的字串直接進 A/B 報告）。
GUARDED_PRODUCTS = (
    "tools/stage3/suites/__init__.py",
    "tools/stage3/suites/l15_functest.py",
    "tools/stage3/suites/contract_blackbox.py",
    "tools/stage3/suites/l23_common.py",
    "tools/stage3/suites/l2_regression.py",
    "tools/stage3/suites/l3_realhw.py",
    "tools/stage3/ab_manifest.py",
    "tools/stage3/bench_dut.py",
    "tools/stage3/bench_guard.py",
    "tools/stage3/side_daemon.py",
)


def test_guarded_products_cover_every_suite_adapter():
    """守門清單不得漏掉任何 suite adapter：``tools/stage3/suites/`` 下的每個模組都要在清單內（新增 adapter 時紅燈）。"""
    suites = sorted(path.relative_to(REPO_ROOT).as_posix() for path in (REPO_ROOT / "tools/stage3/suites").glob("*.py"))
    assert set(suites) <= set(GUARDED_PRODUCTS), sorted(set(suites) - set(GUARDED_PRODUCTS))


def test_products_never_interpolate_bound_exception_variables():
    """`f"…{exc}"`、`f"…{type(exc).__name__}: {exc}"`、`{exc.detail}` 一律不得出現在回傳文字的產生處（R9）。

    允許把例外變數傳給 `safe_text.exception_label(exc)`（它不是 f-string 內插）；`{launch_error}` 等其他綁定名稱
    同樣受規範（以 `except ... as NAME` 的名稱為準）。`raise` 內的例外訊息不在範圍（例外來源，見 R7）。
    """
    offenders: list[tuple[str, str, int, str]] = []
    for relative in GUARDED_PRODUCTS:
        tree = ast.parse((REPO_ROOT / relative).read_text(encoding="utf-8"))
        for function, line, name in _interpolated_exception_variables(tree):
            offenders.append((relative, function, line, name))
    assert offenders == [], offenders


def test_products_never_read_exception_text_outside_raise():
    """`str(exc)`、`repr(exc)`、`'%s' % exc`、`'{}'.format(exc)`、`exc.args`、`exc.detail` 等取文字的方式
    在回傳文字的產生處一律不得出現（R9，補 f-string 以外的寫法）。"""
    offenders: list[tuple[str, str, int, str]] = []
    for relative in GUARDED_PRODUCTS:
        tree = ast.parse((REPO_ROOT / relative).read_text(encoding="utf-8"))
        for function, line, form in _exception_text_reads(tree):
            offenders.append((relative, function, line, form))
    assert offenders == [], offenders


def test_exception_text_guard_detects_non_fstring_leak_shapes():
    leaking = ast.parse(
        "def f():\n"
        "    try:\n"
        "        pass\n"
        "    except Exception as exc:\n"
        "        alias = exc\n"
        "        a = str(exc)\n"
        "        b = repr(alias)\n"
        "        c = 'x %s' % exc\n"
        "        d = 'x {}'.format(exc)\n"
        "        e = exc.args\n"
        "        g = alias.detail\n"
        "        h = 'x {m}'.format(m=exc)\n"
    )
    assert [item[2] for item in sorted(_exception_text_reads(leaking), key=lambda item: item[1])] == [
        "str()", "repr()", "%", ".format()", ".args", ".detail", ".format()",
    ]
    clean = ast.parse(
        "def f():\n"
        "    try:\n"
        "        pass\n"
        "    except Exception as exc:\n"
        "        a = exception_label(exc)\n"
        "        raise ValueError(str(exc)) from exc\n"
    )
    assert _exception_text_reads(clean) == []


def test_ast_guard_detects_the_historical_leak_shapes():
    """守門自己的正反例：舊寫法必須被抓到，標籤寫法與 raise 內的來源訊息不得誤報。"""
    leaking = ast.parse(
        "def f():\n"
        "    try:\n"
        "        pass\n"
        "    except Exception as exc:\n"
        "        a = f'x {type(exc).__name__}: {exc}'\n"
        "    except OSError as err:\n"
        "        b = f'y {err.detail}'\n"
    )
    assert [item[2] for item in _interpolated_exception_variables(leaking)] == ["exc", "exc", "detail", "err"]
    clean = ast.parse(
        "def f():\n"
        "    try:\n"
        "        pass\n"
        "    except Exception as exc:\n"
        "        a = f'x {exception_label(exc)}'\n"
        "        raise ValueError(f'cannot read: {exc}') from exc\n"
    )
    assert _interpolated_exception_variables(clean) == []
