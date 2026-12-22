"""Stage 3 Python daemon 退役：建包規劃（`bundle_plan`）與預發佈 run-context 工具（T16-a2）。

本模組只放 T16-a2 需要的部分（design-5b3-t16a §4 T16A-1、T16A-14）：

- ``MANIFEST_MARKER``：退役形狀 manifest 的靜態標記；
- ``load_retirement``：讀取 ``packaging/python_daemon_retirement.json``，只驗「可讀、是 object、``retired`` 是 bool」；
- ``bundle_plan``：完全依 plan Task 16 的 bundle_plan 規則表；
- ``pre_rc_context``／``write_pre_rc_context``：依 Stage 3 B 寫出 ``candidate_context.load_run_context_bytes`` 接受的七欄位 context。

``verify``、``verify_archive``、``pack_bundle``、``pack_archive``、``github_output`` 屬 T16-b（D10 (a)），本模組不提供。

預發佈 context **不是出口證據**：它不寫入證據索引，``candidate_round_id`` 與 ``rc_tag`` 都沒有在索引登錄；
T14B 以原始 context 核對輪次，未登錄者會被拒。它只讓 Stage 3 B 能經正式 loader 與 L1.5 adapter 跑通。

所有錯誤文字只放固定字串與受控 code，不含例外訊息、輸入值或絕對路徑（比照 T5B／T3 的回傳文字規則）。
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import stat
from pathlib import Path, PurePosixPath
from typing import Any, Mapping

from tools.stage3.candidate_context import load_run_context_bytes
from tools.stage3.reason_codes import HarnessError

REPO_ROOT = Path(__file__).resolve().parents[2]
RETIREMENT_PATH = REPO_ROOT / "packaging" / "python_daemon_retirement.json"
REQUIRED_CASES_LOCK_REL = "tests/acceptance/stage3_required_cases.lock.json"
RELEASE_MANIFEST_SCHEMA_REL = "contracts/release_manifest.schema.json"

MANIFEST_MARKER: Mapping[str, str] = {"python_daemon": "removed"}

# 規則表的「1A～2.4」列用 manifest 的 stage 名稱；mkbundle 的 `--stage 1|2` 旗標值對應同一列。
LEGACY_STAGES: tuple[str, ...] = ("1", "2", "1A", "1B", "2.1", "2.2", "2.3", "2.4")
STAGE3 = "3"
PLAN_STAGES: tuple[str, ...] = (*LEGACY_STAGES, STAGE3)

_INCONSISTENT = "HARNESS_RETIREMENT_INCONSISTENT"
_ROOT_METADATA_FILES = frozenset({"SHA256SUMS", "release-manifest.json"})
_SUMS_LINE = re.compile(r"^([0-9a-f]{64})  (.+)$")
_ASCII_CONTROL = re.compile(r"[\x00-\x1f\x7f]")


def load_retirement(path: Path = RETIREMENT_PATH) -> dict[str, Any]:
    """讀取退役 metadata；不可讀、不是 object 或 ``retired`` 不是 bool 一律拒絕（固定文字，不含路徑與例外字串）。"""
    try:
        raw = Path(path).read_bytes()
        value = json.loads(raw.decode("utf-8"))
    except (OSError, ValueError, RecursionError):
        # UnicodeDecodeError 與 json.JSONDecodeError 都是 ValueError 的子類別。
        raise HarnessError(_INCONSISTENT, "retirement metadata unreadable") from None
    if not isinstance(value, dict):
        raise HarnessError(_INCONSISTENT, "retirement metadata is not an object")
    if not isinstance(value.get("retired"), bool):
        raise HarnessError(_INCONSISTENT, "retirement metadata field retired is not a boolean")
    return value


def bundle_plan(stage: str, retirement: Mapping[str, Any], *, dev: bool) -> dict[str, Any]:
    """依 plan Task 16 的 bundle_plan 規則表回傳建包規劃；只讀 ``retired``。

    | stage      | retired | dev   | 結果 |
    |------------|---------|-------|------|
    | 1A～2.4    | false   | 任意  | retirement_applies false、publishable = not dev、candidate false |
    | 3          | false   | 任意  | Stage 3 形狀、publishable false、candidate true（核准前可建置候選，不可正式 promote） |
    | 3          | true    | false | Stage 3 形狀、publishable true、candidate false |
    | 3          | true    | true  | Stage 3 形狀、publishable false、candidate false |
    | 1A～2.4    | true    | false | HARNESS_RETIREMENT_INCONSISTENT（退役後不得再發佈非 Stage 3 的正式 bundle） |
    | 1A～2.4    | true    | true  | 同第一列形狀、publishable false（僅供測試） |
    """
    retired = retirement.get("retired") if isinstance(retirement, Mapping) else None
    if not isinstance(retired, bool):
        raise HarnessError(_INCONSISTENT, "retirement metadata field retired is not a boolean")
    if stage == STAGE3:
        return {
            "stage": STAGE3,
            "retirement_applies": True,
            "publishable": retired and not dev,
            "candidate": not retired,
            "include_python_runtime": False,
            "include_python_cli_delegate": False,
            "daemon_implementation": "rust",
            "manifest_retirement": dict(MANIFEST_MARKER),
        }
    if stage not in LEGACY_STAGES:
        raise HarnessError(_INCONSISTENT, "unsupported stage")
    if retired and not dev:
        raise HarnessError(_INCONSISTENT, "retired metadata forbids a non-stage-3 release bundle")
    return {
        "stage": stage,
        "retirement_applies": False,
        "publishable": not retired and not dev,
        "candidate": False,
        "manifest_retirement": None,
    }


# ---------------------------------------------------------------------------
# T16A-14 預發佈 run-context
# ---------------------------------------------------------------------------


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _read_regular(path: Path, what: str) -> bytes:
    """讀取一般檔（不跟隨 symlink）；失敗只回固定文字。"""
    try:
        if not stat.S_ISREG(path.lstat().st_mode):
            raise HarnessError(_INCONSISTENT, f"{what} is not a regular file")
        return path.read_bytes()
    except OSError:
        raise HarnessError(_INCONSISTENT, f"{what} is unreadable") from None


def _check_retired_shape(manifest: Mapping[str, Any]) -> None:
    """B 必須是退役形狀：``stage == "3"``、帶標記、不是 dev 建置、daemon 為 rust、沒有 python_cli_delegate。"""
    if manifest.get("stage") != STAGE3:
        raise HarnessError(_INCONSISTENT, "bundle manifest stage is not 3")
    if manifest.get("retirement") != dict(MANIFEST_MARKER):
        raise HarnessError(_INCONSISTENT, "bundle manifest has no retirement marker")
    # 與 ab_manifest.load_manifest 同一判準（D11 (b)）：鍵存在即拒收，不看值。
    if "dev_build" in manifest:
        raise HarnessError(_INCONSISTENT, "bundle is a dev build")
    components = manifest.get("components")
    if not isinstance(components, Mapping) or "python_cli_delegate" in components:
        raise HarnessError(_INCONSISTENT, "bundle manifest components are not retired")
    daemon = components.get("daemon")
    if not isinstance(daemon, Mapping) or daemon.get("implementation") != "rust":
        raise HarnessError(_INCONSISTENT, "bundle manifest daemon is not rust")


def _check_manifest_schema(manifest: Mapping[str, Any], repo_root: Path) -> None:
    """以正式 release manifest schema 驗證完整 manifest；違規一律轉成固定文字的 ``HarnessError``。

    ``_check_retired_shape`` 只看 stage、標記與 daemon implementation，放行不了的形狀（例如 daemon 仍帶
    ``entry``／``runtime``／``package``、缺 ``pairing``）要靠 schema 擋下。錯誤文字不含 schema 的違規訊息，
    因為那會帶入輸入內容。``jsonschema`` 不可用時匯入錯誤原樣拋出（CLI 邊界以 exit 1 回報環境問題，不當成輸入錯誤）。
    """
    import jsonschema  # 延後匯入：只有 pre-rc-context 需要，bundle-plan 不依賴它

    raw = _read_regular(Path(repo_root) / RELEASE_MANIFEST_SCHEMA_REL, "release manifest schema")
    try:
        schema = json.loads(raw.decode("utf-8"))
        validator = jsonschema.validators.validator_for(schema)(schema)
    except (ValueError, RecursionError, jsonschema.SchemaError):
        raise HarnessError(_INCONSISTENT, "release manifest schema is invalid") from None
    if not validator.is_valid(manifest):
        raise HarnessError(_INCONSISTENT, "bundle manifest does not satisfy the release manifest schema")


def _safe_relpath(rel: str) -> bool:
    pure = PurePosixPath(rel)
    return bool(rel) and not pure.is_absolute() and ".." not in pure.parts and "\\" not in rel and not _ASCII_CONTROL.search(rel)


def _actual_regular_files(bundle: Path) -> set[str]:
    """版本根內的一般檔相對路徑；出現 symlink 或其他非一般檔即拒絕。"""
    found: set[str] = set()
    try:
        for directory, names, files in os.walk(bundle, followlinks=False):
            for name in (*names, *files):
                mode = os.lstat(os.path.join(directory, name)).st_mode
                if stat.S_ISLNK(mode) or not (stat.S_ISREG(mode) or stat.S_ISDIR(mode)):
                    raise HarnessError(_INCONSISTENT, "bundle contains a non-regular file")
            for name in files:
                found.add(Path(directory, name).relative_to(bundle).as_posix())
    except OSError:
        raise HarnessError(_INCONSISTENT, "bundle is unreadable") from None
    return found


def _verify_sums(bundle: Path, sums_raw: bytes) -> None:
    """``SHA256SUMS`` 必須列出版本根內全部一般檔（不含兩個根 metadata），且每筆雜湊與實際檔案相符。"""
    try:
        text = sums_raw.decode("utf-8")
    except UnicodeDecodeError:
        raise HarnessError(_INCONSISTENT, "SHA256SUMS is not valid UTF-8") from None
    listed: dict[str, str] = {}
    for line in text.splitlines():
        match = _SUMS_LINE.fullmatch(line)
        if match is None or not _safe_relpath(match.group(2)) or match.group(2) in _ROOT_METADATA_FILES:
            raise HarnessError(_INCONSISTENT, "SHA256SUMS has an invalid line")
        if match.group(2) in listed:
            raise HarnessError(_INCONSISTENT, "SHA256SUMS has a duplicate entry")
        listed[match.group(2)] = match.group(1)

    actual = _actual_regular_files(bundle) - _ROOT_METADATA_FILES
    if set(listed) != actual:
        raise HarnessError(_INCONSISTENT, "SHA256SUMS does not cover exactly the bundle files")
    for rel, digest in listed.items():
        try:
            data = bundle.joinpath(*PurePosixPath(rel).parts).read_bytes()
        except OSError:
            raise HarnessError(_INCONSISTENT, "SHA256SUMS entry is unreadable") from None
        if _sha256_bytes(data) != digest:
            raise HarnessError(_INCONSISTENT, "SHA256SUMS does not match the bundle files")


def pre_rc_context(
    bundle_dir: Path, *, platform: str, run_id: str, rc_tag: str, repo_root: Path = REPO_ROOT,
) -> dict[str, str]:
    """依 Stage 3 B 的版本根組出預發佈 run-context（七欄位）；不寫檔。

    取法（T16A-14）：``artifact_id`` = sha256(B 的 ``release-manifest.json``)；``required_cases_sha256`` =
    sha256(``stage3_required_cases.lock.json``)；``archive_sha256`` = sha256(B 的 ``SHA256SUMS``)（沒有正式 archive
    時的替代值）；``candidate_round_id`` = sha256(``"pre-rc:" + run_id``) 前 32 個十六進位字元；``rc_tag``、``platform``、
    ``run_id`` 照參數。B 不是退役形狀、manifest 不符合 release manifest schema、``SHA256SUMS`` 與實際檔案不符、
    欄位格式不合都拋 ``HarnessError``。
    """
    bundle = Path(bundle_dir)
    manifest_raw = _read_regular(bundle / "release-manifest.json", "bundle manifest")
    try:
        manifest = json.loads(manifest_raw.decode("utf-8"))
    except (ValueError, RecursionError):
        raise HarnessError(_INCONSISTENT, "bundle manifest is not valid JSON") from None
    if not isinstance(manifest, dict):
        raise HarnessError(_INCONSISTENT, "bundle manifest is not an object")
    _check_retired_shape(manifest)
    _check_manifest_schema(manifest, Path(repo_root))

    sums_raw = _read_regular(bundle / "SHA256SUMS", "SHA256SUMS")
    _verify_sums(bundle, sums_raw)
    lock_raw = _read_regular(Path(repo_root) / REQUIRED_CASES_LOCK_REL, "required cases lock")

    context = {
        "artifact_id": _sha256_bytes(manifest_raw),
        "required_cases_sha256": _sha256_bytes(lock_raw),
        "archive_sha256": _sha256_bytes(sums_raw),
        "candidate_round_id": _sha256_bytes(f"pre-rc:{run_id}".encode("utf-8"))[:32],
        "rc_tag": rc_tag,
        "platform": platform,
        "run_id": run_id,
    }
    # 以正式 loader 自驗：run_id、rc_tag、platform 的格式由它統一判定（不重複實作規則）。
    try:
        load_run_context_bytes(_serialize(context))
    except ValueError:
        raise HarnessError(_INCONSISTENT, "run context fields are invalid") from None
    return context


def _serialize(context: Mapping[str, str]) -> bytes:
    text = json.dumps(context, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    return (text + "\n").encode("utf-8")


def write_pre_rc_context(
    bundle_dir: Path, out: Path, *, platform: str, run_id: str, rc_tag: str, repo_root: Path = REPO_ROOT,
) -> dict[str, str]:
    """寫出預發佈 context 檔；任何驗證失敗都不會留下檔案（先驗證、再以同目錄暫存檔 ``os.replace``）。

    不寫入證據索引。呼叫端必須在報告與檔名註明這是預發佈 context，不得作為出口證據。
    """
    context = pre_rc_context(bundle_dir, platform=platform, run_id=run_id, rc_tag=rc_tag, repo_root=repo_root)
    target = Path(out)
    temporary = target.with_name(f".{target.name}.tmp-{os.getpid()}")
    try:
        temporary.write_bytes(_serialize(context))
        os.replace(temporary, target)
    except OSError:
        try:
            temporary.unlink()
        except OSError:
            pass
        raise
    return context
