"""Stage 3 T16-a1：release manifest schema 的 Python daemon 退役形狀（T-09）。

依 design-5b3-t16a §4 T16A-4、§5.3 T-09 與 plan Task 16（`test_schema_stage3_requires_marker` 等三列）：

- 新增頂層 ``retirement``：object、``additionalProperties: false``，只有 ``python_daemon``（const ``"removed"``）；
- ``stage == "3"``：必須帶 ``retirement``，daemon ``implementation`` 為 ``"rust"``，不得有
  ``components.python_cli_delegate``，daemon 不得有 ``entry``／``runtime``／``package``；
- 其他 stage：``python_cli_delegate`` 維持必填（T-10 另驗）；
- 有 ``retirement`` 時 ``stage`` 必須是 ``"3"``。

T16-a2 另在本檔新增（design-5b3-t16a §5.3 的 T-01、T-02、T-19）：``tools.stage3.retirement`` 的
``bundle_plan`` 規則表、``python3 -m tools.stage3 retirement bundle-plan`` 的錯誤處理，以及預發佈
context 工具（``retirement pre-rc-context``）。這幾列都在行程內呼叫 ``tools.stage3.__main__.main``，
不啟動子行程、不碰 cargo；新模組一律在測試函式內才匯入，使實作前每列各自失敗、不致整檔收集失敗。

本檔只驗 schema 契約與上述純函式／命令列，不執行任何 CLI／daemon。
"""

from __future__ import annotations

import copy
import hashlib
import importlib
import json
import re
from pathlib import Path
from typing import Any

import jsonschema
import pytest

import stage3_fakes as fakes

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
SCHEMA_PATH = REPO_ROOT / "contracts" / "release_manifest.schema.json"


def _schema() -> dict[str, Any]:
    return json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))


def _validator() -> jsonschema.Draft202012Validator:
    schema = _schema()
    jsonschema.Draft202012Validator.check_schema(schema)
    return jsonschema.Draft202012Validator(schema)


def _errors(doc: dict[str, Any]) -> list[str]:
    return sorted(error.message for error in _validator().iter_errors(doc))


def _manifest(tmp_path: Path, name: str, **kwargs: Any) -> dict[str, Any]:
    bundle = fakes.make_bundle(tmp_path / name, **kwargs)
    return json.loads((bundle / "release-manifest.json").read_text(encoding="utf-8"))


def test_schema_stage3_requires_marker(tmp_path):
    # 正向：Stage 3 退役形狀（帶標記、只有 Rust launcher、沒有 delegate）必須通過 schema。
    retired = _manifest(tmp_path, "retired", stage="3", retirement_marker=True)
    assert retired["retirement"] == {"python_daemon": "removed"}
    assert "python_cli_delegate" not in retired["components"]
    assert _errors(retired) == [], "Stage 3 退役 manifest 必須通過 release manifest schema"

    # Stage 3 卻沒有退役標記 → 拒收（plan：retirement_marker=False → ValidationError）。
    unmarked = _manifest(tmp_path, "unmarked", stage="3", retirement_marker=False)
    assert "retirement" not in unmarked
    assert _errors(unmarked) != [], "Stage 3 缺退役標記時 schema 必須拒收"
    # 只拿掉標記、其餘維持退役形狀，同樣拒收：不能靠「沒有 delegate」推定已退役。
    stripped = copy.deepcopy(retired)
    del stripped["retirement"]
    assert _errors(stripped) != [], "Stage 3 退役形狀缺標記時 schema 必須拒收"

    # 帶標記但 stage 不是 "3" → 拒收（plan：stage="2.4", retirement_marker=True → ValidationError）。
    wrong_stage = _manifest(tmp_path, "wrong-stage", stage="2.4", retirement_marker=True)
    assert wrong_stage["retirement"] == {"python_daemon": "removed"}
    assert _errors(wrong_stage) != [], "非 Stage 3 manifest 帶退役標記時 schema 必須拒收"
    # 未退役的 2.4 形狀（含 delegate、runtime）只要加上標記，同樣拒收。
    unretired = _manifest(tmp_path, "unretired", stage="2.4", retirement_marker=False)
    assert _errors(unretired) == [], "未退役 2.4 manifest 為合法對照"
    marked = copy.deepcopy(unretired)
    marked["retirement"] = {"python_daemon": "removed"}
    assert _errors(marked) != [], "有退役標記時 stage 必須是 \"3\""


def test_schema_marker_forbids_python_delegate(tmp_path):
    retired = _manifest(tmp_path, "retired", stage="3", retirement_marker=True)
    assert _errors(retired) == [], "正向對照：退役 manifest 必須合法"
    unretired = _manifest(tmp_path, "unretired", stage="2.4", retirement_marker=False)

    # 帶標記的 manifest 加 python_cli_delegate → 拒收（plan）。
    with_delegate = copy.deepcopy(retired)
    with_delegate["components"]["python_cli_delegate"] = copy.deepcopy(
        unretired["components"]["python_cli_delegate"]
    )
    assert _errors(with_delegate) != [], "退役 manifest 不得帶 python_cli_delegate"

    # Stage 3 的 daemon implementation 必須是 rust（T16A-4）。
    python_daemon = copy.deepcopy(retired)
    python_daemon["components"]["daemon"]["implementation"] = "python"
    assert _errors(python_daemon) != [], "退役 manifest 的 daemon implementation 必須是 rust"

    # Stage 3 的 daemon 不得有 entry／runtime／package（T16A-4）。
    for key in ("entry", "runtime", "package"):
        injected = copy.deepcopy(retired)
        injected["components"]["daemon"][key] = copy.deepcopy(unretired["components"]["daemon"][key])
        assert _errors(injected) != [], f"退役 manifest 的 daemon 不得有 {key}"


def test_manifest_has_no_approval_fields(tmp_path):
    # 結構：retirement 只允許 python_daemon 一鍵，值固定為 "removed"，不得夾帶核准欄位。
    schema = _schema()
    retirement = schema["properties"].get("retirement")
    assert isinstance(retirement, dict), "schema 必須定義頂層 retirement"
    assert retirement.get("type") == "object"
    assert retirement.get("additionalProperties") is False
    assert set(retirement.get("properties", {})) == {"python_daemon"}
    assert retirement["properties"]["python_daemon"].get("const") == "removed"

    # 語意：多一鍵、少一鍵或值不是 "removed" 都拒收。
    retired = _manifest(tmp_path, "retired", stage="3", retirement_marker=True)
    assert _errors(retired) == [], "正向對照：退役 manifest 必須合法"
    for bad in (
        {},
        {"python_daemon": "removed", "approved_by": "owner"},
        {"python_daemon": "removed", "approved": True},
        {"python_daemon": "kept"},
    ):
        doc = copy.deepcopy(retired)
        doc["retirement"] = bad
        assert _errors(doc) != [], f"retirement={bad!r} 必須被 schema 拒收"


# ---------------------------------------------------------------------------
# T16-a2：bundle_plan 規則表（T-01）、bundle-plan 命令列錯誤（T-02）、預發佈 context 工具（T-19）
# ---------------------------------------------------------------------------

RETIREMENT_METADATA = REPO_ROOT / "packaging" / "python_daemon_retirement.json"
REQUIRED_CASES_LOCK = REPO_ROOT / "tests" / "acceptance" / "stage3_required_cases.lock.json"
EVIDENCE_INDEX = REPO_ROOT / "docs" / "rust-refactor" / "evidence" / "index.json"

# 規則表（plan Task 16，`bundle_plan` 規則）的「1A～2.4」列用 manifest 的 stage 名稱；mkbundle 的旗標值
# `1`、`2` 對應這一列（T16A-1），所以兩個旗標值與六個 manifest 名稱都要逐一列入。
LEGACY_STAGES = ("1", "2", "1A", "1B", "2.1", "2.2", "2.3", "2.4")
HARNESS_INCONSISTENT = "HARNESS_RETIREMENT_INCONSISTENT"


def _legacy_plan(stage: str, *, publishable: bool) -> dict[str, Any]:
    """「1A～2.4」列在 retired false（任意 dev）與 retired true＋dev 時的結果；兩者形狀相同。"""
    return {
        "stage": stage,
        "retirement_applies": False,
        "publishable": publishable,
        "candidate": False,
        "manifest_retirement": None,
    }


def _stage3_plan(*, publishable: bool, candidate: bool) -> dict[str, Any]:
    return {
        "stage": "3",
        "retirement_applies": True,
        "publishable": publishable,
        "candidate": candidate,
        "include_python_runtime": False,
        "include_python_cli_delegate": False,
        "daemon_implementation": "rust",
        "manifest_retirement": {"python_daemon": "removed"},
    }


def _plan_rows() -> list[Any]:
    rows: list[Any] = []
    for stage in LEGACY_STAGES:
        # retired false：publishable 為 `not dev`；candidate 恆為 false。
        rows.append(pytest.param(stage, False, False, _legacy_plan(stage, publishable=True), id=f"{stage}-unretired-release"))
        rows.append(pytest.param(stage, False, True, _legacy_plan(stage, publishable=False), id=f"{stage}-unretired-dev"))
        # retired true：非 dev 不得再發佈非 Stage 3 的正式 bundle；dev 只供測試。
        rows.append(pytest.param(stage, True, False, HARNESS_INCONSISTENT, id=f"{stage}-retired-release"))
        rows.append(pytest.param(stage, True, True, _legacy_plan(stage, publishable=False), id=f"{stage}-retired-dev"))
    # Stage 3：核准前（retired false）可建置候選但不可正式 promote；核准後 release 才 publishable。
    rows.append(pytest.param("3", False, False, _stage3_plan(publishable=False, candidate=True), id="3-unretired-release"))
    rows.append(pytest.param("3", False, True, _stage3_plan(publishable=False, candidate=True), id="3-unretired-dev"))
    rows.append(pytest.param("3", True, False, _stage3_plan(publishable=True, candidate=False), id="3-retired-release"))
    rows.append(pytest.param("3", True, True, _stage3_plan(publishable=False, candidate=False), id="3-retired-dev"))
    return rows


def _compact(doc: Any) -> str:
    return json.dumps(doc, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def _stage3_cli():
    return importlib.import_module("tools.stage3.__main__")


@pytest.mark.parametrize(("stage", "retired", "dev", "expected"), _plan_rows())
def test_bundle_plan_table(stage, retired, dev, expected, tmp_path, capsys):
    """T-01：逐列驗證 plan 的 bundle_plan 規則表；函式回傳與 `retirement bundle-plan` 輸出都與規則表逐鍵相等。"""
    retirement = importlib.import_module("tools.stage3.retirement")
    reason_codes = importlib.import_module("tools.stage3.reason_codes")

    # 規則表只讀 `retired`；其餘欄位沿用 repo 預設 metadata，證明 bundle_plan 不依賴核准欄位。
    metadata = json.loads(RETIREMENT_METADATA.read_text(encoding="utf-8"))
    metadata["retired"] = retired
    metadata_path = tmp_path / "retirement.json"
    metadata_path.write_text(json.dumps(metadata, sort_keys=True), encoding="utf-8")

    argv = ["retirement", "bundle-plan", "--stage", stage, "--metadata", str(metadata_path)]
    if dev:
        argv.append("--dev")

    if expected == HARNESS_INCONSISTENT:
        # 「1A～2.4、retired true、非 dev」：退役後不得再發佈非 Stage 3 的正式 bundle（plan 規則表）。
        with pytest.raises(reason_codes.HarnessError) as excinfo:
            retirement.bundle_plan(stage, metadata, dev=dev)
        assert excinfo.value.code == HARNESS_INCONSISTENT
        assert _stage3_cli().main(argv) == 2, "命令列遇到 HARNESS_RETIREMENT_INCONSISTENT 必須 exit 2"
        captured = capsys.readouterr()
        assert HARNESS_INCONSISTENT in captured.out + captured.err
        return

    assert retirement.bundle_plan(stage, metadata, dev=dev) == expected
    assert _stage3_cli().main(argv) == 0
    out = capsys.readouterr().out
    assert out.strip() == _compact(expected), "bundle-plan 必須輸出緊湊、鍵排序、非 ASCII 跳脫的 JSON"


@pytest.mark.parametrize("kind", ["unreadable", "not_object", "retired_not_bool"])
def test_bundle_plan_cli_errors(kind, tmp_path, capsys):
    """T-02：壞的 metadata → exit 2；stderr 只含受控文字，不含例外字串或絕對路徑。"""
    secret_dir = tmp_path / "private-metadata-dir-7f3a"
    secret_dir.mkdir()
    metadata_path = secret_dir / "retirement.json"
    if kind == "unreadable":
        # 以目錄充當 metadata：讀檔必失敗，且不受執行身分（root 可無視 chmod）影響。
        metadata_path.mkdir()
    elif kind == "not_object":
        metadata_path.write_text("[1, 2, 3]\n", encoding="utf-8")
    else:
        # 字串 "true" 不是 bool；不得被當成 truthy 的 retired。
        metadata_path.write_text(json.dumps({"retired": "true", "schema_version": 2}), encoding="utf-8")

    rc = _stage3_cli().main(["retirement", "bundle-plan", "--stage", "3", "--metadata", str(metadata_path)])
    captured = capsys.readouterr()

    assert rc == 2, f"{kind}：metadata 不可用必須 exit 2（實際 {rc}）"
    assert captured.err.strip(), f"{kind}：stderr 必須有受控的錯誤文字"
    for leaked in (str(tmp_path), "private-metadata-dir-7f3a", str(REPO_ROOT)):
        assert leaked not in captured.err, f"{kind}：stderr 不得含絕對路徑 {leaked!r}：{captured.err!r}"
    # 任何以 `/` 開頭的路徑片段（前面不是文字字元，所以相對路徑 `packaging/x.json` 不算）。
    assert re.search(r"(?<![\w.])/[\w.-]+/", captured.err) is None, f"{kind}：stderr 不得含絕對路徑：{captured.err!r}"
    for fragment in ("Traceback", "Errno", "Decode", "NotADirectory", "IsADirectory", "FileNotFound"):
        assert fragment not in captured.err, f"{kind}：stderr 不得含例外字串 {fragment!r}：{captured.err!r}"
    assert re.search(r"\b\w+(Error|Exception)\b", captured.err) is None, f"{kind}：stderr 不得含例外類別名：{captured.err!r}"


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


PRE_RC_TAG = "v1.0.0-rc.999"
PRE_RC_RUN_ID = "t16a2-pre-rc-ctx-1"


def _run_pre_rc_context(bundle: Path, out: Path, *, run_id: str = PRE_RC_RUN_ID, platform: str = "linux") -> int:
    return _stage3_cli().main([
        "retirement", "pre-rc-context",
        "--bundle", str(bundle),
        "--platform", platform,
        # 以單一 token 傳入：`-leading` 這類值不會被 argparse 當成選項，才是在測 run_id 的格式檢查。
        f"--run-id={run_id}",
        "--rc-tag", PRE_RC_TAG,
        "--out", str(out),
    ])


def _index_digest() -> str | None:
    return _sha256_bytes(EVIDENCE_INDEX.read_bytes()) if EVIDENCE_INDEX.is_file() else None


def _schema_invalid_variants() -> dict[str, Any]:
    """Stage 3 退役形狀 manifest 的非法變形：每個都帶 `stage:"3"`、正確標記與 Rust daemon，但 schema 拒收。"""

    def add_daemon_key(key: str, value: Any):
        def mutate(manifest: dict[str, Any]) -> None:
            manifest["components"]["daemon"][key] = value
        return mutate

    def drop_pairing(manifest: dict[str, Any]) -> None:
        del manifest["pairing"]

    def bad_bundle_version(manifest: dict[str, Any]) -> None:
        manifest["bundle_version"] = "not-a-version"

    return {
        "daemon_entry": add_daemon_key("entry", ["bin/serialwrapd"]),
        "daemon_runtime": add_daemon_key("runtime", {"path": "py/bin/python3", "python_version": "3.12.0", "sha256": "0" * 64}),
        "daemon_package": add_daemon_key("package", {"name": "serialwrap", "version": "1.0.0", "wheel_sha256": None, "tree_sha256": "0" * 64}),
        "pairing_missing": drop_pairing,
        "bundle_version_malformed": bad_bundle_version,
    }


@pytest.mark.parametrize("variant", sorted(_schema_invalid_variants()))
def test_pre_rc_context_rejects_schema_invalid_manifest(variant, tmp_path, capsys):
    """審查回歸（T16A-14）：context 工具先以正式 release manifest schema 驗證完整 manifest，違規 → exit 2、不寫檔。

    只檢查 `stage`、標記與 daemon implementation 會放行「daemon 仍帶 entry／runtime／package」這類 schema 明文禁止的形狀，
    產出的 context 還能通過 `load_run_context_bytes`——但那份 B 並不是合格的退役形狀。
    """
    bundle = fakes.make_bundle(tmp_path / "b", stage="3", version="1.0.0")
    manifest_path = bundle / "release-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    assert _errors(manifest) == [], "前置：未變形的替身必須通過 schema"
    _schema_invalid_variants()[variant](manifest)
    assert _errors(manifest) != [], f"前置：{variant} 必須是 schema 拒收的形狀"
    manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    out = tmp_path / "context" / "run-context.json"
    out.parent.mkdir()
    index_before = _index_digest()

    assert _run_pre_rc_context(bundle, out) == 2, f"{variant}：schema 拒收的 manifest 必須 exit 2"
    assert not out.exists(), f"{variant}：失敗時不得寫檔"
    assert _index_digest() == index_before
    err = capsys.readouterr().err
    assert err.strip(), f"{variant}：必須輸出受控的拒絕文字"
    assert str(tmp_path) not in err, f"{variant}：stderr 不得含絕對路徑：{err!r}"
    assert re.search(r"\b\w+(Error|Exception)\b", err) is None, f"{variant}：stderr 不得含例外類別名：{err!r}"


@pytest.mark.parametrize("value", [True, False], ids=["true", "false"])
def test_pre_rc_context_rejects_dev_build(value, tmp_path, capsys):
    """審查回歸（D11 (b)）：帶 ``dev_build`` 鍵的 manifest 不得產出 context → exit 2、不寫檔。

    與 ``ab_manifest.load_manifest`` 同一判準：鍵存在即拒收，不看值。這種 manifest 本身合乎 schema，
    所以不能靠 schema 檢查擋下。
    """
    bundle = fakes.make_bundle(tmp_path / "b", stage="3", version="1.0.0")
    manifest_path = bundle / "release-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["dev_build"] = value
    assert _errors(manifest) == [], "前置：dev_build 是 schema 允許的鍵"
    manifest_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    out = tmp_path / "context" / "run-context.json"
    out.parent.mkdir()
    index_before = _index_digest()

    assert _run_pre_rc_context(bundle, out) == 2, "dev 建置的 bundle 不得產出 context"
    assert not out.exists(), "失敗時不得寫檔"
    assert _index_digest() == index_before
    assert "dev build" in capsys.readouterr().err


@pytest.mark.parametrize("case", ["ok", "not_retired", "sums_mismatch", "bad_run_id"])
def test_pre_rc_context_tool(case, tmp_path, capsys):
    """T-19（T16A-14）：預發佈 context 工具；退役形狀替身寫出合格七欄位，其餘三列 exit 2 且不寫檔。

    真實 B 的路徑由 T-18 覆蓋；這裡用 `make_bundle(stage="3")` 的退役形狀替身驗工具本身。
    """
    candidate_context = importlib.import_module("tools.stage3.candidate_context")
    index_before = _index_digest()
    out = tmp_path / "context" / "run-context.json"
    out.parent.mkdir()

    if case == "ok":
        bundle = fakes.make_bundle(tmp_path / "b", stage="3", version="1.0.0")
        assert _run_pre_rc_context(bundle, out) == 0, capsys.readouterr().err
        raw = out.read_bytes()
        context = dict(candidate_context.load_run_context_bytes(raw))
        expected = {
            "artifact_id": _sha256_bytes((bundle / "release-manifest.json").read_bytes()),
            "required_cases_sha256": _sha256_bytes(REQUIRED_CASES_LOCK.read_bytes()),
            "archive_sha256": _sha256_bytes((bundle / "SHA256SUMS").read_bytes()),
            "candidate_round_id": _sha256_bytes(f"pre-rc:{PRE_RC_RUN_ID}".encode("utf-8"))[:32],
            "rc_tag": PRE_RC_TAG,
            "platform": "linux",
            "run_id": PRE_RC_RUN_ID,
        }
        assert context == expected
        assert raw.decode("utf-8").rstrip("\n") == _compact(expected), "context 檔必須是緊湊、鍵排序的 JSON"
        # 預發佈 context 不得寫入證據索引（它不是出口證據）。
        assert _index_digest() == index_before
        return

    if case == "not_retired":
        # 非 Stage 3 的替身，以及 Stage 3 卻缺退役標記的替身，都不是退役形狀。
        bundles = [
            fakes.make_bundle(tmp_path / "b-stage24", stage="2.4", version="1.0.0"),
            fakes.make_bundle(tmp_path / "b-unmarked", stage="3", version="1.0.0", retirement_marker=False),
        ]
        for bundle in bundles:
            assert _run_pre_rc_context(bundle, out) == 2, f"{bundle.name} 不是退役形狀，必須 exit 2"
            assert not out.exists(), f"{bundle.name}：失敗時不得寫檔"
    elif case == "sums_mismatch":
        bundle = fakes.make_bundle(tmp_path / "b", stage="3", version="1.0.0")
        victim = bundle / fakes.RETIRED_ASSET_DIR / "skill" / "SKILL.md"
        victim.write_text(victim.read_text(encoding="utf-8") + "# 改動但不更新 SHA256SUMS\n", encoding="utf-8")
        assert _run_pre_rc_context(bundle, out) == 2, "SHA256SUMS 與實際檔案不符必須 exit 2"
        assert not out.exists()
    else:
        bundle = fakes.make_bundle(tmp_path / "b", stage="3", version="1.0.0")
        # run_id 格式：^[a-z0-9][a-z0-9._-]{2,63}$（candidate_context 的規則）。
        for bad in ("", "ab", "UPPER-1", "has space", "../escape", "-leading", "x" * 65):
            assert _run_pre_rc_context(bundle, out, run_id=bad) == 2, f"run_id={bad!r} 必須 exit 2"
            assert not out.exists(), f"run_id={bad!r}：失敗時不得寫檔"
    assert _index_digest() == index_before
