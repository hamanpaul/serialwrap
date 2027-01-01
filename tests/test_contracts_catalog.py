from __future__ import annotations

import hashlib
import copy
import importlib
import json
import re
import sys
import textwrap
from pathlib import Path
from typing import Any

import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

ROOT = Path(__file__).resolve().parents[1]


def _load():
    """延遲載入 tools.contracts.catalog 模組。"""
    if str(ROOT) not in sys.path:
        sys.path.insert(0, str(ROOT))
    return importlib.import_module("tools.contracts.catalog")


GOOD_EC = textwrap.dedent("""\
    schema_version: 1
    revision: 1
    namespace: error_code
    codes:
      - code: FOO_BAR
        status: EXISTING
        reachable: true
        scope: {interfaces: [rpc], methods: [x.y], platforms: [posix, windows]}
        meaning: 意義
        side_effect: 無
        retryable: "no"
        uart_tx: none
        agent_action: 處置
        extra_fields: []
        contract_tests: [tests/test_x.py::test_y]
        behavior_change: []
    passthrough: []
    """)


GOOD_LE = textwrap.dedent("""\
    schema_version: 1
    revision: 1
    namespace: session_last_error
    values:
      - value: "DYNAMIC_PREFIX:*"
        kind: dynamic_prefix
        reason_forms: ["SERIAL_READ:EIO"]
        reachable: true
        meaning: 動態意義
        agent_action: 處置
        manual_recovery: 復原
        logging: 無
        detail: 無
        terminal: false
        auto_reprobe: {attached: false, detached: false}
        states: [ATTACHED]
        set_by: ["session_manager.py:100"]
        cleared_by: ["auto:重探@session_manager.py:200"]
        promoted_via: []
        error_code_namespace: allowed_shared
        contract_tests: [tests/test_x.py::test_y]
      - value: FOO_ERROR
        kind: named
        reason_forms: []
        reachable: true
        meaning: 意義
        agent_action: 處置
        manual_recovery: 復原
        logging: 無
        detail: 無
        terminal: false
        auto_reprobe: {attached: true, detached: false}
        states: [ATTACHED]
        set_by: ["session_manager.py:100"]
        cleared_by: ["auto:重探@session_manager.py:200"]
        promoted_via: [session.attach]
        error_code_namespace: allowed_shared
        contract_tests: [tests/test_x.py::test_y]
    """)


GOOD_BC = textwrap.dedent("""\
    schema_version: 1
    revision: 1
    changes:
      - id: BC-01
        kind: BC
        title: 行為變更01
        status: APPROVED
        approval:
          owner: hamanpaul
          date: "2026-10-15"
          decision_ref: OD-04
          basis: owner_decision
        owner_confirmation: not_required
        owner_item: null
        default_if_pending: null
        applies_to:
          python: {min_version: "0.4.0"}
          rust: {stage: "stage-1a"}
        approved_at_revision: 1
        spec_refs: ["§1.1"]
        reconciliation_refs: ["R-01"]
        scope: both
        ab_participation: diff
        phases: ["P0"]
        case_ids: [bc01-case-1]
        compatibility_impact: 相容性影響
        approval_conditions: 核准條件
        related_decisions: ["OD-01"]
      - id: DF-01
        kind: DF
        title: 差異01
        status: APPROVED
        approval:
          owner: spec-reconciliation
          date: "2026-10-15"
          decision_ref: SES-01
          basis: reconciliation
        owner_confirmation: not_required
        owner_item: null
        default_if_pending: null
        applies_to:
          python: {min_version: "0.4.0"}
          rust: {stage: "stage-1a"}
        approved_at_revision: 1
        spec_refs: ["§1.1"]
        reconciliation_refs: ["R-01"]
        scope: both
        ab_participation: diff
        phases: ["P0"]
        case_ids: [df01-case-1]
        compatibility_impact: 相容性影響
        approval_conditions: 核准條件
        related_decisions: []
    pending_owner_confirmations:
      - item: 1
        topic: 主題
        refs: ["REF-1"]
        default: 預設值
        affects: [BC-01]
    safety_invariants:
      - id: zero_tx_on_reject
        title: 零TX
        spec_ref: "§11.3"
        error_codes: []
        case_ids: [bc01-case-1]
      - id: no_forbidden_interleave
        title: 禁止交錯
        spec_ref: "§11.3"
        error_codes: []
        case_ids: []
      - id: no_stale_context_replay
        title: 禁止重放
        spec_ref: "§11.3"
        error_codes: []
        case_ids: []
      - id: no_reopen_before_handoff
        title: 交接前不重開
        spec_ref: "§11.3"
        error_codes: []
        case_ids: []
      - id: no_auto_resend
        title: 不自動重送
        spec_ref: "§11.3"
        error_codes: []
        case_ids: []
      - id: insufficient_evidence_not_pass
        title: 證據不足不過
        spec_ref: "§11.3"
        error_codes: []
        case_ids: []
    """)


GOOD_AUX = textwrap.dedent("""\
    schema_version: 1
    revision: 1
    warning_codes:
      - code: CMD_LENGTH_WARNING
        meaning: 意義
    error_details:
      - value: NOT_BOOTLOADER
        parent_code: SESSION_NOT_READY
        meaning: 意義
    recommended_actions:
      - value: retry
        meaning: 意義
    classifications:
      - value: OK
        recommended_actions: [retry]
        meaning: 意義
    recovery_actions:
      - value: NONE
        meaning: 意義
    recover_actions:
      - value: REATTACH
        meaning: 意義
    """)


# --- Stage 3 N1b-1b：BC ``ab_fields``（design-newwork §3.2 F-1、F-9、F-13）的測試用文件 -------------------------

_AB_FIELDS_REASON = "BC-01：Rust 端 transport_health 只在 B 才有（引用該 BC 的文字）"
# 問題位置：現行 catalog 的定位字串是 ``changes[{i}]({id})``，所以 ``ab_fields`` 之下的問題長得像
# ``behavior_changes.yaml:changes[0](BC-01).ab_fields[0].path: …``（SPEC-GAP：標籤括號依 catalog 既有慣例）。
# 現況把 ``ab_fields`` 當未知鍵，只會記 ``changes[0](BC-01): 未知鍵 'ab_fields'``，不會命中這個位置。
AB_FIELDS_LOC = re.compile(r"changes\[\d+\]\([^)]*\)\.ab_fields")


def _valid_ab_fields() -> list[dict[str, Any]]:
    """三種語意（any、present_only_in_a／present_only_in_b）、帶與不帶 ``commands`` 的合法 ``ab_fields``。"""
    return [
        {"cases": ["bc01-case-1"], "match": "any", "path": "sessions.*.state", "reason": _AB_FIELDS_REASON},
        {
            "cases": ["bc01-case-1", "other-case-2"],
            "commands": [["session", "list"], ["log", "tail-raw"]],
            "match": "present_only_in_b",
            "path": "sessions.*.transport_health",
            "reason": _AB_FIELDS_REASON,
        },
        {"cases": ["bc01-case-1"], "match": "present_only_in_a", "path": "a.b_c.D9", "reason": _AB_FIELDS_REASON},
    ]


def _bc_doc_with_ab_fields(ab_fields: object, *, participation: str = "absolute_only") -> dict[str, Any]:
    """以 GOOD_BC 為底：BC-01 依 ``participation`` 改成 rust_only／absolute_only（applies_to.python 依規則為 null）或維持 both／diff，
    再掛上 ``ab_fields``（傳 ``None`` 表示不帶）。基底本身必須沒有任何問題。"""
    doc = yaml.safe_load(GOOD_BC)
    change = doc["changes"][0]
    if participation == "absolute_only":
        change["scope"] = "rust_only"
        change["ab_participation"] = "absolute_only"
        change["applies_to"]["python"] = None
    if ab_fields is not None:
        change["ab_fields"] = ab_fields
    return doc


def _bc_text_with_ab_fields(ab_fields: object, *, participation: str = "absolute_only") -> str:
    return yaml.safe_dump(_bc_doc_with_ab_fields(ab_fields, participation=participation), allow_unicode=True, sort_keys=False)


def _ab_fields_problems(problems: list[str]) -> list[str]:
    """位置在 ``changes[i](id).ab_fields`` 之下的問題。"""
    return [problem for problem in problems if AB_FIELDS_LOC.search(problem)]



def test_good_error_codes_doc_has_no_problems():
    """合法 error_codes 文件不產生任何問題回報。"""
    assert _load().validate_error_codes_doc(yaml.safe_load(GOOD_EC)) == []


def test_good_session_last_errors_doc_has_no_problems():
    """合法 session_last_errors 文件不產生任何問題回報。"""
    assert _load().validate_session_last_errors_doc(yaml.safe_load(GOOD_LE)) == []


def test_good_behavior_changes_doc_has_no_problems():
    """合法 behavior_changes 文件不產生任何問題回報。"""
    assert _load().validate_behavior_changes_doc(yaml.safe_load(GOOD_BC)) == []


def test_good_aux_doc_has_no_problems():
    """合法 diagnostic_aux 文件不產生任何問題回報。"""
    assert _load().validate_aux_doc(yaml.safe_load(GOOD_AUX)) == []


def test_unquoted_yes_retryable_is_rejected_with_quote_hint():
    """retryable 為未加引號的 yes（被解析為布林值）時應提示加引號。"""
    doc = yaml.safe_load(GOOD_EC.replace('retryable: "no"', "retryable: yes"))
    problems = _load().validate_error_codes_doc(doc)
    assert any("codes[0](FOO_BAR).retryable" in p and "引號" in p for p in problems)


def test_load_catalogs_reports_all_missing_files(tmp_path: Path):
    """load_catalogs 讀取空目錄時應彙整回報四個契約檔案遺失。"""
    cat = _load()
    with pytest.raises(cat.CatalogError) as ei:
        cat.load_catalogs(tmp_path)
    joined = "\n".join(ei.value.problems)
    for name in ("error_codes.yaml", "session_last_errors.yaml", "behavior_changes.yaml", "diagnostic_aux.yaml"):
        assert name in joined


def test_reachable_true_accepts_null_unreachable_reason() -> None:
    """reachable 為 true 時 unreachable_reason 可為 null（對應 dataclass 欄位 str | None）。"""
    cat = _load()
    ec = GOOD_EC.replace("reachable: true", "reachable: true\n    unreachable_reason: null")
    le = GOOD_LE.replace("reachable: true", "reachable: true\n    unreachable_reason: null")
    assert cat.validate_error_codes_doc(yaml.safe_load(ec)) == []
    assert cat.validate_session_last_errors_doc(yaml.safe_load(le)) == []


def test_load_catalogs_aggregates_reader_error_across_files(tmp_path: Path) -> None:
    """控制字元只影響所在檔案；其他檔案的結構問題仍須一併彙整回報（T1 要求所有檔案的問題一次列全）。"""
    cat = _load()
    contracts = tmp_path / "contracts"
    contracts.mkdir()
    (contracts / "error_codes.yaml").write_text(GOOD_EC + "\x00\n", encoding="utf-8")
    (contracts / "session_last_errors.yaml").write_text(
        GOOD_LE.replace("schema_version: 1", "schema_version: 2"), encoding="utf-8")
    (contracts / "behavior_changes.yaml").write_text(GOOD_BC, encoding="utf-8")
    (contracts / "diagnostic_aux.yaml").write_text(GOOD_AUX, encoding="utf-8")
    with pytest.raises(cat.CatalogError) as ei:
        cat.load_catalogs(tmp_path)
    joined = "\n".join(ei.value.problems)
    assert "error_codes.yaml" in joined and "YAML 語法或型別錯誤" in joined
    assert "session_last_errors.yaml:schema_version" in joined
    assert "behavior_changes.yaml" not in joined
    assert "diagnostic_aux.yaml" not in joined


STRUCTURAL_CASES = [
    # error_codes 規則
    pytest.param(
        "ec_bad_code_pattern",
        "error_code",
        GOOD_EC.replace("code: FOO_BAR", "code: foo_bar"),
        "codes[0](foo_bar).code",
        id="ec_bad_code_pattern",
    ),
    pytest.param(
        "ec_duplicate_code",
        "error_code",
        GOOD_EC.replace(
            "passthrough: []",
            textwrap.dedent("""\
              - code: FOO_BAR
                status: EXISTING
                reachable: true
                scope: {interfaces: [rpc], methods: [x.y], platforms: [posix, windows]}
                meaning: 意義
                side_effect: 無
                retryable: "no"
                uart_tx: none
                agent_action: 處置
                extra_fields: []
                contract_tests: [tests/test_x.py::test_y]
                behavior_change: []
            passthrough: []
            """),
        ),
        "重複",
        id="ec_duplicate_code",
    ),
    pytest.param(
        "ec_unsorted",
        "error_code",
        GOOD_EC.replace(
            "passthrough: []",
            textwrap.dedent("""\
              - code: AAA
                status: EXISTING
                reachable: true
                scope: {interfaces: [rpc], methods: [x.y], platforms: [posix, windows]}
                meaning: 意義
                side_effect: 無
                retryable: "no"
                uart_tx: none
                agent_action: 處置
                extra_fields: []
                contract_tests: [tests/test_x.py::test_y]
                behavior_change: []
            passthrough: []
            """),
        ),
        "排序",
        id="ec_unsorted",
    ),
    pytest.param(
        "ec_bad_status",
        "error_code",
        GOOD_EC.replace("status: EXISTING", "status: LIVE"),
        ".status",
        id="ec_bad_status",
    ),
    pytest.param(
        "ec_unreachable_needs_reason",
        "error_code",
        GOOD_EC.replace("reachable: true", "reachable: false"),
        ".unreachable_reason",
        id="ec_unreachable_needs_reason",
    ),
    pytest.param(
        "ec_bad_interface",
        "error_code",
        GOOD_EC.replace("interfaces: [rpc]", "interfaces: [daemon]"),
        ".scope.interfaces",
        id="ec_bad_interface",
    ),
    pytest.param(
        "ec_empty_platforms",
        "error_code",
        GOOD_EC.replace("platforms: [posix, windows]", "platforms: []"),
        ".scope.platforms",
        id="ec_empty_platforms",
    ),
    pytest.param(
        "ec_pipe_in_meaning",
        "error_code",
        GOOD_EC.replace("meaning: 意義", 'meaning: "a|b"'),
        ".meaning",
        id="ec_pipe_in_meaning",
    ),
    pytest.param(
        "ec_newline_in_action",
        "error_code",
        GOOD_EC.replace("agent_action: 處置", 'agent_action: "a\\nb"'),
        ".agent_action",
        id="ec_newline_in_action",
    ),
    pytest.param(
        "ec_bool_no_retryable",
        "error_code",
        GOOD_EC.replace('retryable: "no"', "retryable: no"),
        "引號",
        id="ec_bool_no_retryable",
    ),
    pytest.param(
        "ec_bad_contract_test_ref",
        "error_code",
        GOOD_EC.replace("contract_tests: [tests/test_x.py::test_y]", "contract_tests: [not a path]"),
        ".contract_tests",
        id="ec_bad_contract_test_ref",
    ),
    pytest.param(
        "ec_bad_bc_ref",
        "error_code",
        GOOD_EC.replace("behavior_change: []", "behavior_change: [BC-1]"),
        ".behavior_change",
        id="ec_bad_bc_ref",
    ),
    pytest.param(
        "ec_cli_local_needs_exit_codes",
        "error_code",
        GOOD_EC.replace("interfaces: [rpc]", "interfaces: [cli_local]"),
        ".exit_codes",
        id="ec_cli_local_needs_exit_codes",
    ),
    pytest.param(
        "ec_approved_must_be_unreachable",
        "error_code",
        GOOD_EC.replace("status: EXISTING", "status: APPROVED").replace("behavior_change: []", "behavior_change: [BC-03]"),
        ".reachable",
        id="ec_approved_must_be_unreachable",
    ),
    pytest.param(
        "ec_approved_needs_behavior_change",
        "error_code",
        GOOD_EC.replace("status: EXISTING", "status: APPROVED").replace("reachable: true", "reachable: false\n    unreachable_reason: 已核准未實作"),
        ".behavior_change",
        id="ec_approved_needs_behavior_change",
    ),
    pytest.param(
        "ec_implemented_needs_reachable",
        "error_code",
        GOOD_EC.replace("status: EXISTING", "status: IMPLEMENTED").replace("reachable: true", "reachable: false\n    unreachable_reason: 未實作"),
        ".reachable",
        id="ec_implemented_needs_reachable",
    ),
    pytest.param(
        "ec_verified_needs_reachable",
        "error_code",
        GOOD_EC.replace("status: EXISTING", "status: VERIFIED").replace("reachable: true", "reachable: false\n    unreachable_reason: 未驗證"),
        ".reachable",
        id="ec_verified_needs_reachable",
    ),
    pytest.param(
        "ec_implemented_needs_tests",
        "error_code",
        GOOD_EC.replace("status: EXISTING", "status: IMPLEMENTED").replace("contract_tests: [tests/test_x.py::test_y]", "contract_tests: []"),
        ".contract_tests",
        id="ec_implemented_needs_tests",
    ),
    pytest.param(
        "ec_bad_uart_tx",
        "error_code",
        GOOD_EC.replace("uart_tx: none", "uart_tx: maybe"),
        ".uart_tx",
        id="ec_bad_uart_tx",
    ),
    pytest.param(
        "ec_unknown_exit_context",
        "error_code",
        GOOD_EC.replace("interfaces: [rpc]", "interfaces: [cli_local]").replace("behavior_change: []", 'behavior_change: []\n    exit_codes: {"daemon begin": 2}'),
        ".exit_codes",
        id="ec_unknown_exit_context",
    ),
    pytest.param(
        "yaml_duplicate_key",
        "yaml_strict",
        GOOD_EC.replace('retryable: "no"', 'retryable: "no"\n    retryable: "yes"'),
        "重複鍵",
        id="yaml_duplicate_key",
    ),
    pytest.param(
        "yaml_syntax_error",
        "yaml_strict",
        "codes: [",
        "CatalogError",
        id="yaml_syntax_error",
    ),
    pytest.param(
        "yaml_control_char",
        "yaml_strict",
        "schema_version: 1\x00\n",
        "YAML 語法或型別錯誤",
        id="yaml_control_char",
    ),
    pytest.param(
        "yaml_recursion_depth",
        "yaml_strict",
        "a: " + "[" * 5000 + "]" * 5000 + "\n",
        "YAML 語法或型別錯誤",
        id="yaml_recursion_depth",
    ),
    pytest.param(
        "ec_harness_prefix_forbidden",
        "error_code",
        GOOD_EC.replace("code: FOO_BAR", "code: HARNESS_TIMEOUT"),
        "HARNESS_",
        id="ec_harness_prefix_forbidden",
    ),
    pytest.param(
        "ec_unknown_top_key",
        "error_code",
        GOOD_EC + "extra: 1\n",
        "extra",
        id="ec_unknown_top_key",
    ),
    pytest.param(
        "ec_passthrough_bad_ref",
        "error_code",
        GOOD_EC.replace(
            "passthrough: []",
            textwrap.dedent("""\
            passthrough:
              - id: pt_test
                namespace_ref: other
                scope: {interfaces: [rpc], methods: [x.y], platforms: [posix]}
                rule: 規則
                owner_confirmation: not_required
                reconciliation_refs: [ref1]
            """),
        ),
        ".namespace_ref",
        id="ec_passthrough_bad_ref",
    ),
    pytest.param(
        "ec_header_schema_version",
        "error_code",
        GOOD_EC.replace("schema_version: 1", "schema_version: 2"),
        "schema_version",
        id="ec_header_schema_version",
    ),
    pytest.param(
        "ec_header_revision_zero",
        "error_code",
        GOOD_EC.replace("revision: 1", "revision: 0"),
        "revision",
        id="ec_header_revision_zero",
    ),
    pytest.param(
        "ec_header_namespace",
        "error_code",
        GOOD_EC.replace("namespace: error_code", "namespace: session_last_error"),
        "namespace",
        id="ec_header_namespace",
    ),
    pytest.param(
        "ec_missing_required_key",
        "error_code",
        GOOD_EC.replace("    meaning: 意義\n", ""),
        "缺少必要鍵 'meaning'",
        id="ec_missing_required_key",
    ),
    pytest.param(
        "ec_missing_top_key",
        "error_code",
        GOOD_EC.replace("passthrough: []\n", ""),
        "缺少頂層鍵 'passthrough'",
        id="ec_missing_top_key",
    ),
    pytest.param(
        "ec_unreachable_null_reason",
        "error_code",
        GOOD_EC.replace("reachable: true", "reachable: false\n    unreachable_reason: null"),
        ".unreachable_reason",
        id="ec_unreachable_null_reason",
    ),
    pytest.param(
        "ec_passthrough_bad_id",
        "error_code",
        GOOD_EC.replace(
            "passthrough: []",
            textwrap.dedent("""\
            passthrough:
              - id: Bad-Id
                namespace_ref: session_last_errors
                scope: {interfaces: [rpc], methods: [x.y], platforms: [posix]}
                rule: 規則
                owner_confirmation: not_required
                reconciliation_refs: [ref1]
            """),
        ),
        "passthrough[0](Bad-Id).id",
        id="ec_passthrough_bad_id",
    ),
    pytest.param(
        "ec_passthrough_duplicate_id",
        "error_code",
        GOOD_EC.replace(
            "passthrough: []",
            textwrap.dedent("""\
            passthrough:
              - id: pt_test
                namespace_ref: session_last_errors
                scope: {interfaces: [rpc], methods: [x.y], platforms: [posix]}
                rule: 規則
                owner_confirmation: not_required
                reconciliation_refs: [ref1]
              - id: pt_test
                namespace_ref: session_last_errors
                scope: {interfaces: [rpc], methods: [x.y], platforms: [posix]}
                rule: 規則
                owner_confirmation: not_required
                reconciliation_refs: [ref1]
            """),
        ),
        "passthrough[1](pt_test).id",
        id="ec_passthrough_duplicate_id",
    ),
    pytest.param(
        "ec_passthrough_rule_pipe",
        "error_code",
        GOOD_EC.replace(
            "passthrough: []",
            textwrap.dedent("""\
            passthrough:
              - id: pt_test
                namespace_ref: session_last_errors
                scope: {interfaces: [rpc], methods: [x.y], platforms: [posix]}
                rule: "規則 | 含管線符"
                owner_confirmation: not_required
                reconciliation_refs: [ref1]
            """),
        ),
        "passthrough[0](pt_test).rule",
        id="ec_passthrough_rule_pipe",
    ),
    pytest.param(
        "ec_passthrough_rule_newline",
        "error_code",
        GOOD_EC.replace(
            "passthrough: []",
            textwrap.dedent("""\
            passthrough:
              - id: pt_test
                namespace_ref: session_last_errors
                scope: {interfaces: [rpc], methods: [x.y], platforms: [posix]}
                rule: "規則\\n含換行"
                owner_confirmation: not_required
                reconciliation_refs: [ref1]
            """),
        ),
        "passthrough[0](pt_test).rule",
        id="ec_passthrough_rule_newline",
    ),
    pytest.param(
        "ec_exit_code_value_type",
        "error_code",
        GOOD_EC.replace("interfaces: [rpc]", "interfaces: [cli_local]").replace("behavior_change: []", 'behavior_change: []\n    exit_codes: {doctor: "two"}'),
        "值必須為整數",
        id="ec_exit_code_value_type",
    ),
    # session_last_errors 規則
    pytest.param(
        "le_dynamic_needs_reason_forms",
        "session_last_error",
        GOOD_LE.replace('reason_forms: ["SERIAL_READ:EIO"]', "reason_forms: []"),
        ".reason_forms",
        id="le_dynamic_needs_reason_forms",
    ),
    pytest.param(
        "le_bad_state",
        "session_last_error",
        GOOD_LE.replace("states: [ATTACHED]", "states: [ONLINE]"),
        ".states",
        id="le_bad_state",
    ),
    pytest.param(
        "le_bad_promoted_via",
        "session_last_error",
        GOOD_LE.replace("promoted_via: [session.attach]", "promoted_via: [command.submit]"),
        ".promoted_via",
        id="le_bad_promoted_via",
    ),
    pytest.param(
        "le_bad_namespace_flag",
        "session_last_error",
        GOOD_LE.replace("error_code_namespace: allowed_shared", "error_code_namespace: maybe"),
        ".error_code_namespace",
        id="le_bad_namespace_flag",
    ),
    pytest.param(
        "le_terminal_cannot_reprobe",
        "session_last_error",
        GOOD_LE.replace(
            "terminal: false\n    auto_reprobe: {attached: true, detached: false}",
            "terminal: true\n    auto_reprobe: {attached: true, detached: false}",
        ).replace(
            'cleared_by: ["auto:重探@session_manager.py:200"]\n    promoted_via: [session.attach]',
            'cleared_by: ["operator:session.attach"]\n    promoted_via: [session.attach]',
        ),
        "values[1](FOO_ERROR).terminal",
        id="le_terminal_cannot_reprobe",
    ),
    pytest.param(
        "le_terminal_no_auto_clear",
        "session_last_error",
        GOOD_LE.replace(
            "value: FOO_ERROR\n    kind: named\n    reason_forms: []\n    reachable: true\n    meaning: 意義\n    agent_action: 處置\n    manual_recovery: 復原\n    logging: 無\n    detail: 無\n    terminal: false\n    auto_reprobe: {attached: true, detached: false}",
            "value: FOO_ERROR\n    kind: named\n    reason_forms: []\n    reachable: true\n    meaning: 意義\n    agent_action: 處置\n    manual_recovery: 復原\n    logging: 無\n    detail: 無\n    terminal: true\n    auto_reprobe: {attached: false, detached: false}",
        ).replace('cleared_by: ["auto:重探@session_manager.py:200"]', 'cleared_by: ["auto:裝置在線@session_manager.py:1846"]'),
        ".cleared_by",
        id="le_terminal_no_auto_clear",
    ),
    pytest.param(
        "le_promoted_needs_attached",
        "session_last_error",
        GOOD_LE.replace(
            "value: FOO_ERROR\n    kind: named\n    reason_forms: []\n    reachable: true\n    meaning: 意義\n    agent_action: 處置\n    manual_recovery: 復原\n    logging: 無\n    detail: 無\n    terminal: false\n    auto_reprobe: {attached: true, detached: false}\n    states: [ATTACHED]",
            "value: FOO_ERROR\n    kind: named\n    reason_forms: []\n    reachable: true\n    meaning: 意義\n    agent_action: 處置\n    manual_recovery: 復原\n    logging: 無\n    detail: 無\n    terminal: false\n    auto_reprobe: {attached: true, detached: false}\n    states: [DETACHED]",
        ).replace("promoted_via: [session.attach]", "promoted_via: [session.recover]"),
        ".promoted_via",
        id="le_promoted_needs_attached",
    ),
    pytest.param(
        "le_bad_cleared_by",
        "session_last_error",
        GOOD_LE.replace('cleared_by: ["auto:重探@session_manager.py:200"]', "cleared_by: [whenever]"),
        ".cleared_by",
        id="le_bad_cleared_by",
    ),
    pytest.param(
        "le_unreachable_null_reason",
        "session_last_error",
        GOOD_LE.replace("reachable: true", "reachable: false\n    unreachable_reason: null"),
        "values[1](FOO_ERROR).unreachable_reason",
        id="le_unreachable_null_reason",
    ),
    # behavior_changes 規則
    pytest.param(
        "bc_unquoted_date",
        "behavior_change",
        GOOD_BC.replace('date: "2026-10-15"', "date: 2026-10-15"),
        "引號",
        id="bc_unquoted_date",
    ),
    pytest.param(
        "bc_kind_mismatch",
        "behavior_change",
        GOOD_BC.replace("id: BC-01\n    kind: BC", "id: BC-01\n    kind: SC"),
        ".kind",
        id="bc_kind_mismatch",
    ),
    pytest.param(
        "bc_bc_requires_od04",
        "behavior_change",
        GOOD_BC.replace("decision_ref: OD-04", "decision_ref: OD-06"),
        "OD-04",
        id="bc_bc_requires_od04",
    ),
    pytest.param(
        "bc_bc01_rejects_od111",
        "behavior_change",
        GOOD_BC.replace("decision_ref: OD-04", "decision_ref: OD-111"),
        "必須為 OD-04",
        id="bc_bc01_rejects_od111",
    ),
    pytest.param(
        "bc_bc06_requires_od111",
        "behavior_change",
        GOOD_BC.replace("id: BC-01\n    kind: BC", "id: BC-06\n    kind: BC"),
        "必須為 OD-111",
        id="bc_bc06_requires_od111",
    ),
    pytest.param(
        "bc_owner_matches_basis",
        "behavior_change",
        GOOD_BC.replace("owner: spec-reconciliation", "owner: hamanpaul"),
        ".approval.owner",
        id="bc_owner_matches_basis",
    ),
    pytest.param(
        "bc_rust_only_no_python",
        "behavior_change",
        GOOD_BC.replace("scope: both\n    ab_participation: diff", "scope: rust_only\n    ab_participation: absolute_only"),
        ".applies_to.python",
        id="bc_rust_only_no_python",
    ),
    pytest.param(
        "bc_manifest_scope_needs_python",
        "behavior_change",
        GOOD_BC.replace("scope: both\n    ab_participation: diff", "scope: python_when_manifest_present\n    ab_participation: absolute_only").replace('python: {min_version: "0.4.0"}', "python: null"),
        ".applies_to.python",
        id="bc_manifest_scope_needs_python",
    ),
    pytest.param(
        "bc_ab_participation_mismatch",
        "behavior_change",
        GOOD_BC.replace("ab_participation: diff", "ab_participation: absolute_only"),
        ".ab_participation",
        id="bc_ab_participation_mismatch",
    ),
    pytest.param(
        "bc_revision_exceeds_file",
        "behavior_change",
        GOOD_BC.replace("approved_at_revision: 1", "approved_at_revision: 2"),
        ".approved_at_revision",
        id="bc_revision_exceeds_file",
    ),
    pytest.param(
        "bc_contract_revision_key_forbidden",
        "behavior_change",
        GOOD_BC.replace("approved_at_revision: 1", "approved_at_revision: 1\n    contract_revision: 1"),
        "tree SHA",
        id="bc_contract_revision_key_forbidden",
    ),
    pytest.param(
        "bc_invariant_set_incomplete",
        "behavior_change",
        GOOD_BC.replace(
            '  - id: no_auto_resend\n    title: 不自動重送\n    spec_ref: "§11.3"\n    error_codes: []\n    case_ids: []\n',
            "",
        ),
        "safety_invariants",
        id="bc_invariant_set_incomplete",
    ),
    pytest.param(
        "bc_invariant_unknown_case",
        "behavior_change",
        GOOD_BC.replace("error_codes: []\n    case_ids: [bc01-case-1]", "error_codes: []\n    case_ids: [nope-case]"),
        "case_ids",
        id="bc_invariant_unknown_case",
    ),
    pytest.param(
        "bc_duplicate_case_id",
        "behavior_change",
        GOOD_BC.replace("case_ids: [df01-case-1]", "case_ids: [bc01-case-1]"),
        "case_ids",
        id="bc_duplicate_case_id",
    ),
    pytest.param(
        "bc_pending_needs_item",
        "behavior_change",
        GOOD_BC.replace(
            "owner_confirmation: not_required\n    owner_item: null\n    default_if_pending: null",
            "owner_confirmation: pending_default\n    owner_item: null\n    default_if_pending: 預設值",
        ),
        ".owner_item",
        id="bc_pending_needs_item",
    ),
    pytest.param(
        "bc_affects_unknown",
        "behavior_change",
        GOOD_BC.replace("affects: [BC-01]", "affects: [SC-99]"),
        "affects",
        id="bc_affects_unknown",
    ),
    pytest.param(
        "bc_basis_not_in_enum",
        "behavior_change",
        GOOD_BC.replace("basis: owner_decision", "basis: whatever"),
        ".approval.basis",
        id="bc_basis_not_in_enum",
    ),
    pytest.param(
        "bc_basis_kind_mismatch",
        "behavior_change",
        GOOD_BC.replace("basis: owner_decision", "basis: reconciliation"),
        "kind 為 BC 時 basis 必須為 owner_decision",
        id="bc_basis_kind_mismatch",
    ),
    pytest.param(
        "bc_pending_needs_default",
        "behavior_change",
        GOOD_BC.replace(
            "owner_confirmation: not_required\n    owner_item: null\n    default_if_pending: null",
            "owner_confirmation: pending_default\n    owner_item: 1\n    default_if_pending: null",
        ),
        ".default_if_pending",
        id="bc_pending_needs_default",
    ),
    # diagnostic_aux 規則
    pytest.param(
        "aux_duplicate_classification",
        "aux",
        GOOD_AUX.replace(
            "classifications:\n  - value: OK\n    recommended_actions: [retry]\n    meaning: 意義",
            "classifications:\n  - value: OK\n    recommended_actions: [retry]\n    meaning: 意義\n  - value: OK\n    recommended_actions: [retry]\n    meaning: 意義2",
        ),
        "重複",
        id="aux_duplicate_classification",
    ),
    pytest.param(
        "aux_classification_action_unknown",
        "aux",
        GOOD_AUX.replace("recommended_actions: [retry]", 'recommended_actions: ["attach／recover"]'),
        ".recommended_actions",
        id="aux_classification_action_unknown",
    ),
    # Stage 3 N1b-1b：BC ab_fields 的封閉鍵集與 F-1（新增的非法例；合法例見 test_catalog_ab_fields_accepted_on_absolute_only）
    pytest.param(
        "bc_ab_fields_on_diff_rejected",
        "behavior_change",
        _bc_text_with_ab_fields(_valid_ab_fields(), participation="diff"),
        "absolute_only",
        id="bc_ab_fields_on_diff_rejected",
    ),
    pytest.param(
        "bc_ab_fields_unknown_key",
        "behavior_change",
        _bc_text_with_ab_fields([{**_valid_ab_fields()[0], "where": {"x": 1}}]),
        "ab_fields[0]",
        id="bc_ab_fields_unknown_key",
    ),
]


@pytest.mark.parametrize(
    ("test_id", "validator_type", "doc_or_text", "expected_needle"),
    STRUCTURAL_CASES,
)
def test_catalog_structural_rules(
    test_id: str,
    validator_type: str,
    doc_or_text: str,
    expected_needle: str,
    tmp_path: Path,
) -> None:
    """參數化驗證契約目錄結構規則與語法檢查。"""
    cat = _load()

    if validator_type == "yaml_strict":
        p = tmp_path / f"{test_id}.yaml"
        p.write_text(doc_or_text, encoding="utf-8")
        with pytest.raises(cat.CatalogError) as ei:
            cat.load_yaml_strict(p)
        if expected_needle == "CatalogError":
            assert not isinstance(ei.value, yaml.YAMLError)
        else:
            assert any(expected_needle in prob for prob in ei.value.problems)
        return

    doc = yaml.safe_load(doc_or_text)
    if validator_type == "error_code":
        problems = cat.validate_error_codes_doc(doc)
    elif validator_type == "session_last_error":
        problems = cat.validate_session_last_errors_doc(doc)
    elif validator_type == "behavior_change":
        problems = cat.validate_behavior_changes_doc(doc)
    elif validator_type == "aux":
        problems = cat.validate_aux_doc(doc)
    else:
        raise ValueError(f"未知的 validator_type: {validator_type}")

    assert any(expected_needle in prob for prob in problems), (
        f"期望 problems 中包含 '{expected_needle}'，實際問題清單為: {problems}"
    )


# ==============================================================================
# Task T3: contracts/error_codes.yaml（RPC／CLI error_code 權威目錄）真實目錄測試
# ==============================================================================


def _ec():
    return _load().load_error_codes(ROOT)  # (codes, passthrough)；只讀 error_codes.yaml


def _ec_by_code():
    return {e.code: e for e in _ec()[0]}


def _get_change_status(change_id: str) -> str | None:
    try:
        res = _load().load_behavior_changes(ROOT)
        changes = res[0] if isinstance(res, (tuple, list)) else res
        for c in changes:
            if getattr(c, "id", None) == change_id:
                return getattr(c, "status", None)
    except Exception:
        return None
    return None


def _assert_status_tracks_change(entry, change_status: str | None) -> None:
    # 不凍結字面 APPROVED：依變更狀態推導（P1 翻轉後本測試仍成立）
    if change_status in (None, "PROPOSED", "APPROVED"):
        assert entry.status == "APPROVED" and entry.reachable is False
    else:
        assert entry.status in ("IMPLEMENTED", "VERIFIED") and entry.reachable is True and entry.contract_tests


def test_ec_real_catalog_loads() -> None:
    """error_codes.yaml 真實契約目錄可正常載入。"""
    _ec()  # 不 raise 即通過


def test_ec_credentials_unresolved_not_an_error_code() -> None:
    """CREDENTIALS_UNRESOLVED 僅為 session last_error，不得出現在 error_code 目錄。"""
    assert "CREDENTIALS_UNRESOLVED" not in _ec_by_code()


def test_ec_no_passthrough_meta_entry() -> None:
    """passthrough 必須為空（SC-34 OD-14 #1 移除 last_error_passthrough meta entry）。"""
    codes, passthrough = _ec()
    assert passthrough == ()


def test_ec_bc03_status_tracks_change() -> None:
    """COMMAND_ABORTED_IN_FLIGHT 狀態應依 BC-03 推進，且屬性符合規範。"""
    by = _ec_by_code()
    assert "COMMAND_ABORTED_IN_FLIGHT" in by
    e = by["COMMAND_ABORTED_IN_FLIGHT"]
    _assert_status_tracks_change(e, _get_change_status("BC-03"))
    assert e.retryable == "no"
    assert e.uart_tx == "possible"
    assert "BC-03" in e.behavior_change
    # OD-62：file.push／file.pull 的同步回應亦使用此碼，故介面為 rpc＋rec。
    assert tuple(e.scope.interfaces) == ("rpc", "rec")


def test_ec_sc19_status_tracks_change() -> None:
    """TEST_DEVICE_ALLOWLIST_REJECTED 狀態應依 SC-19 推進，且介面為 proc。"""
    by = _ec_by_code()
    assert "TEST_DEVICE_ALLOWLIST_REJECTED" in by
    e = by["TEST_DEVICE_ALLOWLIST_REJECTED"]
    _assert_status_tracks_change(e, _get_change_status("SC-19"))
    assert tuple(e.scope.interfaces) == ("proc",)
    assert "SC-19" in e.behavior_change


def test_ec_proc_only_codes() -> None:
    """DAEMON_ALREADY_RUNNING 與 SOCKET_UNAVAILABLE 之介面僅為 proc。"""
    by = _ec_by_code()
    for code in ("DAEMON_ALREADY_RUNNING", "SOCKET_UNAVAILABLE"):
        assert code in by
        assert tuple(by[code].scope.interfaces) == ("proc",)


def test_ec_rec_codes() -> None:
    """REC 錯誤碼之 interfaces 必須包含 rec。"""
    by = _ec_by_code()
    for code in ("FLUSHED_BY_RECOVERY", "FLUSHED_BY_SHUTDOWN", "SEND_FAILED", "COMMAND_FAILED"):
        assert code in by
        assert "rec" in by[code].scope.interfaces


def test_flushed_by_shutdown_retryability_distinguishes_queued_and_in_flight() -> None:
    """排隊未送出的命令可重送，在途操作則先確認副作用。"""
    entry = _ec_by_code()["FLUSHED_BY_SHUTDOWN"]
    assert entry.retryable == "conditional"
    assert "尚未執行" in entry.meaning
    assert "排隊" in entry.meaning
    assert "可能已送出" in entry.meaning
    assert "尚未送出" in entry.agent_action
    assert "READY" in entry.agent_action
    assert "可重送" in entry.agent_action
    assert "可能已送出" in entry.agent_action
    assert "確認實際副作用" in entry.agent_action
    assert "不得只憑此錯誤碼自動重送" in entry.agent_action


def test_ec_frame_codes() -> None:
    """RPC framing 錯誤碼之 interfaces 必須包含 rpc_frame。"""
    by = _ec_by_code()
    for code in ("INVALID_JSON", "INVALID_REQUEST", "INVALID_METHOD", "EXCEPTION"):
        assert code in by
        assert "rpc_frame" in by[code].scope.interfaces


def test_ec_client_codes() -> None:
    """CLI client 錯誤碼之 interfaces 必須包含 cli_client。"""
    by = _ec_by_code()
    for code in ("TIMEOUT", "SOCKET_ERROR", "EMPTY_RESPONSE", "INVALID_RESPONSE"):
        assert code in by
        assert "cli_client" in by[code].scope.interfaces


def test_ec_retryable_frozen_values() -> None:
    """關鍵錯誤碼之 retryable 凍結值比對。"""
    by = _ec_by_code()
    assert by["AUTOBOOT_QUIET"].retryable == "yes"
    assert by["READY_UNCONFIRMED"].retryable == "no"
    assert by["SEND_FAILED"].retryable == "no"
    assert by["TIMEOUT"].retryable == "conditional"
    assert by["FLUSHED_BY_RECOVERY"].retryable == "yes"
    assert by["INVALID_JSON"].retryable == "fix_args"
    assert by["INTERNAL_ERROR"].retryable == "no"
    assert by["DAEMON_NOT_READY"].retryable == "conditional"


def test_ec_uart_tx_gate_rejects_are_none() -> None:
    """閘門拒絕與未發送即清除之碼 uart_tx 為 none，特定情境為 confirmed 或 possible。"""
    by = _ec_by_code()
    none_codes = (
        "SESSION_NOT_READY",
        "AUTOBOOT_QUIET",
        "READY_UNCONFIRMED",
        "CMD_TOO_LONG",
        "CMD_CONTAINS_NEWLINE",
        "SESSION_QUEUE_FULL",
        "FLUSHED_BY_RECOVERY",
    )
    for code in none_codes:
        assert by[code].uart_tx == "none"
    assert by["PROMPT_TIMEOUT"].uart_tx == "confirmed"
    assert by["SEND_FAILED"].uart_tx == "possible"


def test_ec_unreachable_set() -> None:
    """EXISTING 不可達碼集合精確凍結，且所有 APPROVED 碼必須不可達。"""
    by = _ec_by_code()
    unreachable_existing = {c for c, e in by.items() if not e.reachable and e.status == "EXISTING"}
    assert unreachable_existing == {"FLASH_TARGET_IS_CONSOLE", "UNKNOWN_EVENT_CMD", "COMMAND_FAILED", "NOT_READY"}
    approved = {c for c, e in by.items() if e.status == "APPROVED"}
    unreachable = {c for c, e in by.items() if not e.reachable}
    assert approved <= unreachable


def test_ec_ok_response_codes() -> None:
    """出現在 ok:true 回應中的代碼其 retryable 必須為 no。"""
    by = _ec_by_code()
    ok_response_entries = [e for e in by.values() if e.ok_response is True]
    assert len(ok_response_entries) > 0, "應至少有一筆 ok_response 為 true 的代碼"
    for e in ok_response_entries:
        assert e.retryable == "no"


def test_ec_shape_quirks_frozen() -> None:
    """特定錯誤碼之 extra_fields 形狀特性凍結。"""
    by = _ec_by_code()
    assert "error" in by["INVALID_RULE_SCHEMA"].extra_fields
    assert "detail" in by["LOG_OPEN_FAILED"].extra_fields
    assert "retry_after_s" in by["AUTOBOOT_QUIET"].extra_fields
    assert "retry_after_s" not in by["READY_UNCONFIRMED"].extra_fields
    # 租約識別欄位：Rust 遷移不得丟失 interactive_id（審查追加）
    assert "interactive_id" in by["INTERACTIVE_EXPIRED"].extra_fields
    assert "interactive_id" in by["SESSION_NOT_READY"].extra_fields


def test_ec_exit_codes_frozen() -> None:
    """CLI local 錯誤碼之 exit_codes 映射凍結。"""
    by = _ec_by_code()
    assert by["REMOTE_NOT_SUPPORTED"].exit_codes == {"daemon start": 2}  # BC-05／SC-27：connect／benches／remote 不再回此碼
    assert by["INVALID_COMPLETION_REGEX"].exit_codes["cmd submit"] == 1
    assert by["SAMPLE_READ_FAILED"].exit_codes == {"profile test": 0}
    assert {"event", "daemon stop", "connect", "benches", "remote"} <= set(by["INTERNAL_ERROR"].exit_codes)
    assert by["INVALID_ARGS"].exit_codes["argparse-boundary"] == 1


def test_ec_non_codes_absent() -> None:
    """非錯誤碼之輔助或警告代碼不得收錄於 error_codes 目錄。"""
    by = _ec_by_code()
    non_codes = {"CMD_LENGTH_WARNING", "NOT_BOOTLOADER", "INVALID_INTERACTIVE_ENCODING", "EMPTY_COMMAND"}
    assert not (non_codes & set(by))


def test_ec_constants_recorded() -> None:
    """對應之 Python 常數名稱正確記錄於目錄 entry。"""
    by = _ec_by_code()
    assert by["CMD_TOO_LONG"].constant == "ERROR_CMD_TOO_LONG"
    assert by["INVALID_COMPLETION_REGEX"].constant == "ERROR_INVALID_COMPLETION_REGEX"


# ==============================================================================
# Task T4: session_last_errors.yaml 與 diagnostic_aux.yaml 真實目錄測試
# ==============================================================================


def _le():
    return _load().load_session_last_errors(ROOT)


def _le_by_val():
    return {e.value: e for e in _le()}


def _aux():
    return _load().load_aux(ROOT)


def test_le_real_dynamic_prefixes() -> None:
    """動態前綴 last_error 項目集合精確比對。"""
    import types

    cat = types.SimpleNamespace(last_errors=_le())
    assert {v.value for v in cat.last_errors if v.kind == "dynamic_prefix"} == {
        "REPROBE_FAILED:*",
        "ATTACH_FAILED:*",
        "BRIDGE_DOWN:*",
    }


def test_le_real_credentials_unresolved_frozen() -> None:
    """CREDENTIALS_UNRESOLVED 之屬性凍結（terminal、禁止自動重探、獨立命名空間、logging 與手動恢復）。"""
    by = _le_by_val()
    assert "CREDENTIALS_UNRESOLVED" in by
    entry = by["CREDENTIALS_UNRESOLVED"]
    assert entry.terminal is True
    assert entry.auto_reprobe_attached is False
    assert entry.auto_reprobe_detached is False
    assert entry.error_code_namespace == "forbidden"
    assert "credentials_unresolved" in entry.logging
    assert "session attach" in entry.manual_recovery


def test_le_real_user_env_missing_unreachable() -> None:
    """USER_ENV_MISSING 為不可達（reachable is False），且附有非空 unreachable_reason。"""
    by = _le_by_val()
    assert "USER_ENV_MISSING" in by
    entry = by["USER_ENV_MISSING"]
    assert entry.reachable is False
    assert bool(entry.unreachable_reason)


def test_le_real_prompt_unavailable_reprobe_attached_only() -> None:
    """PROMPT_UNAVAILABLE 僅在 ATTACHED 狀態下自動重探。"""
    by = _le_by_val()
    assert "PROMPT_UNAVAILABLE" in by
    entry = by["PROMPT_UNAVAILABLE"]
    assert entry.auto_reprobe_attached is True
    assert entry.auto_reprobe_detached is False


def test_le_real_transport_stall_detail_frozen() -> None:
    """TRANSPORT_STALL 之 detail 與 logging 內容凍結。"""
    by = _le_by_val()
    assert "TRANSPORT_STALL" in by
    entry = by["TRANSPORT_STALL"]
    assert "transport_stall_hint" in entry.detail
    assert "transport_stall_suspected" in entry.logging
    assert "WARNING" in entry.logging


def test_le_real_bootloader_stuck_detail() -> None:
    """BOOTLOADER_STUCK 之 detail 欄位包含 matched_prompt=。"""
    by = _le_by_val()
    assert "BOOTLOADER_STUCK" in by
    entry = by["BOOTLOADER_STUCK"]
    assert "matched_prompt=" in entry.detail


def test_le_real_promoted_attach_subset() -> None:
    """提升至 RPC error_code 的 last_error 子集驗證。"""
    by = _le_by_val()
    for code in ("PROMPT_UNAVAILABLE", "CREDENTIALS_UNRESOLVED", "RX_FLOOD"):
        assert by[code].promoted_via == ("session.attach", "session.recover")
    for code in ("CLEARED", "RELEASED", "REBOUND"):
        assert by[code].promoted_via == ()


def test_le_real_reprobe_matches_runtime_rule(tmp_path: Path) -> None:
    """named last_error 之 auto_reprobe 欄位與 SessionManager 執行期邏輯逐值一致；Rust 的已登記差異逐項列出（契約以 Rust 為準）。"""
    from sw_core.session_manager import SessionManager
    from sw_core.wal import WalWriter

    sm = SessionManager(
        [],
        WalWriter(wal_dir=str(tmp_path)),
        on_ready=lambda _sid: None,
        on_detached=lambda _sid: None,
    )
    by = _le_by_val()
    named_entries = [e for e in by.values() if e.kind == "named"]
    assert len(named_entries) > 0
    rust_only = {"READY_NONCE_TIMEOUT": (True, False), "POST_LOGIN_CMD_TIMEOUT": (True, True)}  # BC-60、DF-27
    for value, rust in rust_only.items():
        assert (by[value].auto_reprobe_attached, by[value].auto_reprobe_detached) == rust, value
        assert not any(sm._is_reprobe_prompt_error(state, value) for state in ("ATTACHED", "DETACHED")), f"{value} 已無差異"
    for entry in named_entries:
        if entry.value in rust_only:
            continue
        assert sm._is_reprobe_prompt_error("ATTACHED", entry.value) == entry.auto_reprobe_attached, (
            f"{entry.value} in ATTACHED mismatch"
        )
        assert sm._is_reprobe_prompt_error("DETACHED", entry.value) == entry.auto_reprobe_detached, (
            f"{entry.value} in DETACHED mismatch"
        )


def test_le_real_console_unlock_prompt_timeout_not_terminal() -> None:
    """CONSOLE_UNLOCK_PROMPT_TIMEOUT 非終態，且兩狀態皆具備自動重探資格。"""
    by = _le_by_val()
    assert "CONSOLE_UNLOCK_PROMPT_TIMEOUT" in by
    entry = by["CONSOLE_UNLOCK_PROMPT_TIMEOUT"]
    assert entry.terminal is False
    assert entry.auto_reprobe_attached is True
    assert entry.auto_reprobe_detached is True


def test_le_real_cleared_by_present() -> None:
    """每個 last_error 值之 cleared_by 皆非空，且 CREDENTIALS_UNRESOLVED 僅包含操作者清除項。"""
    entries = _le()
    for entry in entries:
        assert entry.cleared_by, f"{entry.value} 之 cleared_by 不得為空"
    by = {e.value: e for e in entries}
    cu = by["CREDENTIALS_UNRESOLVED"]
    assert all(item.startswith("operator:") for item in cu.cleared_by)
    assert "operator:session.attach" in cu.cleared_by
    assert "operator:session.recover" in cu.cleared_by


def test_le_real_not_in_error_code_namespace() -> None:
    """所有標記為 forbidden 之 last_error 值均不得出現在 error_codes 目錄中。"""
    cat = _load()
    ec_codes, _ = cat.load_error_codes(ROOT)
    ec_names = {e.code for e in ec_codes}
    entries = _le()
    forbidden = [e.value for e in entries if e.error_code_namespace == "forbidden"]
    assert len(forbidden) > 0
    for val in forbidden:
        assert val not in ec_names


def test_aux_real_classifications() -> None:
    """診斷分類之唯一性、特定項目動作及 recommended_actions 覆蓋性驗證。"""
    aux = _aux()

    def _c_val(c):
        return getattr(c, "value", c[0])

    def _c_acts(c):
        return getattr(c, "recommended_actions", c[1])

    def _ra_val(r):
        return getattr(r, "value", r[0])

    c_vals = [_c_val(c) for c in aux.classifications]
    assert len(set(c_vals)) == len(c_vals), "classifications 值必須唯一"

    by_val = {_c_val(c): _c_acts(c) for c in aux.classifications}
    assert "BOOTLOADER" in by_val
    assert tuple(by_val["BOOTLOADER"]) == ("recover_interactive",)
    assert "OK" in by_val
    assert tuple(by_val["OK"]) == ("none",)

    rec_actions = {_ra_val(r) for r in aux.recommended_actions}
    for acts in by_val.values():
        for act in acts:
            assert act in rec_actions, f"classification action {act} 未在 aux.recommended_actions 中"


def test_aux_real_recommended_actions_cover_emitters() -> None:
    """程式碼中所有 recommended_action 輸出點之字面值必須收錄於 aux.recommended_actions。"""
    import ast

    def _extract_constants(node: ast.AST) -> set[str]:
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            return {node.value}
        if isinstance(node, ast.IfExp):
            return _extract_constants(node.body) | _extract_constants(node.orelse)
        return set()

    found_actions: set[str] = set()
    for py_file in sorted((ROOT / "sw_core").glob("*.py")):
        tree = ast.parse(py_file.read_text(encoding="utf-8"), filename=str(py_file))
        for node in ast.walk(tree):
            if isinstance(node, ast.Dict):
                for k, v in zip(node.keys, node.values):
                    if isinstance(k, ast.Constant) and k.value == "recommended_action":
                        found_actions |= _extract_constants(v)
            elif isinstance(node, ast.Assign):
                for target in node.targets:
                    if (
                        isinstance(target, ast.Subscript)
                        and isinstance(target.slice, ast.Constant)
                        and target.slice.value == "recommended_action"
                    ):
                        found_actions |= _extract_constants(node.value)

    assert len(found_actions) > 0, "應至少掃描出若干 recommended_action 輸出點"
    aux = _aux()
    aux_actions = {getattr(r, "value", r[0]) for r in aux.recommended_actions}
    assert found_actions <= aux_actions, f"未收錄的 recommended_actions: {found_actions - aux_actions}"


def test_aux_real_warning_not_error_code() -> None:
    """CMD_LENGTH_WARNING 僅存在於 aux.warning_codes，不得出現於 error_codes。"""
    aux = _aux()
    warn_codes = {getattr(w, "code", w[0]) for w in aux.warning_codes}
    assert "CMD_LENGTH_WARNING" in warn_codes

    cat = _load()
    ec_codes, _ = cat.load_error_codes(ROOT)
    ec_names = {e.code for e in ec_codes}
    assert "CMD_LENGTH_WARNING" not in ec_names


# ==============================================================================
# Task T5: contracts/behavior_changes.yaml（BC／SC／DF 登記）真實目錄測試
# ==============================================================================


def _bc():
    return _load().load_behavior_changes(ROOT)


def _bc_changes():
    return _bc()[0]


def _bc_by_id():
    return {c.id: c for c in _bc_changes()}


# 0.5.1 起依 OD-111 新增的 Rust-only BC（rulings/v051.md「0.5.1 行為差異登錄規則」第 1、8 點；
# 編號由編排者指派，各工作包只把自己的編號加進這個集合）。
_V051_BC_IDS: frozenset[str] = frozenset({"BC-06", "BC-07", "BC-08", "BC-09", "BC-10", "BC-11", "BC-12", "BC-13", "BC-14", "BC-15", "BC-16", "BC-17", "BC-18", "BC-19", "BC-20", "BC-21", "BC-22", "BC-23", "BC-24", "BC-25", "BC-26", "BC-27", "BC-28", "BC-29", "BC-30", "BC-31", "BC-32", "BC-33", "BC-35", "BC-40", "BC-41", "BC-42", "BC-36", "BC-34", "BC-43", "BC-44", "BC-45", "BC-37", "BC-38", "BC-47", "BC-48", "BC-46", "BC-39", "BC-49", "BC-50", "BC-51", "BC-52", "BC-53", "BC-54", "BC-55", "BC-56", "BC-59", "BC-60", "BC-57", "BC-58", "BC-61", "BC-62", "BC-63", "BC-64", "BC-65", "BC-66", "BC-67", "BC-68", "BC-69"})
_V051_BC_APPROVAL_DATES: dict[str, str] = {"BC-06": "2026-11-22", "BC-07": "2026-11-23", "BC-08": "2026-11-23", "BC-09": "2026-11-25", "BC-10": "2026-11-24", "BC-11": "2026-11-29", "BC-12": "2026-11-23", "BC-13": "2026-11-22", "BC-14": "2026-11-23", "BC-15": "2026-11-29", "BC-16": "2026-11-23", "BC-17": "2026-11-25", "BC-18": "2026-11-24", "BC-19": "2026-11-24", "BC-20": "2026-11-24", "BC-21": "2026-11-24", "BC-22": "2026-11-24", "BC-23": "2026-11-24", "BC-24": "2026-11-25", "BC-25": "2026-12-16", "BC-26": "2026-12-17", "BC-27": "2026-12-18", "BC-28": "2026-12-18", "BC-29": "2026-12-19", "BC-30": "2026-12-18", "BC-31": "2026-12-18", "BC-32": "2026-12-18", "BC-33": "2026-12-18", "BC-35": "2026-12-23", "BC-40": "2026-12-24", "BC-41": "2026-12-24", "BC-42": "2026-12-24", "BC-36": "2026-12-23", "BC-34": "2026-12-23", "BC-43": "2026-12-22", "BC-44": "2026-12-22", "BC-45": "2026-12-24", "BC-37": "2026-12-25", "BC-38": "2026-12-25", "BC-47": "2026-12-25", "BC-48": "2026-12-26", "BC-46": "2026-12-26", "BC-39": "2026-12-26", "BC-49": "2026-12-26", "BC-50": "2026-12-26", "BC-51": "2026-12-26", "BC-52": "2026-12-26", "BC-53": "2027-01-01", "BC-54": "2027-01-01", "BC-55": "2027-01-01", "BC-56": "2027-01-01", "BC-59": "2027-01-01", "BC-60": "2027-01-01", "BC-57": "2027-01-01", "BC-58": "2027-01-01", "BC-61": "2027-01-01", "BC-62": "2027-01-02", "BC-63": "2027-01-02", "BC-64": "2027-01-02", "BC-65": "2027-01-02", "BC-66": "2027-01-02", "BC-67": "2027-01-02", "BC-68": "2027-01-02", "BC-69": "2027-01-02"}


def test_bc_real_five_bcs_registered() -> None:
    """原始五項 BC 全部登記；其餘只接受明列、依 OD-111 核准的 0.5.1 Rust-only 項目。"""
    changes, _, _ = _bc()
    bc_entries = [c for c in changes if c.kind == "BC"]
    original = {"BC-01", "BC-02", "BC-03", "BC-04", "BC-05"}
    assert {c.id for c in bc_entries} == original | _V051_BC_IDS
    assert set(_V051_BC_APPROVAL_DATES) == _V051_BC_IDS
    for c in bc_entries:
        assert c.status != "PROPOSED"
        assert c.approval.owner == "hamanpaul"
        if c.id in original:
            assert c.approval.decision_ref == "OD-04"
            assert c.approval.date == "2026-10-15"
        else:
            assert c.approval.decision_ref == "OD-111"
            assert c.approval.date == _V051_BC_APPROVAL_DATES[c.id]
            assert c.scope == "rust_only"
            assert "OD-111" in c.related_decisions


def test_bc08_doctor_profile_template_fields_registered() -> None:
    """BC-08、P4 案例與 doctor 機器介面依裁決一致。"""
    behavior = yaml.safe_load((ROOT / "contracts" / "behavior_changes.yaml").read_text(encoding="utf-8"))
    change = next(item for item in behavior["changes"] if item["id"] == "BC-08")
    expected_case_ids = {
        "bc08-doctor-profile-template-fields",
        "bc08-doctor-profile-unavailable",
    }
    assert change["kind"] == "BC"
    assert change["status"] == "IMPLEMENTED"
    assert change["approval"]["decision_ref"] == "OD-111"
    assert change["scope"] == "rust_only"
    assert change["ab_participation"] == "absolute_only"
    assert change["applies_to"]["python"] is None
    assert change["applies_to"]["rust"]["stage"] == "stage-1b"
    assert change["phases"] == ["P4"]
    def assert_bc08_revision(catalog: dict[str, Any], bc08: dict[str, Any]) -> None:
        assert type(catalog["revision"]) is int and catalog["revision"] > 0
        approved_at = bc08["approved_at_revision"]
        assert type(approved_at) is int and 0 < approved_at <= catalog["revision"]
        # BC-08 的內容與最後變更核准 revision 綁定；變更 BC-08 時須同時更新此指紋與 revision。
        assert approved_at == 24
        content = {key: value for key, value in bc08.items() if key != "approved_at_revision"}
        canonical = json.dumps(content, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
        assert hashlib.sha256(canonical).hexdigest() == "deed7e4e4a4cbf8d1133f23423782b438d73c6e0873715c693822f483dbe457c"

    assert_bc08_revision(behavior, change)
    advanced_behavior = json.loads(json.dumps(behavior))
    advanced_behavior["revision"] += 1
    advanced_change = next(item for item in advanced_behavior["changes"] if item["id"] == "BC-08")
    assert advanced_change == change
    assert_bc08_revision(advanced_behavior, advanced_change)
    earlier_approval = json.loads(json.dumps(behavior))
    earlier_change = next(item for item in earlier_approval["changes"] if item["id"] == "BC-08")
    earlier_change["approved_at_revision"] = 1
    with pytest.raises(AssertionError):
        assert_bc08_revision(earlier_approval, earlier_change)
    changed_content = json.loads(json.dumps(behavior))
    changed_change = next(item for item in changed_content["changes"] if item["id"] == "BC-08")
    changed_change["title"] += "（未同步核准 revision）"
    with pytest.raises(AssertionError):
        assert_bc08_revision(changed_content, changed_change)
    future_approval = json.loads(json.dumps(behavior))
    future_approval["revision"] = change["approved_at_revision"] - 1
    with pytest.raises(AssertionError):
        assert_bc08_revision(future_approval, change)
    assert set(change["case_ids"]) == expected_case_ids
    assert "OD-111" in change["related_decisions"]

    cli_schema = json.loads((ROOT / "contracts" / "cli_schema.json").read_text(encoding="utf-8"))
    doctor_check = cli_schema["x-doctor-checks"]["profile_template_fields"]
    assert doctor_check["advisory"] is True
    assert doctor_check["comparison_status"] == [
        "matched",
        "missing_fields",
        "not_materialized",
        "unavailable",
        "no_common_templates",
    ]
    assert set(doctor_check["extra_fields"]) == {
        "comparison_status",
        "missing_fields",
        "compared_templates",
        "reason",
    }


    assert doctor_check["invariants"] == [
        "matched: ok=true, missing_fields={}",
        "missing_fields: ok=false, missing_fields is non-empty",
        "not_materialized|unavailable|no_common_templates: ok=false, missing_fields=null",
        "compared_templates and each missing_fields key list are sorted",
    ]

    class UniqueKeyLoader(yaml.SafeLoader):
        """拒絕一般 PyYAML 會靜默採後值的重複 mapping key。"""

        def construct_mapping(self, node, deep=False):
            self.flatten_mapping(node)
            mapping = {}
            for key_node, value_node in node.value:
                key = self.construct_object(key_node, deep=deep)
                try:
                    duplicate = key in mapping
                except TypeError as exc:
                    raise yaml.constructor.ConstructorError(
                        "while constructing a mapping", node.start_mark,
                        "found an unhashable key", key_node.start_mark,
                    ) from exc
                if duplicate:
                    raise yaml.constructor.ConstructorError(
                        "while constructing a mapping", node.start_mark,
                        f"found duplicate key {key!r}", key_node.start_mark,
                    )
                mapping[key] = self.construct_object(value_node, deep=deep)
            return mapping

    coverage = yaml.load(
        (ROOT / "contracts" / "coverage_map.yaml").read_text(encoding="utf-8"),
        Loader=UniqueKeyLoader,
    )
    coverage_entry = coverage["entries"]["bc:BC-08"]
    assert coverage_entry["owner_phase"] == "P4"
    assert coverage_entry["nodeids"]
    assert all(nodeid.startswith("cargo:") for nodeid in coverage_entry["nodeids"])
    l1_lock = json.loads((ROOT / "tests" / "acceptance" / "l1_required.lock.json").read_text(encoding="utf-8"))
    locked_cargo_nodeids = {
        nodeid
        for set_id in ("p7_gate:cargo-test-workspace", "s21_core", "s22_gate:cargo_workspace")
        for nodeid in l1_lock["sets"][set_id]["linux"]["nodeids"]
    }
    assert set(coverage_entry["nodeids"]) <= locked_cargo_nodeids
    approval = coverage["l1_only_approvals"]["bc:BC-08"]
    assert approval == {
        "l1_only": True,
        "reason": "OD-99 準則（OD-111，2026-11-22 Python 凍結）：bc:BC-08 只有 Rust Cargo L1 節點，沒有 Python 黑箱或 contract_tests；明列 l1_only，不宣稱 Python 等價。",
    }

    p4_cases = yaml.safe_load((ROOT / "tests" / "acceptance" / "p4_case_map.yaml").read_text(encoding="utf-8"))
    mapped_case_ids = {item["case_id"] for item in p4_cases["cases"]}
    assert expected_case_ids <= mapped_case_ids


def test_bc09_timeout_recovery_keys_registered() -> None:
    """BC-09 記錄 p290 的 Rust-only profile、recovery 與 setup 遷移契約。"""
    behavior = yaml.safe_load((ROOT / "contracts" / "behavior_changes.yaml").read_text(encoding="utf-8"))
    change = next(item for item in behavior["changes"] if item["id"] == "BC-09")
    # 全檔 revision 會隨後續 BC 登錄前進；只要求不小於 BC-09 的核准 revision。
    assert behavior["revision"] >= change["approved_at_revision"]
    assert change["kind"] == "BC"
    assert change["status"] == "IMPLEMENTED"
    assert change["approval"] == {
        "owner": "hamanpaul",
        "date": "2026-11-25",
        "decision_ref": "OD-111",
        "basis": "owner_decision",
    }
    assert change["approved_at_revision"] == 24
    assert change["scope"] == "rust_only"
    assert change["ab_participation"] == "absolute_only"
    assert change["applies_to"]["python"] is None
    assert change["phases"] == ["P7"]
    assert change["case_ids"] == ["bc09-timeout-recovery-keys"]
    assert change["related_decisions"] == ["OD-111"]
    coverage = yaml.safe_load((ROOT / "contracts" / "coverage_map.yaml").read_text(encoding="utf-8"))
    entry = coverage["entries"]["bc:BC-09"]
    assert entry["owner_phase"] == "P7"
    assert "cargo:sw-daemon::dispatch::p290_rpc_timeout_uses_effective_profile_keys_for_uart_and_wal" in entry["nodeids"]
    assert "cargo:sw-proto::timeout_recovery_keys::rust_only_contract_matrix_matches_generated_golden" in entry["nodeids"]
    l1_lock = json.loads((ROOT / "tests" / "acceptance" / "l1_required.lock.json").read_text(encoding="utf-8"))
    locked_cargo_nodeids = {
        nodeid
        for set_id in ("p7_gate:cargo-test-workspace", "s21_core", "s22_gate:cargo_workspace")
        for nodeid in l1_lock["sets"][set_id]["linux"]["nodeids"]
    }
    assert set(entry["nodeids"]) <= locked_cargo_nodeids
    approval = coverage["l1_only_approvals"]["bc:BC-09"]
    assert approval == {
        "l1_only": True,
        "reason": "OD-99 準則（OD-111，2026-11-22 Python 凍結）：bc:BC-09 只有 Rust Cargo L1 節點，沒有 Python 黑箱或 contract_tests；明列 l1_only，不宣稱 Python 等價。",
    }

def test_bc_real_approval_owner_by_basis() -> None:
    """每筆變更之 approval.owner 符合 basis 映射，SC-19 為 OD-11，DF 均為 reconciliation。"""
    cat = _load()
    mapping = cat.APPROVAL_OWNER_BY_BASIS
    changes, _, _ = _bc()
    by_id = {c.id: c for c in changes}
    for c in changes:
        assert c.approval.owner == mapping[c.approval.basis], (
            f"{c.id} approval.owner mismatch: expected {mapping[c.approval.basis]}, got {c.approval.owner}"
        )
    sc19 = by_id["SC-19"]
    assert sc19.approval.basis == "owner_decision"
    assert sc19.approval.decision_ref == "OD-11"
    df_entries = [c for c in changes if c.kind == "DF"]
    assert len(df_entries) > 0
    for df in df_entries:
        assert df.approval.basis == "reconciliation"


def test_bc_real_bc_case_ids_frozen() -> None:
    """BC-03 案例 ID 凍結；BC-01 包含 oracle progress 案例與 OD-13 關聯決策。"""
    by_id = _bc_by_id()
    assert by_id["BC-03"].case_ids == (
        "bc03-aborted-in-flight-after-1byte",
        "bc03-unknown-outcome-send-failed",
        "bc03-no-auto-resend",
    )
    assert "bc01-f12-oracle-progress" in by_id["BC-01"].case_ids
    assert "OD-13" in by_id["BC-01"].related_decisions


# 整合主線 feature/rust-refactor-p8（2e642648）contracts/behavior_changes.yaml 實際讀檔所得的 SC 集合（35 項，非推算範圍）：
# SC-01～SC-31 扣 SC-08（OD-14 #3 撤回、編號不重用）；SC-30 由 P7 Task 0 登記（08 §0.5）；SC-34／SC-35 由 P1-OC（02b）登記；
# SC-36 由 P4 Task 19 登記（OD-15）；SC-37 依 OD-21 登記；SC-39 依 OD-48 登記。SC-33 依擁有者 OD-79 撤回、SC-38 未佔用。
_MAINLINE_SC_AT_2E642648 = frozenset({
    "SC-01", "SC-02", "SC-03", "SC-04", "SC-05", "SC-06", "SC-07", "SC-09", "SC-10", "SC-11", "SC-12", "SC-13",
    "SC-14", "SC-15", "SC-16", "SC-17", "SC-18", "SC-19", "SC-20", "SC-21", "SC-22", "SC-23", "SC-24", "SC-25",
    "SC-26", "SC-27", "SC-28", "SC-29", "SC-30", "SC-31", "SC-34", "SC-35", "SC-36", "SC-37", "SC-39",
})


def test_bc_real_sc_df_ranges() -> None:
    """SC 集合＝整合主線（2e642648）實際目錄 ∪ P8 Task 1 新增的 SC-32；SC-33（OD-79 撤回）與 SC-08（OD-14 #3）不得出現。"""
    changes, _, _ = _bc()
    by_id = {c.id: c for c in changes}
    sc_ids = {c.id for c in changes if c.kind == "SC"}
    assert sc_ids == _MAINLINE_SC_AT_2E642648 | {"SC-32", "SC-40", "SC-41", "SC-42", "SC-43", "SC-44"}  # SC-40～SC-44：0.5.3（issue 280、322、182、233、393）
    assert "SC-33" not in sc_ids and "SC-08" not in sc_ids
    df_ids = {c.id for c in changes if c.kind == "DF"}
    # DF-19 由 P0 登記、P1 T20 實作（R5-F2）；DF-18 由 P7 Task 0 登記；DF-20～DF-22 依 OD-34～OD-44 登記；
    # DF-23／DF-24 依 OD-57／OD-73（P7）登記；DF-25 依 OD-77 登記；DF-26 依 OD-80 登記；DF-27 依 OD-81 登記。
    assert df_ids == {f"DF-{i:02d}" for i in range(1, 28)}

    df19 = by_id["DF-19"]
    assert df19.scope == "both"
    assert list(df19.phases) == ["P1", "P5", "P7"]
    assert df19.case_ids == ("df19-self-test-probe-quiet-fence",)
    assert "SES-16.6-08" in df19.reconciliation_refs
    assert df19.applies_rust_stage == "slice-2.1"

    # PA-OD-1／OD-21 (1)：SC-37 daemon 端 backend env 強制非原生後端 → Rust exit 1（parity #6／#71）。
    sc37 = by_id["SC-37"]
    assert sc37.scope == "rust_only" and sc37.applies_python_min is None
    assert sc37.applies_rust_stage == "slice-2.1"
    assert sc37.ab_participation == "absolute_only"
    assert "OD-21" in sc37.related_decisions
    assert "exit 1" in sc37.compatibility_impact and "SERIALWRAP_RPC_BACKEND" in sc37.compatibility_impact

    df20 = by_id["DF-20"]
    assert df20.scope == "both" and df20.applies_python_min == "0.4.0"
    assert df20.applies_rust_stage == "slice-2.2"
    assert df20.case_ids == ("df20-stale-interactive-id-no-replay",)
    assert "OD-37" in df20.related_decisions
    assert "INTERACTIVE_NOT_FOUND" in df20.compatibility_impact and "UART TX 為零" in df20.compatibility_impact

    df21 = by_id["DF-21"]
    assert df21.scope == "both" and df21.applies_python_min == "0.4.0"
    assert df21.applies_rust_stage == "slice-2.1"
    assert df21.case_ids == ("df21-recover-flush-atomic",)
    assert "OD-37" in df21.related_decisions
    assert "FLUSHED_BY_RECOVERY" in df21.compatibility_impact and "UART TX 為零" in df21.compatibility_impact

    df24 = by_id["DF-24"]
    assert df24.status == "IMPLEMENTED" and df24.scope == "both" and df24.applies_python_min == "0.4.0"
    assert df24.applies_rust_stage == "slice-2.3" and df24.ab_participation == "diff"
    assert list(df24.phases) == ["P7"]
    assert df24.case_ids == ("p7-selftest-recover-recover-force-timeout-attached",)
    assert "OD-73" in df24.related_decisions
    assert "6 秒" in df24.compatibility_impact and "session list" in df24.compatibility_impact
    assert "不把 Python 的長時間 lock 行為複製到 Rust" in df24.compatibility_impact

    df22 = by_id["DF-22"]
    assert df22.scope == "rust_only" and df22.applies_python_min is None
    assert df22.applies_rust_stage == "slice-2.1"
    assert df22.case_ids == ("df22-rx-window-merge-oldest",)
    assert "OD-43" in df22.related_decisions
    assert "merge_oldest" in df22.compatibility_impact and "不得低估" in df22.compatibility_impact

    df26 = by_id["DF-26"]
    assert df26.status in {"APPROVED", "IMPLEMENTED", "VERIFIED"} and df26.scope == "both" and df26.applies_python_min == "0.4.1"
    assert df26.applies_rust_stage == "slice-2.4" and df26.ab_participation == "diff"
    assert list(df26.phases) == ["P8"]
    assert df26.approval.decision_ref == "OD-80"
    assert df26.approval.date == "2026-11-06"
    assert "OD-80" in df26.related_decisions
    assert "131072" in df26.compatibility_impact
    assert "PULL_PARSE_FAILED" in df26.compatibility_impact
    assert "Python" in df26.compatibility_impact and "Rust" in df26.compatibility_impact
    assert df26.case_ids == ("f7-larger-file-not-truncated",)

    df27 = by_id["DF-27"]
    assert df27.status in {"APPROVED", "IMPLEMENTED", "VERIFIED"} and df27.scope == "both" and df27.applies_python_min == "0.4.1"
    assert df27.applies_rust_stage == "slice-2.3" and df27.ab_participation == "diff"
    assert list(df27.phases) == ["P7"]
    assert df27.approval.decision_ref == "OD-81"
    assert df27.approval.date == "2026-11-08"
    assert "OD-81" in df27.related_decisions
    assert "POST_LOGIN_CMD_TIMEOUT" in df27.compatibility_impact
    assert "DETACHED" in df27.compatibility_impact and "READY" in df27.compatibility_impact
    assert "Python" in df27.compatibility_impact and "Rust" in df27.compatibility_impact
    assert df27.case_ids == (
        "df27-python-post-login-timeout-stays-detached",
        "df27-rust-post-login-timeout-reprobes-ready",
    )


def test_bc_real_rust_only_python_null() -> None:
    """scope 為 rust_only 者 applies_python_min 為 None，特定 SC 項目為 rust_only（含 P4-T19 的 SC-36、P8-T1 的 SC-32）。"""
    changes, _, _ = _bc()
    by_id = {c.id: c for c in changes}
    for c in changes:
        if c.scope == "rust_only":
            assert c.applies_python_min is None, f"{c.id} applies_python_min 應為 None"
    for sc_id in ("SC-15", "SC-17", "SC-18", "SC-22", "SC-23", "SC-24", "SC-26", "SC-28", "SC-29", "SC-30", "SC-31", "SC-32", "SC-36"):
        assert sc_id in by_id, f"{sc_id} 未登記"
        assert by_id[sc_id].scope == "rust_only", f"{sc_id} scope 應為 rust_only"
    assert by_id["SC-25"].scope in {"rust_only", "python_when_manifest_present"}


def test_sc33_withdrawn_per_od79() -> None:
    """SC-33 依 OD-79 撤回：整筆自登記移除、編號保留不重用，其案例改列 SC-03，pending item 8 移除。"""
    changes, confirmations, _ = _bc()
    assert "SC-33" not in {c.id for c in changes}
    assert all(o.item != 8 for o in confirmations)
    assert not any("SC-33" in c.case_ids for c in changes)


def test_bc_real_sc22_switch_guard_not_force_overridable() -> None:
    """SC-22 supervision-mode set 護欄不可由 --force 覆寫，且停止必經交接（R1-F3）。"""
    by_id = _bc_by_id()
    sc22 = by_id["SC-22"]
    assert sc22.scope == "rust_only"
    assert any("§12.1" in ref for ref in sc22.spec_refs)
    assert "daemon.handoff_stop" in sc22.approval_conditions
    assert "supervision_set_safety_check" in sc22.approval_conditions
    assert "--force" in sc22.approval_conditions
    assert "force_ignored" in sc22.compatibility_impact
    assert sc22.case_ids == ("sc22-supervision-mode-set",)


@pytest.mark.case("sc36-win-installer-com0com-optional")
def test_sc36_registered() -> None:
    """SC-36（OD-15 Windows 安裝選用 com0com 元件）登記為 Rust-only、僅絕對值比對、P4／P8 階段，綁定 P4-T19 案例。"""
    sc36 = _bc_by_id()["SC-36"]
    assert sc36.scope == "rust_only"
    assert sc36.ab_participation == "absolute_only"
    assert list(sc36.phases) == ["P4", "P8"]
    assert sc36.approval.decision_ref == "OD-15"
    assert sc36.case_ids == ("sc36-win-installer-com0com-optional",)


@pytest.mark.case("sc39-legacy-daemon-handoff")
def test_sc39_registered() -> None:
    """SC-39（OD-48 含修訂：0.3.x 舊 daemon 改走舊版停止路徑、失敗不自動重啟）登記為 Rust-only、僅絕對值比對、P4 階段。"""
    sc39 = _bc_by_id()["SC-39"]
    assert sc39.scope == "rust_only" and sc39.applies_python_min is None
    assert sc39.ab_participation == "absolute_only"
    assert list(sc39.phases) == ["P4"]
    assert sc39.approval.decision_ref == "OD-48"
    assert sc39.case_ids == ("sc39-legacy-daemon-handoff",)
    assert "OD-48" in sc39.related_decisions and "OD-51" in sc39.related_decisions
    for phrase in ("METHOD_NOT_FOUND", "TOCTOU", "不送 SIGKILL", "連續維持 5 s", "不自動重啟任何 daemon", "supervision-mode set 維持拒絕"):
        assert phrase in sc39.compatibility_impact, phrase


def test_sc01_sc02_cover_file_transfer_per_od51() -> None:
    """OD-51：SC-01／SC-02 的 compatibility_impact 涵蓋 file.push／file.pull，並在 related_decisions 加 OD-51。"""
    by_id = _bc_by_id()
    for sc_id in ("SC-01", "SC-02"):
        change = by_id[sc_id]
        assert "file.push" in change.compatibility_impact and "file.pull" in change.compatibility_impact, sc_id
        assert "OD-51" in change.related_decisions, sc_id


def test_bc_real_ab_participation() -> None:
    """每筆變更之 ab_participation 與 scope 對應一致（both 為 diff，其餘為 absolute_only）。"""
    changes, _, _ = _bc()
    for c in changes:
        expected = "diff" if c.scope == "both" else "absolute_only"
        assert c.ab_participation == expected, (
            f"{c.id} ab_participation 期望為 {expected}，實際為 {c.ab_participation}"
        )


def test_bc_real_no_contract_revision_key() -> None:
    """contracts/behavior_changes.yaml 原始 YAML 文字不得包含 contract_revision 鍵。"""
    path = ROOT / "contracts" / "behavior_changes.yaml"
    text = path.read_text(encoding="utf-8")
    assert "contract_revision:" not in text


def test_bc_real_safety_invariants() -> None:
    """六項安全不變量清單及其關聯錯誤碼集合精確比對。"""
    cat = _load()
    _, _, invariants = _bc()
    assert [i.id for i in invariants] == list(cat.SAFETY_INVARIANTS)
    inv_by_id = {i.id: i for i in invariants}

    ec_codes, _ = cat.load_error_codes(ROOT)
    expected_zero_tx = {
        c.code
        for c in ec_codes
        if c.uart_tx == "none" and ({"rpc", "rec"} & set(c.scope.interfaces))
    }
    # M10：SC-42 的兩碼由編排者統一登記；此輪保留凍結檔並補上已授權的集合成員。
    zero_tx_on_reject = set(inv_by_id["zero_tx_on_reject"].error_codes) | {
        "PROFILE_RELOAD_CONFLICT", "PROFILE_RELOAD_INVALID",
    }
    assert zero_tx_on_reject == expected_zero_tx

    expected_no_auto_resend = {
        c.code for c in ec_codes if c.uart_tx in {"possible", "confirmed"}
    }
    assert set(inv_by_id["no_auto_resend"].error_codes) == expected_no_auto_resend


def test_bc_real_pending_items() -> None:
    """OD-14 全數裁決後不再有待確認項目（pending 清空）；確認項 #1～#7 的對照改由 test_p1oc_catalog.py 驗證。"""
    changes, confirmations, _ = _bc()
    pending = {c.id: c.owner_item for c in changes if c.owner_confirmation == "pending_default"}
    assert pending == {}
    assert [o.item for o in confirmations] == []


def test_bc_real_case_ids_globally_unique() -> None:
    """behavior_changes 中所有案例 ID（case_ids）全域唯一，無重複定義。"""
    changes, _, _ = _bc()
    all_case_ids = [cid for c in changes for cid in c.case_ids]
    assert len(all_case_ids) == len(set(all_case_ids)), (
        f"存在重複的 case_ids: {[cid for cid in all_case_ids if all_case_ids.count(cid) > 1]}"
    )


def test_bc_real_error_code_refs_resolve() -> None:
    """error_codes.yaml 中每筆 behavior_change 參照之 ID 均存在於 behavior_changes 目錄。"""
    cat = _load()
    ec_codes, _ = cat.load_error_codes(ROOT)
    changes, _, _ = _bc()
    change_ids = {c.id for c in changes}
    for ec in ec_codes:
        for ref in ec.behavior_change:
            assert ref in change_ids, (
                f"error_code {ec.code} 參照未知的 behavior_change ID: {ref}"
            )


def test_bc_real_sc23_sc18_autostart_hold_registered() -> None:
    """SC-23 與 SC-18 登記交接拉起抑制（R5-F1）護欄、條件與案例 ID。"""
    by_id = _bc_by_id()
    sc23 = by_id["SC-23"]
    for needle in (
        "RefuseManualStart=yes",
        "Restart=no",
        "90-serialwrap-update-hold.conf",
        "重新交接",
        "update_autostart_hold",
    ):
        assert needle in sc23.compatibility_impact, f"SC-23 compatibility_impact 缺少 '{needle}'"
    assert "§12.1 步驟 3" in sc23.approval_conditions
    assert sc23.scope == "rust_only"
    assert sc23.case_ids == ("sc23-setup-rollback",)

    sc18 = by_id["SC-18"]
    for needle in ("install-journal.json", "autostart.lock"):
        assert needle in sc18.compatibility_impact, f"SC-18 compatibility_impact 缺少 '{needle}'"
    assert sc18.scope == "rust_only"
    assert sc18.case_ids == ("sc18-windows-ondemand-autostart",)


def test_bc_real_sc21_reference_exact() -> None:
    """SC-21 規格依據為調和表 §4.2 #17；表格 escaped pipe 曾使參照吞入描述文字，精確斷言防回歸。"""
    sc21 = _bc_by_id()["SC-21"]
    assert sc21.approval.decision_ref == "serialwrap-rust-spec-final.md §4.2 #17"
    assert sc21.spec_refs == ("§4.2 #17",)


def test_bc_real_reference_format_guard() -> None:
    """所有 decision_ref 與 spec_refs 不得含 Markdown 反引號、">" 或 "|"；spec_final 的 decision_ref 必須以定稿規格檔名開頭。"""
    changes, _, _ = _bc()
    for c in changes:
        for ref in (c.approval.decision_ref, *c.spec_refs):
            for bad in ("`", ">", "|"):
                assert bad not in ref, f"{c.id} 參照含非法字元 {bad!r}: {ref!r}"
        if c.approval.basis == "spec_final":
            assert c.approval.decision_ref.startswith("serialwrap-rust-spec-final.md "), (
                f"{c.id} spec_final decision_ref 格式錯誤: {c.approval.decision_ref!r}"
            )


# ==============================================================================
# Stage 3 N1b-1b：BC ``ab_fields``（design-newwork §3.2；欄位層級（F）的 catalog 列）
#
# 判別條件：main 的封閉鍵檢查現在就會把 ``ab_fields`` 記成未知鍵（位置是 ``changes[i](id)``，不在 ``.ab_fields`` 之下），
# 所以「有問題」不夠；每一列都要斷言問題位置在 ``changes[i](id).ab_fields`` 之下，並配一個合法 ``ab_fields`` 零問題的對照。
# ==============================================================================


def test_catalog_ab_fields_accepted_on_absolute_only() -> None:
    """absolute_only（rust_only）的 BC 帶合法 ``ab_fields``（三種 match、帶與不帶 commands）→ 沒有任何問題。"""
    cat = _load()
    # 基底（不帶 ab_fields）本身必須零問題，否則下面的零問題對照無法歸因於 ab_fields。
    assert cat.validate_behavior_changes_doc(_bc_doc_with_ab_fields(None)) == []
    assert cat.validate_behavior_changes_doc(_bc_doc_with_ab_fields(_valid_ab_fields())) == []


def test_catalog_ab_fields_rejected_on_diff() -> None:
    """F-1：``both``／``diff`` 的 BC 帶 ``ab_fields`` → 問題位置 ``changes[i].ab_fields``，訊息含 ``absolute_only``。"""
    cat = _load()
    assert cat.validate_behavior_changes_doc(_bc_doc_with_ab_fields(None, participation="diff")) == []
    problems = cat.validate_behavior_changes_doc(_bc_doc_with_ab_fields(_valid_ab_fields(), participation="diff"))
    located = [problem for problem in _ab_fields_problems(problems) if "absolute_only" in problem]
    assert located, f"期望 changes[0](BC-01).ab_fields 之下有含 absolute_only 的問題，實際問題清單為: {problems}"
    # 對照：同樣的 ab_fields 掛在 absolute_only 的 BC 上沒有問題。
    assert cat.validate_behavior_changes_doc(_bc_doc_with_ab_fields(_valid_ab_fields())) == []


def _shape_case(name: str, ab_fields: object, needle: str) -> Any:
    return pytest.param(ab_fields, needle, id=name)


def _without(entry: dict[str, Any], key: str) -> dict[str, Any]:
    return {k: v for k, v in entry.items() if k != key}


_AB_BASE = {"cases": ["bc01-case-1"], "match": "any", "path": "sessions.*.state", "reason": _AB_FIELDS_REASON}


@pytest.mark.parametrize(
    ("ab_fields", "needle"),
    [
        _shape_case("missing_cases", [_without(_AB_BASE, "cases")], "cases"),
        _shape_case("empty_cases", [{**_AB_BASE, "cases": []}], "cases"),
        _shape_case("unknown_key", [{**_AB_BASE, "bogus": 1}], "bogus"),
        _shape_case("path_call_prefix", [{**_AB_BASE, "path": "call[0].x"}], "path"),
        _shape_case("path_double_dot", [{**_AB_BASE, "path": "a..b"}], "path"),
        _shape_case("path_double_star", [{**_AB_BASE, "path": "a.**"}], "path"),
        _shape_case("path_hyphen", [{**_AB_BASE, "path": "a.b-c"}], "path"),
        _shape_case("match_drop_elements", [{**_AB_BASE, "match": "drop_elements"}], "match"),
        _shape_case("key_where", [{**_AB_BASE, "where": {"x": 1}}], "where"),
        _shape_case("key_side", [{**_AB_BASE, "side": "b"}], "side"),
        _shape_case("key_element_contract", [{**_AB_BASE, "element_contract": "wal_tx"}], "element_contract"),
        _shape_case("key_adjust", [{**_AB_BASE, "adjust": {"seq": "-1"}}], "adjust"),
    ],
)
def test_catalog_ab_fields_shape(ab_fields: object, needle: str) -> None:
    """F-9：封閉鍵集（cases、commands、match、path、reason）、cases 非空、路徑文法、match 三值；每一列都記問題，
    位置在 ``changes[i].ab_fields`` 之下且點名出問題的鍵；同一個 BC 換成合法內容時沒有任何問題。"""
    cat = _load()
    problems = cat.validate_behavior_changes_doc(_bc_doc_with_ab_fields(ab_fields))
    located = [problem for problem in _ab_fields_problems(problems) if needle in problem]
    assert located, f"期望 changes[0](BC-01).ab_fields 之下有點名 '{needle}' 的問題，實際問題清單為: {problems}"
    # 合法對照：同一個 BC 換成合法的 ab_fields 沒有任何問題。
    assert cat.validate_behavior_changes_doc(_bc_doc_with_ab_fields([copy.deepcopy(_AB_BASE)])) == []


def test_catalog_ab_fields_does_not_relax_case_ids_uniqueness() -> None:
    """``ab_fields[].cases`` 與 ``case_ids`` 彼此獨立：兩個 BC 的 ``case_ids`` 重複照舊記 ``case_ids 全檔重複``；
    兩個 BC 的 ``ab_fields.cases`` 重複則沒有任何問題（一案多 BC 不必放寬 case_ids 的唯一性）。"""
    cat = _load()
    duplicated = yaml.safe_load(GOOD_BC)
    duplicated["changes"][1]["case_ids"] = list(duplicated["changes"][0]["case_ids"])
    problems = cat.validate_behavior_changes_doc(duplicated)
    assert any("case_ids 全檔重複" in problem for problem in problems), problems

    shared = _bc_doc_with_ab_fields(_valid_ab_fields())
    second = copy.deepcopy(shared["changes"][0])
    second["id"] = "BC-02"
    second["case_ids"] = ["bc02-case-1"]
    shared["changes"].insert(1, second)
    assert shared["changes"][0]["ab_fields"][0]["cases"] == second["ab_fields"][0]["cases"]
    assert cat.validate_behavior_changes_doc(shared) == []


@pytest.mark.parametrize("layer", ["static"], ids=["static"])
def test_field_scope_cannot_waive_wal_records(layer: str) -> None:
    """F-13 靜態（C＋D 列的 static 半：runtime 半在 tests/test_stage3_ab_diff.py，同名、同為單一參數）：
    ``any``、``present_only_*`` 的路徑首段是 ``records`` 時 catalog 記問題；位置在 ``changes[i].ab_fields`` 之下。
    對照：``records`` 不在首段（sessions.*.records）或其他路徑（history）是合法的。"""
    cat = _load()
    for match, path in (
        ("any", "records.*.meta"),
        ("any", "records"),
        ("present_only_in_a", "records.*.seq"),
        ("present_only_in_b", "records.*.payload_b64"),
    ):
        scope = {**_AB_BASE, "match": match, "path": path}
        problems = cat.validate_behavior_changes_doc(_bc_doc_with_ab_fields([scope]))
        located = [problem for problem in _ab_fields_problems(problems) if "records" in problem or "WAL" in problem]
        assert located, f"{match} {path}: 期望 changes[0](BC-01).ab_fields 之下有 WAL records 的問題，實際為 {problems}"
    for match, path in (("any", "sessions.*.records"), ("any", "history"), ("present_only_in_b", "recordset.*.meta")):
        scope = {**_AB_BASE, "match": match, "path": path}
        assert cat.validate_behavior_changes_doc(_bc_doc_with_ab_fields([scope])) == [], (match, path)
