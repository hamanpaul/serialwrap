"""契約 T10：WAL 紀錄、META 事件與 state.json 的 schema 測試（TDD red 階段）。

對應 `docs/rust-refactor/plans/01-stage0-contracts.md` Task T10。被測契約檔為
`contracts/wal_record.schema.json`、`contracts/wal_meta_events.schema.json`、
`contracts/state_file.schema.json`；本檔建立時尚不存在，測試應因「契約檔不存在」
或 schema 規則缺失而失敗，不得因模組匯入錯誤而失敗。

約定：
- 模組頂層不匯入 `sw_core`／`jsonschema`，一律於函式內延遲匯入，確保整體 collection 不受影響。
- `tools.contracts` 不在本檔使用（本檔只驗 schema 與 Python 基線輸出）。
- 只有標明 L1 白箱的常數對照測試會匯入 `sw_core`。
- state.json 寫入明確注入 `tmp_path`，不觸碰真實 state 路徑。
"""

from __future__ import annotations

import dataclasses
import json
from pathlib import Path
from typing import Any

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parent.parent
CONTRACTS_DIR = REPO_ROOT / "contracts"
WAL_SCHEMA = "wal_record.schema.json"
META_SCHEMA = "wal_meta_events.schema.json"
STATE_SCHEMA = "state_file.schema.json"
RECREATED_EVENT = "WAL_RECREATED_AFTER_EXTERNAL_UNLINK"

# 04 §1.3 的三行實跑範例。RX／TX 行逐字保留。
# META 行的 meta 改為 credentials_unresolved 的實際格式：原範例 {"event":"x"} 不屬於
# wal_meta_events.schema.json 的封閉 oneOf 列舉，依 plan T10 不可能通過。
# 註：本檔對 plan T10 測試表有兩處刻意偏離（皆因 META schema 為封閉 oneOf，不放寬 schema 亦不設 catch-all）：
# 1. test_wal_inventory_examples_validate：範例第 3 行之 {"event":"x"} 替換為 credentials_unresolved。
# 2. test_wal_records_from_writer_validate：META append 帶有合法的 credentials_unresolved meta（plan 表未給 meta 則產出 {}）。
_WAL_INVENTORY_LINES = (
    '{"cmd_id":null,"com":"COM0","crc32":"a81bc28c","dir":"RX","len":14,"loss_flag":false,'
    '"meta":{},"mono_ts_ns":5798622898976,"payload_b64":"aGVsbG8NChtbMG0Lf/8=","seq":1,'
    '"source":"uart","wall_ts":"2026-10-15T03:06:17.663778+00:00"}',
    '{"cmd_id":"c1","com":"COM0","crc32":"0e048d3e","dir":"TX","len":2,"loss_flag":false,'
    '"meta":{"a":"中","z":1},"mono_ts_ns":5798623076941,"payload_b64":"w6k=","seq":2,'
    '"source":"agent:x","wall_ts":"2026-10-15T03:06:17.663955+00:00"}',
    '{"cmd_id":null,"com":"COM0","crc32":"00000000","dir":"META","len":0,"loss_flag":false,'
    '"meta":{"event":"credentials_unresolved","reason":"key_absent","env_file":""},'
    '"mono_ts_ns":5798623144560,"payload_b64":"","seq":3,"source":"system",'
    '"wall_ts":"2026-10-15T03:06:17.664022+00:00"}',
)

# 04 §2.2 的 state.json 實跑範例；updated_at 的 "..." 換成合法 ISO 字串。
_STATE_INVENTORY_EXAMPLE = (
    '{"aliases":{"custom":{"session_id":"p:COM5","updated_at":"2026-10-15T03:07:39.596535+00:00"},'
    '"lab+1":{"session_id":"p:COM5","updated_at":"2026-10-15T03:07:39.596535+00:00"},'
    '"prpl-template+2":{"session_id":"prpl-template:COM0","updated_at":"2026-10-15T03:07:39.596535+00:00"},'
    '"zz":{"device_by_id":"/dev/serial/by-id/Z","profile":"prpl-template","updated_at":"2026-10-15T03:07:39.596535+00:00"}},'
    '"bindings":{},"profile_detected":{},'
    '"profile_pins":{"/dev/serial/by-id/X":"prpl-template"},'
    '"released":{"prpl-template:COM0":{"by_id":"/dev/serial/by-id/X","reason":"r","released_at":"t","released_by":"cli"}}}'
)


def _load_schema(name: str) -> dict[str, Any]:
    path = CONTRACTS_DIR / name
    assert path.is_file(), f"契約檔不存在：contracts/{name}"
    return json.loads(path.read_text(encoding="utf-8"))


def _resolver_for(name: str) -> Any:
    """預載 WAL 與 META 兩檔，讓 wal_record 的外部 $ref 可解析（jsonschema 4.10.3 無 referencing）。"""
    from jsonschema import RefResolver

    store = {(CONTRACTS_DIR / fn).as_uri(): _load_schema(fn) for fn in (WAL_SCHEMA, META_SCHEMA)}
    return RefResolver(
        base_uri=(CONTRACTS_DIR / name).as_uri(),
        referrer=_load_schema(name),
        store=store,
    )


def _wal_validator() -> Any:
    from jsonschema import Draft202012Validator

    return Draft202012Validator(_load_schema(WAL_SCHEMA), resolver=_resolver_for(WAL_SCHEMA))


def _wal_meta_record(meta: dict[str, Any], *, seq: int = 4, loss_flag: bool = True) -> dict[str, Any]:
    """外層 META 紀錄（arch §3.8：dir=META、source=system、loss_flag=true、payload 為空）。

    com 暫用一般 COM 值；P1 依 arch §3.8 修訂改為 "WAL"。
    """
    return {
        "cmd_id": None,
        "com": "COM0",
        "crc32": "00000000",
        "dir": "META",
        "len": 0,
        "loss_flag": loss_flag,
        "meta": meta,
        "mono_ts_ns": 5798623144560,
        "payload_b64": "",
        "seq": seq,
        "source": "system",
        "wall_ts": "2026-10-15T03:06:17+00:00",
    }


def _find_key_value(node: Any, key: str, value: Any) -> bool:
    if isinstance(node, dict):
        if node.get(key) == value:
            return True
        return any(_find_key_value(v, key, value) for v in node.values())
    if isinstance(node, list):
        return any(_find_key_value(v, key, value) for v in node)
    return False


def _defines_event(node: Any, event: str) -> bool:
    """節點是否以 const 或 enum 「定義」某事件名（資料中的字面值不算定義）。"""
    if isinstance(node, dict):
        if node.get("const") == event:
            return True
        enum = node.get("enum")
        if isinstance(enum, list) and event in enum:
            return True
        return any(_defines_event(v, event) for v in node.values())
    if isinstance(node, list):
        return any(_defines_event(v, event) for v in node)
    return False


def _branch_event(branch: dict[str, Any]) -> Any:
    event_prop = (branch.get("properties") or {}).get("event") or {}
    return event_prop.get("const")


def _range_order_violation(meta: dict[str, Any]) -> str | None:
    """輔助檢查 potentially_lost_seq_range 的 x-constraint「first <= last」。

    JSON Schema 無法比較陣列內兩元素，故由測試驗證；型別與形狀仍由 schema 負責。
    """
    rng = meta.get("potentially_lost_seq_range")
    if not isinstance(rng, list) or len(rng) != 2:
        return None
    first, last = rng
    if isinstance(first, int) and isinstance(last, int) and first > last:
        return f"first({first}) > last({last})"
    return None


def _command_prompt_decision_cross_field_violations(meta: dict[str, Any]) -> list[str]:
    """輔助檢查 command_prompt_decision 的跨欄位座標關係（Draft 2020-12 無法以靜態 schema 表達）。

    JSON Schema 只負責欄位型別、非負與單欄位／列舉條件；跨欄位相等與序關係由產品寫前檢查與本測試保證：
    - rx_from <= rx_through
    - wal_after_seq <= wal_through_seq
    - candidate_start <= candidate_end
    - cut_start is None or cut_start == candidate_start
    - completed 的 decision_mono_ns 早於 quiet_anchor_mono_ns + quiet_required_ns，若且唯若 reasons 含 quiet_starved（BC-30）
    """
    violations: list[str] = []

    def _non_bool_int(key: str) -> int | None:
        value = meta.get(key)
        if isinstance(value, bool) or not isinstance(value, int):
            return None
        return value

    rx_from = _non_bool_int("rx_from")
    rx_through = _non_bool_int("rx_through")
    if rx_from is not None and rx_through is not None and rx_from > rx_through:
        violations.append(f"rx_from({rx_from}) > rx_through({rx_through})")

    wal_after = _non_bool_int("wal_after_seq")
    wal_through = _non_bool_int("wal_through_seq")
    if wal_after is not None and wal_through is not None and wal_after > wal_through:
        violations.append(f"wal_after_seq({wal_after}) > wal_through_seq({wal_through})")

    cand_start = _non_bool_int("candidate_start")
    cand_end = _non_bool_int("candidate_end")
    if cand_start is not None and cand_end is not None and cand_start > cand_end:
        violations.append(f"candidate_start({cand_start}) > candidate_end({cand_end})")

    cut_start = meta.get("cut_start")
    if cut_start is not None and not isinstance(cut_start, bool) and isinstance(cut_start, int):
        if cand_start is not None and cut_start != cand_start:
            violations.append(f"cut_start({cut_start}) != candidate_start({cand_start})")

    if meta.get("decision_kind") == "completed":
        quiet_anchor = _non_bool_int("quiet_anchor_mono_ns")
        quiet_required = _non_bool_int("quiet_required_ns")
        decision_mono = _non_bool_int("decision_mono_ns")
        if all(value is not None for value in (quiet_anchor, quiet_required, decision_mono)):
            due = quiet_anchor + quiet_required
            starved = "quiet_starved" in (meta.get("reasons") or [])
            if starved and decision_mono >= due:
                violations.append(f"quiet_starved 但 decision_mono_ns({decision_mono}) >= 靜置期限({due})")
            if not starved and decision_mono < due:
                violations.append(
                    f"decision_mono_ns({decision_mono}) < quiet_anchor_mono_ns + "
                    f"quiet_required_ns({due})"
                )

    return violations


def _assert_keys_sorted(node: Any, path: str = "$") -> None:
    if isinstance(node, dict):
        keys = list(node.keys())
        assert keys == sorted(keys), f"{path} 的 key 非字母序：{keys}"
        for key, value in node.items():
            _assert_keys_sorted(value, f"{path}.{key}")
    elif isinstance(node, list):
        for index, value in enumerate(node):
            _assert_keys_sorted(value, f"{path}[{index}]")


def _profile(name: str, com: str, alias: str, device_by_id: str) -> Any:
    from sw_core.config import SessionProfile, UartProfile

    return SessionProfile(
        profile_name=name,
        com=com,
        act_no=1,
        alias=alias,
        device_by_id=device_by_id,
        platform="prpl",
        uart=UartProfile(),
    )


# ---------------------------------------------------------------------------
# wal_record.schema.json
# ---------------------------------------------------------------------------


def test_wal_schema_valid_draft2020() -> None:
    from jsonschema import Draft202012Validator

    Draft202012Validator.check_schema(_load_schema(WAL_SCHEMA))


def test_wal_records_from_writer_validate(tmp_path: Path) -> None:
    from sw_core.wal import WalWriter

    wal = WalWriter(wal_dir=str(tmp_path))
    wal.append(com="COM0", direction="RX", source="device", payload=b"hello\r\n")
    wal.append(
        com="COM0",
        direction="TX",
        source="agent:x",
        payload=b"echo hi\r\n",
        cmd_id="c1",
        meta={"a": "中", "z": 1},
    )
    wal.append(
        com="COM0",
        direction="META",
        source="system",
        payload=b"",
        meta={"event": "credentials_unresolved", "reason": "key_absent", "env_file": ""},
    )

    lines = Path(wal.wal_path).read_text(encoding="utf-8").splitlines()
    assert len(lines) == 3
    validator = _wal_validator()
    for line in lines:
        record = json.loads(line)
        validator.validate(record)
        assert list(record.keys()) == sorted(record.keys())


def test_wal_inventory_examples_validate() -> None:
    validator = _wal_validator()
    for line in _WAL_INVENTORY_LINES:
        validator.validate(json.loads(line))


def test_wal_crc32_uppercase_rejected() -> None:
    from jsonschema import ValidationError

    record = json.loads(_WAL_INVENTORY_LINES[0])
    record["crc32"] = record["crc32"].upper()
    with pytest.raises(ValidationError):
        _wal_validator().validate(record)


def test_wal_unknown_key_rejected() -> None:
    from jsonschema import ValidationError

    record = json.loads(_WAL_INVENTORY_LINES[0])
    record["extra"] = 1
    with pytest.raises(ValidationError):
        _wal_validator().validate(record)


def test_wal_rotate_threshold_matches_constant() -> None:
    """L1 白箱：比對 sw_core 的 rotate 門檻常數（原始碼為 64 * 1024 * 1024，無法以 ast.literal_eval 求值）。"""
    from sw_core.constants import DEFAULT_WAL_ROTATE_BYTES

    schema = _load_schema(WAL_SCHEMA)
    assert schema["x-rotate"]["threshold_bytes"] == DEFAULT_WAL_ROTATE_BYTES


# ---------------------------------------------------------------------------
# wal_meta_events.schema.json
# ---------------------------------------------------------------------------


def test_meta_schema_single_source() -> None:
    assert (CONTRACTS_DIR / META_SCHEMA).is_file(), f"契約檔不存在：contracts/{META_SCHEMA}"
    defining = sorted(
        path.name
        for path in CONTRACTS_DIR.rglob("*.json")
        if _defines_event(json.loads(path.read_text(encoding="utf-8")), RECREATED_EVENT)
    )
    assert defining == [META_SCHEMA], f"{RECREATED_EVENT} 應只由 {META_SCHEMA} 定義，實際：{defining}"
    assert _find_key_value(_load_schema(WAL_SCHEMA), "$ref", META_SCHEMA), (
        f"{WAL_SCHEMA} 應以 $ref 指向 {META_SCHEMA}"
    )


def test_wal_recreated_meta_schema_present() -> None:
    meta_schema = _load_schema(META_SCHEMA)
    branches = [b for b in meta_schema.get("oneOf", []) if _branch_event(b) == RECREATED_EVENT]
    assert branches, f"{META_SCHEMA} 缺少 {RECREATED_EVENT} 分支"
    assert branches[0].get("x-behavior-change") == "BC-01"


def test_command_aborted_reason_is_optional_and_closed() -> None:
    """BC-55：`reason` 選填，只接受 `reboot`。"""
    from jsonschema import ValidationError

    validator = _wal_validator()
    base = {"event": "command_aborted_in_flight", "confirmed_tx_bytes": 15, "tx_outcome": "complete"}
    validator.validate(_wal_meta_record(base))
    validator.validate(_wal_meta_record({**base, "reason": "reboot"}))
    with pytest.raises(ValidationError):
        validator.validate(_wal_meta_record({**base, "reason": "other"}))


def test_wal_recreated_range_positive() -> None:
    validator = _wal_validator()
    base = {"event": RECREATED_EVENT, "reason": "external_unlink", "previous_identity": "2049:131073"}
    cases = [
        {**base, "range_known": True, "potentially_lost_seq_range": [3, 9]},
        {**base, "range_known": False, "potentially_lost_seq_range": None},
    ]
    for meta in cases:
        validator.validate(_wal_meta_record(meta))
        assert _range_order_violation(meta) is None


def test_wal_recreated_range_negative() -> None:
    from jsonschema import ValidationError

    validator = _wal_validator()
    base = {"event": RECREATED_EVENT, "reason": "external_unlink", "previous_identity": None}

    schema_only_cases = {
        "range_known=false 卻給區間": {**base, "range_known": False, "potentially_lost_seq_range": [3, 9]},
        "range_known=true 卻給 null": {**base, "range_known": True, "potentially_lost_seq_range": None},
        "range_known=true 元素為字串": {**base, "range_known": True, "potentially_lost_seq_range": ["3", "9"]},
    }
    for label, meta in schema_only_cases.items():
        try:
            validator.validate(_wal_meta_record(meta))
        except ValidationError:
            continue
        pytest.fail(f"schema 應拒絕：{label}")

    # first > last：schema 無法表達，允許 schema 拒絕或輔助檢查 FAIL 二擇一。
    order_meta = {**base, "range_known": True, "potentially_lost_seq_range": [9, 3]}
    try:
        validator.validate(_wal_meta_record(order_meta))
    except ValidationError:
        pass
    else:
        assert _range_order_violation(order_meta) is not None, "[9,3] 應被 first<=last 輔助檢查拒絕"

    # x-constraint 標示必須存在於 META schema 中。
    assert _find_key_value(_load_schema(META_SCHEMA), "x-constraint", "first <= last"), (
        'potentially_lost_seq_range 應以 x-constraint: "first <= last" 標示'
    )


def test_wal_command_completion_validates() -> None:
    validator = _wal_validator()
    record = {
        "cmd_id": "c_test_01",
        "com": "COM0",
        "crc32": "00000000",
        "dir": "META",
        "len": 0,
        "loss_flag": False,
        "meta": {
            "event": "command_completion",
            "completion_regex": "ready>",
        },
        "mono_ts_ns": 5798623144560,
        "payload_b64": "",
        "seq": 4,
        "source": "system",
        "wall_ts": "2026-10-15T03:06:17.664022+00:00",
    }
    validator.validate(record)


def test_wal_command_completion_invalid_rejected() -> None:
    from jsonschema import ValidationError

    validator = _wal_validator()
    base = {
        "cmd_id": "c_test_01",
        "com": "COM0",
        "crc32": "00000000",
        "dir": "META",
        "len": 0,
        "loss_flag": False,
        "mono_ts_ns": 5798623144560,
        "payload_b64": "",
        "seq": 4,
        "source": "system",
        "wall_ts": "2026-10-15T03:06:17+00:00",
    }
    invalid_metas = [
        {"event": "command_completion"},  # 缺少 completion_regex
        {"event": "command_completion", "completion_regex": ""},  # minLength: 1
        {"event": "command_completion", "completion_regex": 123},  # 非 string
        {"event": "command_completion", "completion_regex": "ready>", "extra": 1},  # additionalProperties: false
    ]
    for meta in invalid_metas:
        with pytest.raises(ValidationError):
            validator.validate({**base, "meta": meta})


def _sample_command_prompt_decision(**overrides: Any) -> dict[str, Any]:
    meta: dict[str, Any] = {
        "event": "command_prompt_decision",
        "version": 1,
        "method": "regex_tail",
        "heuristic": True,
        "boundary_proven": False,
        "reasons": ["symbol_suffix"],
        "epoch": 1,
        "prompt_revision": 2,
        "snapshot_revision": 3,
        "rx_from": 100,
        "rx_through": 150,
        "wal_after_seq": 20,
        "wal_through_seq": 23,
        "candidate_start": 30,
        "candidate_end": 50,
        "cut_start": None,
        "partial": True,
    }
    meta.update(overrides)
    return meta


def test_wal_command_prompt_decision_validates() -> None:
    validator = _wal_validator()
    meta_schema = _load_schema(META_SCHEMA)
    assert meta_schema.get("x-catalog-revision", 0) >= 11

    base = {
        "cmd_id": "c_h2_01",
        "com": "COM0",
        "crc32": "00000000",
        "dir": "META",
        "len": 0,
        "loss_flag": False,
        "mono_ts_ns": 5798623144560,
        "payload_b64": "",
        "seq": 24,
        "source": "system",
        "wall_ts": "2026-10-15T03:06:17+00:00",
    }
    valid_metas = [
        _sample_command_prompt_decision(),  # regex_tail + symbol_suffix + cut_start=null
        _sample_command_prompt_decision(
            method="regex_tail",
            heuristic=True,
            boundary_proven=False,
            reasons=["prompt_changed"],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="regex_tail",
            heuristic=True,
            boundary_proven=False,
            reasons=["regex_only", "tx_boundary_echo_assumed"],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="regex_tail",
            heuristic=True,
            boundary_proven=False,
            reasons=["symbol_suffix", "tx_boundary_echo_assumed"],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="regex_tail",
            heuristic=True,
            boundary_proven=False,
            reasons=["regex_only", "unknown_origin", "rx_trimmed"],
            cut_start=30,
            partial=True,
        ),
        _sample_command_prompt_decision(
            method="regex_tail",
            heuristic=True,
            boundary_proven=False,
            reasons=["inline_match"],
            cut_start=None,
            partial=True,
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=[],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=False,
            reasons=["unknown_origin"],
            cut_start=30,
            partial=True,
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=True,
            boundary_proven=False,
            reasons=["tx_boundary_echo_assumed"],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="mutual_echo",
            heuristic=False,
            boundary_proven=True,
            reasons=[],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=True,
            boundary_proven=True,
            reasons=["quiet_settled", "middle_prompt", "post_prompt_lines"],
            partial=True,
            observation_mode="line_quiet",
            quiet_required_ns=55_555_555,
            quiet_anchor_mono_ns=100_000_000,
            decision_mono_ns=155_555_555,
            rx_activity_generation=4,
            candidate_position="middle",
            decision_kind="completed",
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=["quiet_not_reached"],
            partial=True,
            observation_mode="line_quiet",
            quiet_required_ns=55_555_555,
            quiet_anchor_mono_ns=100_000_000,
            decision_mono_ns=150_000_000,
            rx_activity_generation=3,
            candidate_position="tail",
            decision_kind="deadline",
        ),
        # BC-30（issue 363）：以飢餓上限採用，decision 早於 anchor＋Q（100＋55＝155）。
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=True,
            boundary_proven=True,
            reasons=["quiet_starved", "middle_prompt", "post_prompt_lines"],
            partial=True,
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=154,
            rx_activity_generation=5,
            candidate_position="middle",
            decision_kind="completed",
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=["quiet_starved"],
            partial=True,
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=154,
            rx_activity_generation=5,
            candidate_position="tail",
            decision_kind="completed",
        ),
    ]
    for meta in valid_metas:
        validator.validate({**base, "meta": meta})
        assert _command_prompt_decision_cross_field_violations(meta) == []


def test_wal_command_prompt_decision_invalid_rejected() -> None:
    from jsonschema import ValidationError

    validator = _wal_validator()
    base = {
        "cmd_id": "c_h2_02",
        "com": "COM0",
        "crc32": "00000000",
        "dir": "META",
        "len": 0,
        "loss_flag": False,
        "mono_ts_ns": 5798623144560,
        "payload_b64": "",
        "seq": 25,
        "source": "system",
        "wall_ts": "2026-10-15T03:06:17+00:00",
    }
    # 確認基準正例有效，避免因分支尚未定義造成假綠。
    validator.validate({**base, "meta": _sample_command_prompt_decision()})

    invalid_metas: list[dict[str, Any]] = [
        # 缺少必填欄位
        {k: v for k, v in _sample_command_prompt_decision().items() if k != "version"},
        {k: v for k, v in _sample_command_prompt_decision().items() if k != "cut_start"},
        {k: v for k, v in _sample_command_prompt_decision().items() if k != "wal_through_seq"},
        # 禁止夾帶 prompt／stdout／命令／秘密等額外欄位
        _sample_command_prompt_decision(prompt="root@t:/# "),
        _sample_command_prompt_decision(stdout="hi"),
        _sample_command_prompt_decision(command="cd /new"),
        _sample_command_prompt_decision(secret="S3CR3T"),
        # 版本與 method 違規
        _sample_command_prompt_decision(version=2),
        _sample_command_prompt_decision(method="guess"),
        # heuristic 與 method 矛盾
        _sample_command_prompt_decision(method="regex_tail", heuristic=False),
        _sample_command_prompt_decision(method="exact_literal", heuristic=True, boundary_proven=False),
        _sample_command_prompt_decision(method="mutual_echo", heuristic=True, boundary_proven=False),
        # tx_boundary_echo_assumed 必須搭配 heuristic=true、boundary_proven=false，且不得與 mutual_echo 或 unknown_origin 並存
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=False,
            reasons=["tx_boundary_echo_assumed"],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=True,
            boundary_proven=True,
            reasons=["tx_boundary_echo_assumed"],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="mutual_echo",
            heuristic=False,
            boundary_proven=False,
            reasons=["tx_boundary_echo_assumed"],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="mutual_echo",
            heuristic=True,
            boundary_proven=False,
            reasons=["tx_boundary_echo_assumed"],
            cut_start=30,
            partial=False,
        ),
        _sample_command_prompt_decision(
            method="regex_tail",
            heuristic=True,
            boundary_proven=False,
            reasons=["regex_only", "unknown_origin", "tx_boundary_echo_assumed"],
            cut_start=30,
            partial=False,
        ),
        # line 觀測欄位必須完整成套出現。
        _sample_command_prompt_decision(observation_mode="line_quiet"),
        _sample_command_prompt_decision(
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=155,
            rx_activity_generation=1,
            candidate_position="middle",
            decision_kind="completed",
        ),
        # middle 與 completed／deadline 必須與原因一致。
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=["quiet_settled", "middle_prompt", "post_prompt_lines"],
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=155,
            rx_activity_generation=1,
            candidate_position="middle",
            decision_kind="completed",
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=True,
            boundary_proven=True,
            reasons=["middle_prompt", "post_prompt_lines"],
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=99,
            rx_activity_generation=1,
            candidate_position="middle",
            decision_kind="deadline",
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=["quiet_not_reached"],
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=99,
            rx_activity_generation=1,
            candidate_position="middle",
            decision_kind="deadline",
        ),
        # quiet_starved（BC-30）：不得與 quiet_settled／quiet_not_reached 並存、只用於 completed、須帶完整觀測欄位。
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=True,
            boundary_proven=True,
            reasons=["quiet_settled", "quiet_starved", "middle_prompt", "post_prompt_lines"],
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=154,
            rx_activity_generation=5,
            candidate_position="middle",
            decision_kind="completed",
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=["quiet_not_reached", "quiet_starved"],
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=154,
            rx_activity_generation=5,
            candidate_position="tail",
            decision_kind="deadline",
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=["quiet_starved"],
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=154,
            rx_activity_generation=5,
            candidate_position="tail",
            decision_kind="deadline",
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=["quiet_starved"],
        ),
        # boundary_proven 與 heuristic / reasons 矛盾
        _sample_command_prompt_decision(method="regex_tail", heuristic=True, boundary_proven=True),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=["unknown_origin"],
            cut_start=30,
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=False,
            reasons=[],
            cut_start=30,
            partial=False,
        ),
        # heuristic=true 不得無理由
        _sample_command_prompt_decision(
            method="regex_tail",
            heuristic=True,
            boundary_proven=False,
            reasons=[],
        ),
        # 非法或重複 reason
        _sample_command_prompt_decision(reasons=["unknown_reason"]),
        _sample_command_prompt_decision(reasons=["symbol_suffix", "symbol_suffix"]),
        # 非法座標／負數／型別
        _sample_command_prompt_decision(epoch=-1),
        _sample_command_prompt_decision(rx_from=-1),
        _sample_command_prompt_decision(wal_after_seq=-1),
        _sample_command_prompt_decision(cut_start=-1),
        _sample_command_prompt_decision(cut_start="30"),
        _sample_command_prompt_decision(cut_start=True),
    ]
    for meta in invalid_metas:
        with pytest.raises(ValidationError):
            validator.validate({**base, "meta": meta})


def test_wal_command_prompt_decision_cross_field_invariants() -> None:
    """驗證 schema x-constraint 標註與可執行跨欄位不變式檢查（含正例與反例）。"""
    validator = _wal_validator()
    meta_schema = _load_schema(META_SCHEMA)
    branch = next(
        b for b in meta_schema.get("oneOf", []) if _branch_event(b) == "command_prompt_decision"
    )
    props = branch["properties"]
    assert props["rx_through"].get("x-constraint") == "rx_from <= rx_through"
    assert props["wal_through_seq"].get("x-constraint") == "wal_after_seq <= wal_through_seq"
    assert props["candidate_end"].get("x-constraint") == "candidate_start <= candidate_end"
    assert props["cut_start"].get("x-constraint") == "cut_start == null || cut_start == candidate_start"
    assert (
        props["decision_mono_ns"].get("x-constraint")
        == "decision_kind == completed implies (reasons contains quiet_starved) == "
        "(decision_mono_ns < quiet_anchor_mono_ns + quiet_required_ns)"
    )

    base = {
        "cmd_id": "c_h2_cross",
        "com": "COM0",
        "crc32": "00000000",
        "dir": "META",
        "len": 0,
        "loss_flag": False,
        "mono_ts_ns": 5798623144560,
        "payload_b64": "",
        "seq": 26,
        "source": "system",
        "wall_ts": "2026-10-15T03:06:17+00:00",
    }

    # 正例：同時通過 Draft 2020-12 schema 與跨欄位關係檢查
    positive_samples = [
        _sample_command_prompt_decision(candidate_start=30, candidate_end=50, cut_start=30, partial=False),
        _sample_command_prompt_decision(candidate_start=30, candidate_end=50, cut_start=None, partial=True),
        _sample_command_prompt_decision(
            rx_from=100,
            rx_through=100,
            wal_after_seq=20,
            wal_through_seq=20,
            candidate_start=0,
            candidate_end=0,
            cut_start=0,
            partial=False,
        ),
        _sample_command_prompt_decision(
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=155,
            rx_activity_generation=4,
            candidate_position="tail",
            decision_kind="completed",
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=True,
            boundary_proven=True,
            reasons=["quiet_starved", "middle_prompt", "post_prompt_lines"],
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=154,
            rx_activity_generation=4,
            candidate_position="middle",
            decision_kind="completed",
        ),
        _sample_command_prompt_decision(
            method="exact_literal",
            heuristic=False,
            boundary_proven=True,
            reasons=["quiet_starved"],
            observation_mode="line_quiet",
            quiet_required_ns=55,
            quiet_anchor_mono_ns=100,
            decision_mono_ns=154,
            rx_activity_generation=4,
            candidate_position="tail",
            decision_kind="completed",
        ),
    ]
    for meta in positive_samples:
        validator.validate({**base, "meta": meta})
        assert _command_prompt_decision_cross_field_violations(meta) == []

    # 反例：JSON Schema（Draft 2020-12）只驗型別與非負因此放行，必須由跨欄位檢查攔截
    negative_cases = [
        (
            "cut_start != candidate_start（+1）",
            _sample_command_prompt_decision(candidate_start=30, candidate_end=50, cut_start=31),
            "cut_start(31) != candidate_start(30)",
        ),
        (
            "cut_start != candidate_start（-1）",
            _sample_command_prompt_decision(candidate_start=30, candidate_end=50, cut_start=29),
            "cut_start(29) != candidate_start(30)",
        ),
        (
            "candidate_start > candidate_end",
            _sample_command_prompt_decision(candidate_start=51, candidate_end=50, cut_start=51),
            "candidate_start(51) > candidate_end(50)",
        ),
        (
            "rx_from > rx_through",
            _sample_command_prompt_decision(rx_from=151, rx_through=150, cut_start=30),
            "rx_from(151) > rx_through(150)",
        ),
        (
            "wal_after_seq > wal_through_seq",
            _sample_command_prompt_decision(wal_after_seq=24, wal_through_seq=23, cut_start=30),
            "wal_after_seq(24) > wal_through_seq(23)",
        ),
        (
            "completed 未滿 Q",
            _sample_command_prompt_decision(
                observation_mode="line_quiet",
                quiet_required_ns=55,
                quiet_anchor_mono_ns=100,
                decision_mono_ns=154,
                rx_activity_generation=4,
                candidate_position="tail",
                decision_kind="completed",
            ),
            "decision_mono_ns(154) < quiet_anchor_mono_ns + quiet_required_ns(155)",
        ),
        (
            "quiet_starved 但已滿 Q",
            _sample_command_prompt_decision(
                method="exact_literal",
                heuristic=False,
                boundary_proven=True,
                reasons=["quiet_starved"],
                observation_mode="line_quiet",
                quiet_required_ns=55,
                quiet_anchor_mono_ns=100,
                decision_mono_ns=155,
                rx_activity_generation=4,
                candidate_position="tail",
                decision_kind="completed",
            ),
            "quiet_starved 但 decision_mono_ns(155) >= 靜置期限(155)",
        ),
    ]
    for label, meta, expected_err in negative_cases:
        # 確認 Draft 2020-12 schema 本身確實不報錯，證明跨欄位防線不可缺
        validator.validate({**base, "meta": meta})
        violations = _command_prompt_decision_cross_field_violations(meta)
        assert expected_err in violations, f"{label}: 預期違規 {expected_err!r}，實際 {violations!r}"


def test_wal_unknown_meta_event_rejected() -> None:
    from jsonschema import ValidationError

    validator = _wal_validator()
    base = {
        "cmd_id": None,
        "com": "COM0",
        "crc32": "00000000",
        "dir": "META",
        "len": 0,
        "loss_flag": False,
        "mono_ts_ns": 5798623144560,
        "payload_b64": "",
        "seq": 4,
        "source": "system",
        "wall_ts": "2026-10-15T03:06:17+00:00",
    }
    for meta in [{"event": "x"}, {"event": "unknown_event"}, {}]:
        with pytest.raises(ValidationError):
            validator.validate({**base, "meta": meta})


def test_wal_meta_events_drift_guard() -> None:
    """AST 防漂移防線：掃描 sw_core/*.py 中所有的 direction="META" append，
    斷言其字面 event 皆定義於 contracts/wal_meta_events.schema.json 的 oneOf 中。
    """
    import ast

    meta_schema = _load_schema(META_SCHEMA)
    defined_events = {
        _branch_event(b)
        for b in meta_schema.get("oneOf", [])
        if _branch_event(b) is not None
    }

    sw_core_dir = REPO_ROOT / "sw_core"
    found_events: set[str] = set()

    for py_file in sw_core_dir.glob("*.py"):
        tree = ast.parse(py_file.read_text(encoding="utf-8"), filename=str(py_file))
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            has_meta_dir = any(
                kw.arg == "direction" and isinstance(kw.value, ast.Constant) and kw.value.value == "META"
                for kw in node.keywords
            )
            if not has_meta_dir:
                continue
            meta_kw = next((kw for kw in node.keywords if kw.arg == "meta"), None)
            if meta_kw and isinstance(meta_kw.value, ast.Dict):
                for k, v in zip(meta_kw.value.keys, meta_kw.value.values):
                    if isinstance(k, ast.Constant) and k.value == "event" and isinstance(v, ast.Constant):
                        found_events.add(v.value)

    assert found_events, "應至少掃描到 sw_core 中的 baseline META 事件"
    unregistered = found_events - defined_events
    assert not unregistered, f"sw_core 中發現未於 {META_SCHEMA} 登錄的 META 事件：{unregistered}"


# ---------------------------------------------------------------------------
# state_file.schema.json
# ---------------------------------------------------------------------------


def test_state_schema_valid_draft2020() -> None:
    from jsonschema import Draft202012Validator

    Draft202012Validator.check_schema(_load_schema(STATE_SCHEMA))


def test_state_from_manager_validates(tmp_path: Path) -> None:
    from jsonschema import Draft202012Validator

    from sw_core.config import ProfileTemplate
    from sw_core.session_manager import SessionManager
    from sw_core.wal import WalWriter

    profiles = [
        _profile("p", "COM0", "lab+1", "/dev/serial/by-id/orig"),
        _profile("p", "COM1", "lab+2", "/dev/serial/by-id/other"),
    ]
    state_path = tmp_path / "state.json"
    mgr = SessionManager(
        profiles,
        WalWriter(wal_dir=str(tmp_path / "wal")),
        templates=[ProfileTemplate(profile_name="prpl-template")],
        on_ready=lambda _s: None,
        on_detached=lambda _s: None,
        state_path=str(state_path),
    )

    # 設定步驟本身必須成功，否則後續 schema 斷言會在空資料上通過而失去意義。
    assert mgr.assign_alias("/dev/serial/by-id/zz", "zz", "prpl-template")["ok"] is True
    assert mgr.pin_session("/dev/serial/by-id/pinned", "prpl-template")["ok"] is True

    # __init__ 會略過 device_by_id 為空的 YAML target，因此於建構後以執行期替換產生 by_id 為 None 的 session。
    session = mgr.get_session("COM1")
    assert session is not None
    session.profile = dataclasses.replace(session.profile, device_by_id=None)
    assert mgr.release_device("COM1", source="agent:flash", reason={"why": "flash"})["ok"] is True
    mgr._save_state()

    raw = state_path.read_text(encoding="utf-8")
    assert raw.endswith("\n")
    doc = json.loads(raw)
    Draft202012Validator(_load_schema(STATE_SCHEMA)).validate(doc)
    _assert_keys_sorted(doc)
    assert doc["released"]["p:COM1"]["by_id"] is None
    assert isinstance(doc["released"]["p:COM1"]["reason"], dict)


def test_state_inventory_example_validates() -> None:
    from jsonschema import Draft202012Validator

    Draft202012Validator(_load_schema(STATE_SCHEMA)).validate(json.loads(_STATE_INVENTORY_EXAMPLE))


def test_state_extra_top_key_rejected() -> None:
    from jsonschema import Draft202012Validator, ValidationError

    doc = json.loads(_STATE_INVENTORY_EXAMPLE)
    doc["version"] = 1
    with pytest.raises(ValidationError):
        Draft202012Validator(_load_schema(STATE_SCHEMA)).validate(doc)


def test_state_session_alias_row_source_bc18() -> None:
    """BC-18（2026-12-02 擁有者決定）：session alias 列可帶選填 `source`，值以 Rust 實作寫出者為準
    （`crates/sw-core/src/alias_registry.rs` 的 automatic／session／yaml）；未知值與其他額外欄位仍拒絕。"""
    from jsonschema import Draft202012Validator, ValidationError

    validator = Draft202012Validator(_load_schema(STATE_SCHEMA))
    for source in ("automatic", "session", "yaml"):
        doc = json.loads(_STATE_INVENTORY_EXAMPLE)
        doc["aliases"]["lab+1"]["source"] = source
        validator.validate(doc)
    for bad in ("unknown", 1, None):
        doc = json.loads(_STATE_INVENTORY_EXAMPLE)
        doc["aliases"]["lab+1"]["source"] = bad
        with pytest.raises(ValidationError):
            validator.validate(doc)
    doc = json.loads(_STATE_INVENTORY_EXAMPLE)
    doc["aliases"]["lab+1"]["extra"] = "x"
    with pytest.raises(ValidationError):
        validator.validate(doc)
